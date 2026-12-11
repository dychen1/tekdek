//! Artifact sources.
//!
//! This module finds a session's Tekdek artifacts. Roots come only from the
//! folders that Relay names for the session, and from the attachment records
//! that `relay tekdek` wrote under the data folder. Nothing here walks up from
//! an edited file's name. The worker only reads; `write_attachment` is the CLI's.
//!
//! # Sections
//!
//! `Store` lists the artifacts of one `.tekdek` store.
//! `Attachments` reads and writes the attachment records and blobs.
//! `Git` reads the checked-out commit from `.git` files.

use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    ATTACH_SCHEMA_VERSION, DIR_MODE_PRIVATE, FILE_MODE_PRIVATE, MAX_ARTIFACT_CACHE,
    MAX_ARTIFACTS_PER_STORE, MAX_ATTACH_RECORD_BYTES, MAX_DIFF_BYTES, MAX_FLOW_BYTES,
    MAX_GIT_META_BYTES, MAX_GRAPH_BYTES, MAX_NAME_CHARS, MAX_POINTER_BYTES,
    read::{
        ArtifactError, Code, Found, ParseCache, Reads, Recent, list_dir, parse_cache, read_json,
        read_text, safe_parse,
    },
    schema::{Described, Kind, Payload, describe, is_commit, is_tekdek_name, nat, text},
    sha256_hex,
};
use crate::{
    flow::{lineage::CurrentPointer, models::FLOW_ARTIFACT_SCHEMA_VERSION},
    store::PROJECT_STORE,
};

// -----------------------------------------------------------------------------
// Store
// -----------------------------------------------------------------------------

/// One artifact a session can show, read and checked, before the change reader gives it an id.
#[derive(Debug, Clone)]
pub(super) struct Artifact {
    pub kind: Kind,
    pub name: String,
    /// `repo_store` or `attachment`.
    pub source: &'static str,
    /// Where it was read: a real path, or the blob names of an attachment.
    pub reference: String,
    pub mtime: i64,
    pub described: Arc<Described>,
    /// The checkout an attachment was made in, when it was made in one.
    pub repo: Option<String>,
    /// Attached by `relay tekdek freeze` after `tekdek diff verify` passed.
    pub verified: bool,
}

/// Parsed artifacts and their checks, kept while the files stay the same: an unchanged multi-MiB graph is parsed and
/// checked once rather than on every poll.
pub(super) struct Cache {
    parsed: ParseCache,
    described: Recent<String, Arc<Described>>,
}

impl Cache {
    pub(super) fn new() -> Self {
        Cache {
            parsed: parse_cache(),
            described: Recent::new(MAX_ARTIFACT_CACHE),
        }
    }

    fn read(&mut self, root: &Path, parts: &[&str], max: u64) -> Reads<Found> {
        read_json(root, parts, max, Some(&mut self.parsed))
    }

    /// `describe`, cached by the kind and the stamps of the files it read.
    fn describe(&mut self, kind: Kind, payload: Payload, stamps: &[&Found]) -> Arc<Described> {
        let key = stamps.iter().fold(kind.as_str().to_string(), |key, f| {
            format!("{key}|{}|{}", f.real.display(), f.stamp)
        });
        if let Some(hit) = self.described.get(&key) {
            return Arc::clone(hit);
        }
        let found = Arc::new(describe(kind, payload));
        self.described.insert(key, Arc::clone(&found));
        found
    }
}

fn failed(
    kind: Kind,
    name: &str,
    source: &'static str,
    reference: String,
    error: &ArtifactError,
) -> Artifact {
    Artifact {
        kind,
        name: name.to_string(),
        source,
        reference,
        mtime: 0,
        described: Arc::new(Described::failed(&error.message)),
        repo: None,
        verified: false,
    }
}

fn in_store(root: &Path, parts: &[&str]) -> String {
    parts
        .iter()
        .fold(root.to_path_buf(), |p, part| p.join(part))
        .to_string_lossy()
        .into_owned()
}

fn stored(kind: Kind, name: &str, found: &Found, described: Arc<Described>) -> Artifact {
    Artifact {
        kind,
        name: name.to_string(),
        source: "repo_store",
        reference: found.real.to_string_lossy().into_owned(),
        mtime: found.mtime,
        described,
        repo: None,
        verified: false,
    }
}

/// Every artifact of `<root>/.tekdek`: frozen diffs, the current generation of each flow, and the index graphs. A
/// failure to read one artifact lists it as invalid with the reason, and never hides the others.
pub(super) fn store_artifacts(root: &Path, cache: &mut Cache) -> Vec<Artifact> {
    const STORE: &str = PROJECT_STORE;
    let fail = |kind: Kind, name: &str, parts: &[&str], error: &ArtifactError| {
        failed(kind, name, "repo_store", in_store(root, parts), error)
    };
    let read = |kind: Kind, name: &str, parts: &[&str], max: u64, cache: &mut Cache| {
        match cache.read(root, parts, max) {
            Ok(found) => {
                let payload = Payload::One(Arc::clone(&found.value));
                let described = cache.describe(kind, payload, &[&found]);
                Some(stored(kind, name, &found, described))
            }
            // A store need not hold an index graph.
            Err(error) if error.code == Code::Missing && kind == Kind::Index => None,
            Err(error) => Some(fail(kind, name, parts, &error)),
        }
    };
    let entries = match list_dir(root, &[STORE]) {
        Ok(entries) => entries,
        Err(error) => return vec![fail(Kind::Index, STORE, &[STORE], &error)],
    };
    let mut out = Vec::new();
    if entries.is_empty() {
        return out;
    }
    match list_dir(root, &[STORE, "diffs"]) {
        Ok(diffs) => {
            for (file, _) in diffs.iter().take(MAX_ARTIFACTS_PER_STORE) {
                if let Some(name) = file.strip_suffix(".json").filter(|n| is_tekdek_name(n)) {
                    out.extend(read(
                        Kind::Diff,
                        name,
                        &[STORE, "diffs", file],
                        MAX_DIFF_BYTES,
                        cache,
                    ));
                }
            }
        }
        Err(error) => out.push(fail(Kind::Diff, "diffs", &[STORE, "diffs"], &error)),
    }
    match list_dir(root, &[STORE, "flows"]) {
        Ok(flows) => {
            let names = flows
                .iter()
                .take(MAX_ARTIFACTS_PER_STORE)
                .filter(|(n, _)| is_tekdek_name(n));
            for (name, _) in names {
                out.push(current_flow(root, name, cache).unwrap_or_else(|error| {
                    fail(Kind::Flow, name, &[STORE, "flows", name], &error)
                }));
            }
        }
        Err(error) => out.push(fail(Kind::Flow, "flows", &[STORE, "flows"], &error)),
    }
    for (name, file) in index_graphs(root, &entries) {
        out.extend(read(
            Kind::Index,
            name,
            &[STORE, file],
            MAX_GRAPH_BYTES,
            cache,
        ));
    }
    out
}

/// The index graphs of a store's entries as (name, file): the one named after the root first, then `tekdek`, then by name.
fn index_graphs<'e>(
    root: &Path,
    entries: &'e [(String, std::fs::FileType)],
) -> Vec<(&'e str, &'e str)> {
    let mut graphs: Vec<(&str, &str)> = entries
        .iter()
        .filter(|(file, _)| !file.ends_with(".semantic.json") && file != "index.json")
        .filter_map(|(file, _)| {
            file.strip_suffix(".json")
                .filter(|n| is_tekdek_name(n))
                .map(|n| (n, file.as_str()))
        })
        .collect();
    let preferred = root
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let rank =
        |name: &str| u8::from(name != preferred) + u8::from(name != "tekdek" && name != preferred);
    graphs.sort_by(|a, b| {
        rank(a.0)
            .cmp(&rank(b.0))
            .then_with(|| super::views::locale_cmp(a.0, b.0))
    });
    graphs.truncate(MAX_ARTIFACTS_PER_STORE);
    graphs
}

/// A flow's current generation, through its `current.json` pointer: `{generationDigest, ordinal}` exactly, naming
/// `generations/<ordinal>-<first 12 hex>.json`, whose own generation digest must match in full.
fn current_flow(root: &Path, name: &str, cache: &mut Cache) -> Reads<Artifact> {
    let pointer = read_json(
        root,
        &[".tekdek", "flows", name, "current.json"],
        MAX_POINTER_BYTES,
        None,
    )?
    .value;
    let (digest, ordinal) = valid_pointer(&pointer).ok_or_else(|| {
        ArtifactError::new(
            Code::Invalid,
            "current.json does not name a valid generation",
        )
    })?;
    let file = generation_name(&digest, ordinal);
    let found = cache.read(
        root,
        &[".tekdek", "flows", name, "generations", &file],
        MAX_FLOW_BYTES,
    )?;
    let described = cache.describe(
        Kind::Flow,
        Payload::One(Arc::clone(&found.value)),
        &[&found],
    );
    if described.status.valid()
        && text(found.value.pointer("/digests/generation")) != Some(digest.as_str())
    {
        return Err(ArtifactError::new(
            Code::Invalid,
            "current.json generationDigest does not match the generation artifact",
        ));
    }
    Ok(stored(Kind::Flow, name, &found, described))
}

/// The digest and ordinal of a strict tekdek `CurrentPointer`, or None. Ordinals count from 1.
pub(super) fn valid_pointer(pointer: &Value) -> Option<(String, u32)> {
    let pointer = CurrentPointer::deserialize(pointer)
        .ok()
        .filter(|p| p.ordinal > 0)?;
    Some((pointer.generation_digest.to_string(), pointer.ordinal))
}

/// The generation file a pointer names: `<ordinal>-<first 12 hex>.json`, as tekdek's `generation_file` names it.
pub(super) fn generation_name(digest: &str, ordinal: u32) -> String {
    let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
    format!("{ordinal}-{}.json", hex.get(..12).unwrap_or(hex))
}

// -----------------------------------------------------------------------------
// Attachments
// -----------------------------------------------------------------------------

/// One session's attachment record, `<data>/<thread hash>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Record {
    pub schema_version: u64,
    pub thread_id: String,
    pub artifacts: Vec<Entry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Via {
    Attach,
    Freeze,
    Index,
}

impl Via {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Via::Attach => "attach",
            Via::Freeze => "freeze",
            Via::Index => "index",
        }
    }
}

/// One attached artifact: its blob (or base and head blobs of a structural diff) and where it came from.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Entry {
    pub kind: Kind,
    pub name: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub repo: Option<String>,
    pub verified: bool,
    pub via: Via,
    pub attached_at: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub base_commit: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub head_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_blob: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_blob: Option<String>,
}

impl Entry {
    /// The blob names a reader opens, in order: one, or base and head of a structural diff.
    fn blobs(&self) -> Vec<&str> {
        let names = if self.kind == Kind::StructDiff {
            [&self.base_blob, &self.head_blob].to_vec()
        } else {
            vec![&self.blob]
        };
        names
            .into_iter()
            .map(|b| b.as_deref().unwrap_or_default())
            .collect()
    }

    fn problem(&self) -> Option<&'static str> {
        let is_blob = |b: &str| {
            b.strip_suffix(".json").is_some_and(|hex| {
                hex.len() == 64
                    && hex
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            })
        };
        let commit_ok = |c: &Option<String>| c.as_deref().is_none_or(is_commit);
        if self.name.chars().count() > MAX_NAME_CHARS {
            Some("name")
        } else if !self.blobs().into_iter().all(is_blob) {
            Some("blob")
        } else if !self.repo.as_deref().is_none_or(|p| p.starts_with('/')) {
            Some("repo")
        } else if !(commit_ok(&self.base_commit) && commit_ok(&self.head_commit)) {
            Some("commit")
        } else {
            None
        }
    }
}

impl Record {
    /// What is wrong with a record, or None. A record for another thread is wrong for this one.
    fn problem(&self, thread: Option<&str>) -> Option<String> {
        if self.schema_version != ATTACH_SCHEMA_VERSION
            || thread.is_some_and(|want| self.thread_id != want)
        {
            return Some("record header".into());
        }
        self.artifacts
            .iter()
            .enumerate()
            .find_map(|(i, a)| a.problem().map(|what| format!("artifacts[{i}] {what}")))
    }
}

fn blob_cap(kind: Kind) -> u64 {
    match kind {
        Kind::Diff => MAX_DIFF_BYTES,
        Kind::Flow => MAX_FLOW_BYTES,
        Kind::Index | Kind::StructDiff => MAX_GRAPH_BYTES,
    }
}

/// The file of one session's attachment record: a digest of the thread id, so no id ever names a path.
pub(super) fn record_name(thread: &str) -> String {
    format!("{}.json", &sha256_hex(thread.as_bytes())[..32])
}

fn checked_record(found: &Found, thread: Option<&str>) -> Reads<Record> {
    let record = Record::deserialize(&*found.value).map_err(|e| {
        ArtifactError::new(
            Code::Invalid,
            format!("attachment record fails its check: {e}"),
        )
    })?;
    match record.problem(thread) {
        Some(bad) => Err(ArtifactError::new(
            Code::Invalid,
            format!("attachment record fails its check: {bad}"),
        )),
        None => Ok(record),
    }
}

/// The attachment record of one session thread and its mtime, or None. A record that fails its check is an error,
/// never an empty list.
pub(super) fn read_record(dir: &Path, thread: &str) -> Reads<Option<(Record, i64)>> {
    match read_json(dir, &[&record_name(thread)], MAX_ATTACH_RECORD_BYTES, None) {
        Ok(found) => Ok(Some((checked_record(&found, Some(thread))?, found.mtime))),
        Err(error) if error.code == Code::Missing => Ok(None),
        Err(error) => Err(error),
    }
}

/// The artifacts attached to one session thread, each read from its blob and checked again.
pub(super) fn attached_artifacts(dir: &Path, thread: &str, cache: &mut Cache) -> Vec<Artifact> {
    let (record, mtime) = match read_record(dir, thread) {
        Ok(Some(found)) => found,
        Ok(None) => return Vec::new(),
        Err(error) => {
            return vec![failed(
                Kind::Diff,
                "attachments",
                "attachment",
                dir.to_string_lossy().into_owned(),
                &error,
            )];
        }
    };
    record
        .artifacts
        .into_iter()
        .map(|a| {
            let blobs = a.blobs();
            let reference = blobs.join("+");
            let read: Reads<Vec<Found>> = blobs
                .iter()
                .map(|b| cache.read(dir, &["blobs", b], blob_cap(a.kind)))
                .collect();
            let found = match read {
                Ok(found) => found,
                Err(error) => {
                    return Artifact {
                        repo: a.repo.clone(),
                        mtime,
                        ..failed(a.kind, &a.name, "attachment", reference, &error)
                    };
                }
            };
            let payload = match found.as_slice() {
                [base, head] => Payload::Pair(Arc::clone(&base.value), Arc::clone(&head.value)),
                _ => Payload::One(Arc::clone(&found[0].value)),
            };
            let mut described = cache.describe(a.kind, payload, &found.iter().collect::<Vec<_>>());
            if described.base_commit.is_none() && a.base_commit.is_some()
                || described.head_commit.is_none() && a.head_commit.is_some()
            {
                let mut own = (*described).clone();
                own.base_commit = own.base_commit.or(a.base_commit);
                own.head_commit = own.head_commit.or(a.head_commit);
                described = Arc::new(own);
            }
            Artifact {
                kind: a.kind,
                name: a.name,
                source: "attachment",
                reference,
                mtime,
                described,
                repo: a.repo,
                verified: a.verified,
            }
        })
        .collect()
}

/// Every valid record under dir, for `relay tekdek list`.
pub(super) fn list_records(dir: &Path) -> Vec<Record> {
    let Ok(entries) = list_dir(dir, &[]) else {
        return Vec::new();
    };
    entries
        .into_iter()
        .filter(|(name, kind)| {
            kind.is_file()
                && name
                    .strip_suffix(".json")
                    .is_some_and(|h| h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        })
        .filter_map(|(name, _)| read_json(dir, &[&name], MAX_ATTACH_RECORD_BYTES, None).ok())
        .filter_map(|found| checked_record(&found, None).ok())
        .collect()
}

fn ensure_private_dir(dir: &Path) -> Reads<()> {
    let fail = |e: std::io::Error| ArtifactError::new(Code::Io, format!("{e}: {}", dir.display()));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(DIR_MODE_PRIVATE)
        .create(dir)
        .map_err(fail)?;
    if fs::symlink_metadata(dir)
        .map_err(fail)?
        .file_type()
        .is_symlink()
    {
        return Err(ArtifactError::new(
            Code::Link,
            format!("symbolic link refused: {}", dir.display()),
        ));
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(DIR_MODE_PRIVATE)).map_err(fail)
}

/// Writes bytes to a new private temp file beside `file`, then renames it over `file`: a reader sees the old file or
/// the whole new one, never part of one.
fn write_atomic(file: &Path, bytes: &[u8]) -> Reads<()> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let temp = file.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let io = |e: std::io::Error| ArtifactError::new(Code::Io, format!("{e}: {}", file.display()));
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE_PRIVATE)
        .open(&temp)
        .and_then(|mut handle| handle.write_all(bytes).and_then(|()| handle.sync_all()))
        .and_then(|()| fs::rename(&temp, file));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written.map_err(io)
}

/// Stores text by its sha256 and returns the blob name. Same bytes, same blob.
fn write_blob(dir: &Path, text: &str) -> Reads<String> {
    let blobs = dir.join("blobs");
    ensure_private_dir(&blobs)?;
    let name = format!("{}.json", sha256_hex(text.as_bytes()));
    let file = blobs.join(&name);
    if !fs::symlink_metadata(&file).is_ok_and(|m| m.is_file()) {
        write_atomic(&file, text.as_bytes())?;
    }
    Ok(name)
}

/// Opens and locks one session's lock file. The lock holds while the file stays open.
fn lock(file: &Path) -> Reads<File> {
    if fs::symlink_metadata(file).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(ArtifactError::new(
            Code::Link,
            format!("symbolic link refused: {}", file.display()),
        ));
    }
    let io = |error: std::io::Error| {
        ArtifactError::new(Code::Io, format!("{error}: {}", file.display()))
    };
    let handle = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(FILE_MODE_PRIVATE)
        .open(file)
        .map_err(io)?;
    handle.lock().map_err(io)?;
    Ok(handle)
}

/// What the CLI attaches: the artifact text (or base and head texts of a structural diff) and where it came from.
pub(super) struct Attachment<'a> {
    pub kind: Kind,
    pub name: &'a str,
    pub texts: Vec<String>,
    pub repo: Option<String>,
    pub verified: bool,
    pub via: Via,
    pub base_commit: Option<String>,
    pub head_commit: Option<String>,
}

/// CLI only. Checks the artifact text(s), stores them as private blobs and records them for the session thread,
/// replacing an entry of the same kind, name and repo. The record is read and replaced under its lock.
pub(super) fn write_attachment(
    dir: &Path,
    thread: &str,
    attachment: Attachment,
) -> Reads<(Entry, Described)> {
    let parse = |text: &str| {
        safe_parse(text.as_bytes())
            .map(Arc::new)
            .map_err(|e| ArtifactError::new(Code::Invalid, format!("not JSON: {e}")))
    };
    let payload = match (attachment.kind, attachment.texts.as_slice()) {
        (Kind::StructDiff, [base, head]) => Payload::Pair(parse(base)?, parse(head)?),
        (Kind::StructDiff, _) => {
            return Err(ArtifactError::new(
                Code::Invalid,
                "a structural diff needs two graphs",
            ));
        }
        (_, [one]) => Payload::One(parse(one)?),
        _ => {
            return Err(ArtifactError::new(
                Code::Invalid,
                "one artifact text expected",
            ));
        }
    };
    let checked = describe(attachment.kind, payload);
    if !checked.status.valid() {
        let status = &checked.status;
        let note = status.schema_note.as_deref().unwrap_or_default();
        return Err(ArtifactError::new(
            Code::Invalid,
            format!(
                "The {} artifact is {}: {note}",
                attachment.kind.as_str(),
                status.schema_status.as_str()
            ),
        ));
    }
    ensure_private_dir(dir)?;
    let mut blobs = attachment
        .texts
        .iter()
        .map(|text| write_blob(dir, text))
        .collect::<Reads<Vec<String>>>()?
        .into_iter();
    let (blob, base_blob, head_blob) = match attachment.kind {
        Kind::StructDiff => (None, blobs.next(), blobs.next()),
        _ => (blobs.next(), None, None),
    };
    let entry = Entry {
        kind: attachment.kind,
        name: attachment.name.chars().take(MAX_NAME_CHARS).collect(),
        repo: attachment.repo,
        verified: attachment.verified,
        via: attachment.via,
        attached_at: jiff::Timestamp::now().to_string(),
        base_commit: checked.base_commit.clone().or(attachment.base_commit),
        head_commit: checked.head_commit.clone().or(attachment.head_commit),
        blob,
        base_blob,
        head_blob,
    };
    let name = record_name(thread);
    let _held = lock(&dir.join(format!("{name}.lock")))?;
    let mut record = read_record(dir, thread)?.map_or_else(
        || Record {
            schema_version: ATTACH_SCHEMA_VERSION,
            thread_id: thread.to_owned(),
            artifacts: Vec::new(),
        },
        |(record, _)| record,
    );
    record
        .artifacts
        .retain(|a| !(a.kind == entry.kind && a.name == entry.name && a.repo == entry.repo));
    record.artifacts.push(entry.clone());
    let body = serde_json::to_string_pretty(&record)
        .map_err(|e| ArtifactError::new(Code::Io, e.to_string()))?
        + "\n";
    write_atomic(&dir.join(name), body.as_bytes())?;
    Ok((entry, checked))
}

/// The CLI's check that a flow generation is the one its pointer names. Another schema fails its own check later.
pub(super) fn flow_generation_matches(value: &Value, digest: &str) -> bool {
    nat(value.get("schemaVersion")) != Some(u64::from(FLOW_ARTIFACT_SCHEMA_VERSION))
        || text(value.pointer("/digests/generation")) == Some(digest)
}

// -----------------------------------------------------------------------------
// Git
// -----------------------------------------------------------------------------

fn safe_git_text(base: &Path, parts: &[&str]) -> Option<String> {
    read_text(base, parts, MAX_GIT_META_BYTES).ok()
}

fn dir_no_symlink(dir: &Path) -> Option<PathBuf> {
    let mut cur = PathBuf::new();
    for comp in dir.components() {
        cur.push(comp);
        if matches!(
            comp,
            std::path::Component::RootDir | std::path::Component::Prefix(_)
        ) {
            continue;
        }
        let meta = fs::symlink_metadata(&cur).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
    }
    let meta = fs::symlink_metadata(&cur).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }
    Some(cur)
}

/// The commit and branch checked out at root, read from .git files without running git or following symlinks.
pub(super) fn git_head(root: &Path) -> (Option<String>, Option<String>) {
    let dot_git = root.join(".git");
    let Ok(stat) = fs::symlink_metadata(&dot_git) else {
        return (None, None);
    };
    if stat.file_type().is_symlink() {
        return (None, None);
    }
    let git_dir: PathBuf = if stat.is_dir() {
        dot_git
    } else if stat.is_file() {
        let Some(line) = safe_git_text(root, &[".git"]).and_then(|t| {
            t.lines()
                .find_map(|l| l.strip_prefix("gitdir: ").map(|p| p.trim().to_owned()))
        }) else {
            return (None, None);
        };
        let Some(dir) = dir_no_symlink(&root.join(line)) else {
            return (None, None);
        };
        dir
    } else {
        return (None, None);
    };
    let Some(head) = safe_git_text(&git_dir, &["HEAD"]).map(|h| h.trim().to_string()) else {
        return (None, None);
    };
    let Some(reference) = head.strip_prefix("ref: ").map(str::trim) else {
        return (is_commit(&head).then_some(head), None);
    };
    let ref_ok = reference.strip_prefix("refs/").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
    }) && !reference.split('/').any(|part| part == "..");
    if !ref_ok {
        return (None, None);
    }
    let ref_parts: Vec<&str> = reference.split('/').collect();
    // A linked worktree keeps its refs in the common folder; a main worktree's git folder is the common one.
    let common = safe_git_text(&git_dir, &["commondir"])
        .and_then(|c| dir_no_symlink(&git_dir.join(c.trim())))
        .unwrap_or_else(|| git_dir.clone());
    let branch = Some(
        reference
            .strip_prefix("refs/heads/")
            .unwrap_or(reference)
            .to_string(),
    );
    for dir in [&git_dir, &common] {
        if let Some(commit) = safe_git_text(dir, &ref_parts)
            .map(|c| c.trim().to_string())
            .filter(|c| is_commit(c))
        {
            return (Some(commit), branch);
        }
    }
    let packed = safe_git_text(&common, &["packed-refs"]).and_then(|text| {
        text.lines()
            .find(|l| l.ends_with(&format!(" {reference}")))
            .and_then(|l| l.split(' ').next())
            .filter(|c| is_commit(c))
            .map(str::to_string)
    });
    (packed, branch)
}
