//! Safe artifact reads.
//!
//! This module reads one regular file or one folder under a root. Every path
//! part is checked with lstat, so a link anywhere is refused. A file opens with
//! `O_NOFOLLOW | O_NONBLOCK` (`store::open_regular`), must be under its cap, and
//! must stay inside its root once resolved. Parsed JSON drops the prototype
//! keys that the page's JavaScript would take for an object's prototype.

use std::{
    collections::{HashMap, VecDeque},
    fmt,
    fs::{self, FileType},
    hash::Hash,
    io::{ErrorKind, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde_json::Value;

use super::MAX_ARTIFACT_CACHE;
use crate::store::{OpenFailure, open_regular};

/// Why a read failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Code {
    Missing,
    Link,
    NotFile,
    TooLarge,
    Outside,
    Invalid,
    Io,
}

#[derive(Debug, Clone)]
pub(super) struct ArtifactError {
    pub code: Code,
    pub message: String,
}

impl ArtifactError {
    pub(super) fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for ArtifactError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ArtifactError {}

pub(super) type Reads<T> = Result<T, ArtifactError>;

fn io(error: &std::io::Error, file: &Path) -> ArtifactError {
    ArtifactError::new(Code::Io, format!("{error}: {}", file.display()))
}

/// Keys a JavaScript reader takes for an object's prototype. Dropped at every depth.
const BAD_KEYS: [&str; 3] = ["__proto__", "constructor", "prototype"];

fn scrub(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for key in BAD_KEYS {
                map.remove(key);
            }
            map.values_mut().for_each(scrub);
        }
        Value::Array(list) => list.iter_mut().for_each(scrub),
        _ => {}
    }
}

/// Parses JSON without prototype keys.
pub(super) fn safe_parse(text: &[u8]) -> serde_json::Result<Value> {
    let mut value: Value = serde_json::from_slice(text)?;
    scrub(&mut value);
    Ok(value)
}

/// Whether a path part is one plain name: never empty, `.`, `..`, or a name with a separator or NUL.
fn plain(part: &str) -> bool {
    !part.is_empty() && part != "." && part != ".." && !part.contains(['/', '\\', '\0'])
}

fn checked_parts(root: &Path, parts: &[&str]) -> Reads<()> {
    if !root.is_absolute() {
        return Err(ArtifactError::new(
            Code::Invalid,
            "root must be an absolute path",
        ));
    }
    if !parts.iter().all(|part| plain(part)) {
        return Err(ArtifactError::new(Code::Invalid, "path part refused"));
    }
    Ok(())
}

fn lcheck(file: &Path) -> Reads<fs::Metadata> {
    match fs::symlink_metadata(file) {
        // Refuse a link at any part.
        Ok(stat) if stat.file_type().is_symlink() => Err(ArtifactError::new(
            Code::Link,
            format!("symbolic link refused: {}", file.display()),
        )),
        // Keep walking.
        Ok(stat) => Ok(stat),
        // Report a part that does not exist.
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Err(ArtifactError::new(
                Code::Missing,
                format!("missing: {}", file.display()),
            ))
        }
        // Keep any other failure.
        Err(error) => Err(io(&error, file)),
    }
}

/// The real path of `file`, when it stays inside `root` once resolved.
fn contained(root: &Path, file: &Path) -> Reads<PathBuf> {
    let real_root = fs::canonicalize(root).map_err(|error| io(&error, root))?;
    let real = fs::canonicalize(file).map_err(|error| io(&error, file))?;
    if !real.starts_with(&real_root) {
        return Err(ArtifactError::new(
            Code::Outside,
            format!("path leaves its root: {}", file.display()),
        ));
    }
    Ok(real)
}

/// One regular file read safely.
pub(super) struct Found {
    pub value: Arc<Value>,
    pub real: PathBuf,
    /// Modification time in nanoseconds since the epoch.
    pub mtime: i64,
    /// Inode, size, and mtime: changes whenever the file is replaced or rewritten.
    pub stamp: String,
}

/// A small insertion-ordered cache: the oldest entry goes once it holds more than `cap`.
pub(super) struct Recent<K, V> {
    cap: usize,
    map: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K: Hash + Eq + Clone, V> Recent<K, V> {
    pub(super) fn new(cap: usize) -> Self {
        Self {
            cap,
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub(super) fn get(&self, key: &K) -> Option<&V> {
        self.map.get(key)
    }

    pub(super) fn insert(&mut self, key: K, value: V) {
        if self.map.insert(key.clone(), value).is_some() {
            self.order.retain(|kept| kept != &key);
        }
        self.order.push_back(key);
        while self.order.len() > self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
    }
}

/// Parsed artifacts by real path, kept while their stamp stays the same.
pub(super) type ParseCache = Recent<PathBuf, (String, Arc<Value>)>;

pub(super) fn parse_cache() -> ParseCache {
    Recent::new(MAX_ARTIFACT_CACHE)
}

/// Opens one regular file under root and gives its bytes, metadata, and real path.
fn read_regular(
    root: &Path,
    parts: &[&str],
    max_bytes: u64,
) -> Reads<(Vec<u8>, fs::Metadata, PathBuf)> {
    checked_parts(root, parts)?;
    let file = parts
        .iter()
        .fold(root.to_path_buf(), |path, part| path.join(part));
    let (handle, stat) = open_regular(root, parts).map_err(|failure| match failure {
        // Refuse a link.
        OpenFailure::Link => ArtifactError::new(
            Code::Link,
            format!("symbolic link refused: {}", file.display()),
        ),
        // Report a folder or a pipe.
        OpenFailure::NotFile => ArtifactError::new(
            Code::NotFile,
            format!("not a regular file: {}", file.display()),
        ),
        // Report a missing part.
        OpenFailure::Missing(_) => {
            ArtifactError::new(Code::Missing, format!("missing: {}", file.display()))
        }
        // Keep any other failure.
        OpenFailure::Other(error) => io(&error, &file),
    })?;
    if stat.len() > max_bytes {
        return Err(ArtifactError::new(
            Code::TooLarge,
            format!("larger than {max_bytes} bytes: {}", file.display()),
        ));
    }
    let real = contained(root, &file)?;
    let mut bytes = Vec::new();
    handle
        .take(max_bytes)
        .read_to_end(&mut bytes)
        .map_err(|error| io(&error, &real))?;
    Ok((bytes, stat, real))
}

/// Reads one regular UTF-8 text file under root.
pub(super) fn read_text(root: &Path, parts: &[&str], max_bytes: u64) -> Reads<String> {
    let (bytes, _, _) = read_regular(root, parts, max_bytes)?;
    String::from_utf8(bytes)
        .map_err(|error| ArtifactError::new(Code::Invalid, format!("not UTF-8: {error}")))
}

/// Reads one regular JSON file under root. A cached parse is reused while the stamp holds.
pub(super) fn read_json(
    root: &Path,
    parts: &[&str],
    max_bytes: u64,
    cache: Option<&mut ParseCache>,
) -> Reads<Found> {
    let (bytes, stat, real) = read_regular(root, parts, max_bytes)?;
    let mtime = stat
        .mtime()
        .saturating_mul(1_000_000_000)
        .saturating_add(stat.mtime_nsec());
    let stamp = format!("{}:{}:{mtime}", stat.ino(), stat.len());
    if let Some((kept, value)) = cache.as_ref().and_then(|cache| cache.get(&real))
        && *kept == stamp
    {
        return Ok(Found {
            value: Arc::clone(value),
            real,
            mtime,
            stamp,
        });
    }
    let value = Arc::new(
        safe_parse(&bytes)
            .map_err(|error| ArtifactError::new(Code::Invalid, format!("not JSON: {error}")))?,
    );
    if let Some(cache) = cache {
        cache.insert(real.clone(), (stamp.clone(), Arc::clone(&value)));
    }
    Ok(Found {
        value,
        real,
        mtime,
        stamp,
    })
}

/// The entries of a folder under root, by name, or none when it does not exist.
///
/// A link anywhere on the way is refused.
pub(super) fn list_dir(root: &Path, parts: &[&str]) -> Reads<Vec<(String, FileType)>> {
    checked_parts(root, parts)?;
    let mut folder = root.to_path_buf();
    let mut walked = lcheck(&folder);
    for part in parts {
        if walked.is_err() {
            break;
        }
        folder.push(part);
        walked = lcheck(&folder);
    }
    let stat = match walked {
        Ok(stat) => stat,
        Err(error) if error.code == Code::Missing => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    if !stat.is_dir() {
        return Err(ArtifactError::new(
            Code::NotFile,
            format!("not a folder: {}", folder.display()),
        ));
    }
    let mut entries: Vec<(String, FileType)> = fs::read_dir(&folder)
        .map_err(|error| io(&error, &folder))?
        .flatten()
        .filter_map(|entry| {
            Some((
                entry.file_name().into_string().ok()?,
                entry.file_type().ok()?,
            ))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    fn temp_root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let real = fs::canonicalize(dir.path()).expect("real temp dir");
        (dir, real)
    }

    #[test]
    fn parses_without_prototype_keys() {
        let parsed = safe_parse(
            br#"{"__proto__": {"polluted": 1}, "a": {"constructor": 1, "prototype": 2, "b": 3}}"#,
        )
        .expect("json");
        assert_eq!(parsed, serde_json::json!({"a": {"b": 3}}));
    }

    #[test]
    fn refuses_links_traversal_folders_fifos_and_oversized_files() {
        let (_keep, root) = temp_root();
        let (_keep_outside, outside) = temp_root();
        fs::write(root.join("ok.json"), r#"{"x":1}"#).expect("write");
        fs::write(outside.join("secret.json"), r#"{"secret":true}"#).expect("write");
        symlink(outside.join("secret.json"), root.join("linked.json")).expect("link");
        symlink(&outside, root.join("away")).expect("link");
        fs::create_dir(root.join("dir.json")).expect("dir");
        fs::write(root.join("big.json"), format!("[{}1]", "1,".repeat(100))).expect("write");
        let fifo = root.join("pipe.json");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .expect("mkfifo")
                .success()
        );
        let found = read_json(&root, &["ok.json"], 100, None).expect("ok");
        assert_eq!(*found.value, serde_json::json!({"x": 1}));
        let code =
            |parts: &[&str], cap: u64| read_json(&root, parts, cap, None).err().map(|e| e.code);
        assert_eq!(code(&["linked.json"], 1000), Some(Code::Link));
        assert_eq!(code(&["away", "secret.json"], 1000), Some(Code::Link));
        assert_eq!(code(&["dir.json"], 1000), Some(Code::NotFile));
        assert_eq!(code(&["pipe.json"], 1000), Some(Code::NotFile));
        assert_eq!(code(&["big.json"], 50), Some(Code::TooLarge));
        assert_eq!(code(&["missing.json"], 1000), Some(Code::Missing));
        for parts in [
            &[".."][..],
            &["..", "x.json"],
            &["a/b.json"],
            &[""],
            &["."],
            &["a\0b"],
        ] {
            assert_eq!(code(parts, 1000), Some(Code::Invalid), "{parts:?}");
        }
        let relative = read_json(Path::new("relative/root"), &["ok.json"], 10, None);
        assert_eq!(relative.err().map(|e| e.code), Some(Code::Invalid));
        assert_eq!(list_dir(&root, &["nope"]).expect("missing folder").len(), 0);
        assert_eq!(
            list_dir(&root, &["away"]).err().map(|e| e.code),
            Some(Code::Link)
        );
    }

    #[test]
    fn the_cache_keeps_a_parse_until_the_file_changes() {
        let (_keep, root) = temp_root();
        fs::write(root.join("a.json"), "[1]").expect("write");
        let mut cache = parse_cache();
        let first = read_json(&root, &["a.json"], 100, Some(&mut cache)).expect("read");
        let again = read_json(&root, &["a.json"], 100, Some(&mut cache)).expect("read");
        assert!(Arc::ptr_eq(&first.value, &again.value));
        fs::write(root.join("a.json"), "[1, 2]").expect("write");
        let changed = read_json(&root, &["a.json"], 100, Some(&mut cache)).expect("read");
        assert_eq!(*changed.value, serde_json::json!([1, 2]));
        let mut small: Recent<u8, u8> = Recent::new(2);
        for key in 0..3 {
            small.insert(key, key);
        }
        assert!(small.get(&0).is_none() && small.get(&2).is_some());
    }
}
