//! Extension commands.
//!
//! This module runs `relay tekdek attach|freeze|index|list`: it checks Tekdek
//! artifacts and attaches them to a session, so the Changes view shows the
//! session's system diff beside its code diff. It also installs the bundle into
//! Relay. Only these commands write, and only under the data folder.
//!
//! # Sections
//!
//! `Entry` routes the commands.
//! `Commands` holds `attach`, `freeze`, `index`, and `list`.
//! `Install` stages the bundle and runs `relay extension install`.
//! `Support` parses options, resolves sessions, and runs tools.

use std::{
    collections::HashMap,
    fmt::Write as _,
    fs,
    io::Read,
    os::unix::fs::DirBuilderExt,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use serde_json::Value;

use super::{
    DIR_MODE_PRIVATE, MAX_DIFF_BYTES, MAX_GRAPH_BYTES, NAME, RELAY_BIN_VAR, SESSION_KEY_LENGTH,
    USAGE,
    artifacts::{
        Attachment, Entry, Record, Via, flow_generation_matches, generation_name, list_records,
        read_record, valid_pointer, write_attachment,
    },
    data_dir, is_opaque,
    read::{list_dir, read_json, read_text},
    schema::{Described, Kind, is_tekdek_name, kind_of},
    sha256_hex,
};
use crate::{
    diff::{self, git},
    store::PROJECT_STORE,
};

const TOOL_TIMEOUT: Duration = Duration::from_mins(10); // tekdek index on a large repo; a hung tool must not hold the CLI.
const TOOL_POLL: Duration = Duration::from_millis(20); // How often a running tool is checked: short next to any real run.
const MAX_THREAD_CHARS: usize = 512; // A T3 thread id is a short token; a longer answer is not one.

/// The bundle files, embedded so `install` works from any folder.
const MANIFEST: &str = include_str!("../../relay-extension/manifest.json");
const UI_FILES: [(&str, &str); 2] = [
    (
        "tekdek.css",
        include_str!("../../relay-extension/ui/tekdek.css"),
    ),
    (
        "tekdek.js",
        include_str!("../../relay-extension/ui/tekdek.js"),
    ),
];

type Done = Result<(), String>;

// -----------------------------------------------------------------------------
// Entry
// -----------------------------------------------------------------------------

/// Runs `relay tekdek <command>`.
pub(super) fn run(arguments: &[String]) -> Done {
    let cli = Cli {
        dir: data_dir(),
        relay_bin: std::env::var_os(RELAY_BIN_VAR)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from),
        tekdek_bin: std::env::current_exe()
            .map_err(|error| format!("cannot find this tekdek binary: {error}"))?,
    };
    let (action, rest) = arguments
        .split_first()
        .map_or(("", &[][..]), |(action, rest)| (action.as_str(), rest));
    match action {
        "attach" => cli.attach(rest),
        "freeze" => cli.freeze(rest),
        "index" => cli.index(rest),
        "list" => cli.list(rest),
        other => Err(usage(&format!("unknown tekdek command \"{other}\""))),
    }
}

fn usage(text: &str) -> String {
    format!("{text}\n\n{CLI_USAGE}\n\n{USAGE}")
}

const CLI_USAGE: &str = "usage: relay tekdek <command>
<session> is a T3 thread id, a Relay session key, or --latest.
  attach <session> <file> [--name <n>]
      Check a tekdek diff, flow, current.json, or index file, and attach it.
  freeze <session> [--repo <root>] [--name <diff>]
      Verify <root>/.tekdek/diffs/<diff>.json with tekdek, then attach it as verified.
  index <session> [--repo <root>] [--base <ref> --head <ref>] [--name <n>]
      Index the repo offline and attach the index, or a base..head structural diff.
  list [<session>]
      List the Tekdek artifacts attached to sessions.";

struct Cli {
    /// The data folder: attachment records and blobs.
    dir: PathBuf,
    /// `RELAY_BIN`, when Relay set it.
    relay_bin: Option<PathBuf>,
    /// This tekdek binary, for `tekdek index`.
    tekdek_bin: PathBuf,
}

// -----------------------------------------------------------------------------
// Commands
// -----------------------------------------------------------------------------

impl Cli {
    fn attach(&self, rest: &[String]) -> Done {
        let options = Options::parse(rest, &["name"])?;
        let [word, file] = options.words.as_slice() else {
            return Err(usage("relay tekdek attach <session> <file>"));
        };
        let thread = self.session_thread(word)?;
        let absolute = absolute(file)?;
        let mut value = read_named(&absolute, MAX_GRAPH_BYTES)?;
        // A flow's current.json names its generation: check the exact pointer and digest, then attach that generation.
        if value
            .as_object()
            .is_some_and(|map| map.contains_key("generationDigest") && map.contains_key("ordinal"))
        {
            let (digest, ordinal) = valid_pointer(&value)
                .ok_or_else(|| format!("{file} is not a valid tekdek current.json pointer"))?;
            let folder = absolute.parent().unwrap_or(Path::new("/"));
            let generation = folder
                .join("generations")
                .join(generation_name(&digest, ordinal));
            value = read_named(&generation, MAX_DIFF_BYTES)?;
            if !flow_generation_matches(&value, &digest) {
                return Err(format!(
                    "{file} generationDigest does not match the generation artifact"
                ));
            }
        }
        let kind = kind_of(&value)
            .ok_or_else(|| format!("{file} is not a tekdek diff, flow, or index"))?;
        let shown = absolute.to_string_lossy();
        let repo = match shown.find(&format!("/{PROJECT_STORE}/")) {
            Some(at) if at > 0 => Some(real_dir(&shown[..at])?.to_string_lossy().into_owned()),
            _ => None,
        };
        let field = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let name = match (options.get("name"), kind) {
            (Some(name), _) => name.to_owned(),
            (None, Kind::Diff) => field("name"),
            (None, Kind::Flow) => field("flowId"),
            (None, Kind::Index | Kind::StructDiff) => "index".to_owned(),
        };
        let attachment = Attachment {
            kind,
            name: &name,
            texts: vec![value.to_string()],
            repo,
            verified: false,
            via: Via::Attach,
            base_commit: None,
            head_commit: None,
        };
        self.attached(attachment, &thread)
    }

    fn freeze(&self, rest: &[String]) -> Done {
        let options = Options::parse(rest, &["repo", "name"])?;
        let [word] = options.words.as_slice() else {
            return Err(usage(
                "relay tekdek freeze <session> [--repo <root>] [--name <diff>]",
            ));
        };
        let thread = self.session_thread(word)?;
        let repo = real_dir(options.get("repo").unwrap_or("."))?;
        let name = match options.get("name") {
            Some(name) => name.to_owned(),
            None => only_diff(&repo)?,
        };
        if !is_tekdek_name(&name) {
            return Err(usage(&format!("\"{name}\" is not a diff name")));
        }
        let attachment = Attachment {
            kind: Kind::Diff,
            name: &name,
            texts: vec![verified_diff(&repo, &name)?],
            repo: Some(repo.to_string_lossy().into_owned()),
            verified: true,
            via: Via::Freeze,
            base_commit: None,
            head_commit: None,
        };
        self.attached(attachment, &thread)
    }

    fn index(&self, rest: &[String]) -> Done {
        let options = Options::parse(rest, &["repo", "base", "head", "name"])?;
        let shape =
            "relay tekdek index <session> [--repo <root>] [--base <ref> --head <ref>] [--name <n>]";
        let [word] = options.words.as_slice() else {
            return Err(usage(shape));
        };
        if options.get("base").is_some() != options.get("head").is_some() {
            return Err(usage(shape));
        }
        let thread = self.session_thread(word)?;
        let repo = real_dir(options.get("repo").unwrap_or("."))?;
        let temp = TempDir::new(&self.dir.join("cache"))?;
        let repo_text = repo.to_string_lossy().into_owned();
        let (Some(base), Some(head)) = (options.get("base"), options.get("head")) else {
            let head = commit_of(&repo, "HEAD").ok(); // Not a git checkout: the index has no commit.
            let attachment = Attachment {
                kind: Kind::Index,
                name: options.get("name").unwrap_or("index"),
                texts: vec![self.index_of(&repo, &temp.0, "head")?],
                repo: Some(repo_text),
                verified: false,
                via: Via::Index,
                base_commit: None,
                head_commit: head,
            };
            return self.attached(attachment, &thread);
        };
        let commits = [commit_of(&repo, base)?, commit_of(&repo, head)?];
        let mut texts = Vec::new();
        for (side, commit) in ["base", "head"].into_iter().zip(&commits) {
            let tree = temp.0.join(format!("{side}-tree"));
            git::add_worktree(&repo, &tree, commit).map_err(|error| error.to_string())?;
            let text = self.index_of(&tree, &temp.0, side);
            git::remove_worktree(&repo, &tree).map_err(|error| error.to_string())?;
            texts.push(text?);
        }
        let short = |commit: &str| commit.get(..7).unwrap_or(commit).to_owned();
        let name = options.get("name").map_or_else(
            || format!("{}..{}", short(&commits[0]), short(&commits[1])),
            str::to_owned,
        );
        let [base_commit, head_commit] = commits;
        let attachment = Attachment {
            kind: Kind::StructDiff,
            name: &name,
            texts,
            repo: Some(repo_text),
            verified: false,
            via: Via::Index,
            base_commit: Some(base_commit),
            head_commit: Some(head_commit),
        };
        self.attached(attachment, &thread)
    }

    fn list(&self, rest: &[String]) -> Done {
        let records: Vec<Record> = match rest {
            [] => list_records(&self.dir),
            [word] => {
                let thread = self.session_thread(word)?;
                read_record(&self.dir, &thread)
                    .map_err(|error| error.to_string())?
                    .map(|(record, _)| record)
                    .into_iter()
                    .collect()
            }
            _ => return Err(usage("relay tekdek list [<session>]")),
        };
        print!("{}", listing(&records));
        Ok(())
    }

    /// Writes one attachment and prints what was attached.
    fn attached(&self, attachment: Attachment, thread: &str) -> Done {
        let (entry, checked) =
            write_attachment(&self.dir, thread, attachment).map_err(|error| error.to_string())?;
        println!("{}", attached_line(&entry, &checked, thread));
        println!("Relay shows it on the session's Changes view.");
        Ok(())
    }

    /// Runs this tekdek's `index` into one temporary file and gives the graph text.
    fn index_of(&self, root: &Path, temp: &Path, side: &str) -> Result<String, String> {
        let file = format!("{side}.json");
        let out = temp.join(&file);
        let (root_text, out_text) = (root.to_string_lossy(), out.to_string_lossy());
        tool(
            &self.tekdek_bin,
            &["index", &root_text, "--output", &out_text],
        )?;
        read_json(temp, &[&file], MAX_GRAPH_BYTES, None)
            .map(|found| found.value.to_string())
            .map_err(|error| error.to_string())
    }

    /// The session thread a word names.
    ///
    /// `--latest` and a session key always ask `relay resolve-session`. A thread id
    /// asks Relay when Relay set `RELAY_BIN` (an agent's own thread leads to its
    /// session); otherwise it is taken as it is.
    fn session_thread(&self, word: &str) -> Result<String, String> {
        let needs_relay = word == "--latest" || is_opaque(word, SESSION_KEY_LENGTH);
        let thread = match (&self.relay_bin, needs_relay) {
            (None, false) => word.to_owned(),
            (relay, _) => {
                let relay = relay.clone().unwrap_or_else(|| PathBuf::from("relay"));
                let out = tool(&relay, &["resolve-session", word])?;
                out.lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .unwrap_or_default()
                    .to_owned()
            }
        };
        let plain = !thread.is_empty()
            && thread.chars().count() <= MAX_THREAD_CHARS
            && !thread.chars().any(|c| c.is_whitespace() || c.is_control());
        if plain {
            Ok(thread)
        } else {
            Err(usage(&format!("no T3 thread for \"{word}\"")))
        }
    }
}

/// The one frozen diff of a repo, when it has exactly one.
fn only_diff(repo: &Path) -> Result<String, String> {
    let found: Vec<String> = list_dir(repo, &[PROJECT_STORE, diff::DIFFS])
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(name, _)| name.strip_suffix(".json").map(str::to_owned))
        .collect();
    match found.as_slice() {
        [one] => Ok(one.clone()),
        [] => {
            let at = repo.join(PROJECT_STORE).join(diff::DIFFS);
            Err(usage(&format!(
                "no frozen diff in {}: run tekdek diff import first",
                at.display()
            )))
        }
        many => Err(usage(&format!(
            "several diffs are frozen; pick one with --name: {}",
            many.join(", ")
        ))),
    }
}

/// Verifies one frozen diff with tekdek and gives the bytes it verified.
///
/// The bytes are read and hashed before the verify and again after it. A file
/// that changed while verify ran is refused, so what is attached as verified is
/// what tekdek checked.
fn verified_diff(repo: &Path, name: &str) -> Result<String, String> {
    let file = format!("{name}.json");
    let parts = [PROJECT_STORE, diff::DIFFS, file.as_str()];
    let before = read_text(repo, &parts, MAX_DIFF_BYTES).map_err(|error| error.to_string())?;
    let report =
        diff::verify(&repo.join(PROJECT_STORE), name).map_err(|error| error.to_string())?;
    if !report.valid {
        let issues: Vec<String> = report
            .issues
            .iter()
            .map(|issue| format!("{}: {}", issue.path, issue.message))
            .collect();
        return Err(format!(
            "tekdek diff verify {name} failed:\n  {}",
            issues.join("\n  ")
        ));
    }
    let after = read_text(repo, &parts, MAX_DIFF_BYTES).map_err(|error| error.to_string())?;
    if sha256_hex(before.as_bytes()) != sha256_hex(after.as_bytes()) {
        let shown = repo.join(PROJECT_STORE).join(diff::DIFFS).join(&file);
        return Err(format!(
            "{} changed while tekdek diff verify ran; run relay tekdek freeze again",
            shown.display()
        ));
    }
    Ok(after)
}

fn commit_of(repo: &Path, reference: &str) -> Result<String, String> {
    if reference.starts_with('-') {
        return Err(usage(&format!("\"{reference}\" is not a git ref")));
    }
    git::commit(repo, reference).map_err(|error| error.to_string())
}

fn attached_line(entry: &Entry, checked: &Described, thread: &str) -> String {
    let (count, unit) = match checked.counts.steps_after {
        0 => (checked.counts.nodes, "symbols"),
        steps => (steps, "steps"),
    };
    let verified = if entry.verified { " (verified)" } else { "" };
    format!(
        "Attached {} \"{}\" to {thread}{verified}: {count} {unit}.",
        entry.kind.as_str(),
        entry.name
    )
}

fn listing(records: &[Record]) -> String {
    if records.is_empty() {
        return "No Tekdek artifact is attached.\n".to_owned();
    }
    let mut text = String::new();
    for record in records {
        text.push_str(&record.thread_id);
        text.push('\n');
        for a in &record.artifacts {
            let how = if a.verified {
                "verified"
            } else {
                a.via.as_str()
            };
            let repo = a
                .repo
                .as_deref()
                .map(|repo| format!("  {repo}"))
                .unwrap_or_default();
            let _ = writeln!(
                text,
                "  {:<11} {:<24} {:<8} {}{repo}",
                a.kind.as_str(),
                a.name,
                how,
                a.attached_at
            );
        }
    }
    text
}

// -----------------------------------------------------------------------------
// Install
// -----------------------------------------------------------------------------

/// Installs this tekdek binary into Relay: `tekdek relay-ext install [--relay <relay-bin>]`.
pub(super) fn install(arguments: &[String]) -> Done {
    let options = Options::parse(arguments, &["relay"])?;
    if !options.words.is_empty() {
        return Err(usage("tekdek relay-ext install [--relay <relay-bin>]"));
    }
    let exe = std::env::current_exe()
        .map_err(|error| format!("cannot find this tekdek binary: {error}"))?;
    let exe = fs::canonicalize(&exe).unwrap_or(exe);
    let bundle = TempDir::new(&std::env::temp_dir())?;
    stage_bundle(&bundle.0, &exe)?;
    let relay = options.get("relay").unwrap_or("relay");
    let status = Command::new(relay)
        .args(["extension", "install"])
        .arg(&bundle.0)
        .status()
        .map_err(|error| format!("cannot run {relay}: {error}"))?;
    if status.success() {
        println!(
            "Installed tekdek {} as a Relay extension: {}",
            env!("CARGO_PKG_VERSION"),
            exe.display()
        );
        Ok(())
    } else {
        Err(format!("{relay} extension install failed: {status}"))
    }
}

/// Writes the bundle into `folder`: the manifest bound to `exe`, and the page files.
fn stage_bundle(folder: &Path, exe: &Path) -> Done {
    let mut manifest: Value = serde_json::from_str(MANIFEST)
        .map_err(|error| format!("the bundled manifest is not JSON: {error}"))?;
    let exe_text = exe.to_string_lossy();
    for part in ["backend", "cli"] {
        let command = manifest
            .get_mut(part)
            .and_then(|entry| entry.get_mut("command"))
            .ok_or_else(|| format!("the bundled manifest has no {part}.command"))?;
        *command = Value::from(exe_text.as_ref());
    }
    let write = |path: &Path, text: &[u8]| {
        fs::write(path, text).map_err(|error| format!("cannot write {}: {error}", path.display()))
    };
    let mut text = serde_json::to_string_pretty(&manifest).map_err(|error| error.to_string())?;
    text.push('\n');
    write(&folder.join("manifest.json"), text.as_bytes())?;
    let ui = folder.join("ui");
    fs::create_dir_all(&ui).map_err(|error| format!("cannot create {}: {error}", ui.display()))?;
    for (name, body) in UI_FILES {
        write(&ui.join(name), body.as_bytes())?;
    }
    Ok(())
}

// -----------------------------------------------------------------------------
// Support
// -----------------------------------------------------------------------------

/// `--key value` options and positional words. `--latest` is a positional session word.
struct Options {
    words: Vec<String>,
    named: HashMap<String, String>,
}

impl Options {
    fn parse(arguments: &[String], allowed: &[&str]) -> Result<Self, String> {
        let mut out = Self {
            words: Vec::new(),
            named: HashMap::new(),
        };
        let mut words = arguments.iter();
        while let Some(word) = words.next() {
            let Some(key) = word.strip_prefix("--").filter(|_| word != "--latest") else {
                out.words.push(word.clone());
                continue;
            };
            match words.next() {
                Some(value)
                    if allowed.contains(&key)
                        && !value.starts_with("--")
                        && !out.named.contains_key(key) =>
                {
                    out.named.insert(key.to_owned(), value.clone());
                }
                _ => {
                    return Err(usage(&format!(
                        "option {word} is unknown here, repeated, or has no value"
                    )));
                }
            }
        }
        Ok(out)
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.named.get(key).map(String::as_str)
    }
}

/// A private temporary folder, removed however the command ends.
struct TempDir(PathBuf);

impl TempDir {
    fn new(parent: &Path) -> Result<Self, String> {
        let cannot = |error: std::io::Error| {
            format!("cannot create a folder in {}: {error}", parent.display())
        };
        fs::DirBuilder::new()
            .recursive(true)
            .mode(DIR_MODE_PRIVATE)
            .create(parent)
            .map_err(cannot)?;
        let stamp = jiff::Timestamp::now().as_nanosecond();
        let folder = parent.join(format!("{NAME}-relay-ext-{}-{stamp}", std::process::id()));
        fs::DirBuilder::new()
            .mode(DIR_MODE_PRIVATE)
            .create(&folder)
            .map_err(cannot)?;
        Ok(Self(folder))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `path.resolve`: a path made absolute against the working folder, `.` and `..` folded without following links.
fn absolute(file: &str) -> Result<PathBuf, String> {
    let current = std::env::current_dir()
        .map_err(|error| format!("cannot read the working folder: {error}"))?;
    let mut out = PathBuf::from("/");
    for part in current.join(file).components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    Ok(out)
}

fn real_dir(dir: &str) -> Result<PathBuf, String> {
    let real =
        fs::canonicalize(absolute(dir)?).map_err(|error| usage(&format!("{dir}: {error}")))?;
    if !real.is_dir() {
        return Err(usage(&format!("{dir} is not a folder")));
    }
    Ok(real)
}

/// Reads a JSON file the user named with every check the worker applies.
///
/// No part below the working folder (or the file's own folder, outside it) may
/// be a link; the file must be regular and under the cap.
fn read_named(file: &Path, cap: u64) -> Result<Arc<Value>, String> {
    let shown = file.display();
    let current = std::env::current_dir()
        .map_err(|error| format!("cannot read the working folder: {error}"))?;
    let base = if file.starts_with(&current) && file != current {
        current
    } else {
        file.parent()
            .map_or_else(|| PathBuf::from("/"), Path::to_path_buf)
    };
    let relative = file
        .strip_prefix(&base)
        .map_err(|_| format!("cannot attach {shown}: outside its folder"))?;
    let parts: Vec<String> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    read_json(&base, &parts, cap, None)
        .map(|found| found.value)
        .map_err(|error| format!("cannot attach {shown}: {error}"))
}

/// Runs a tool with no input and a time limit, and gives its trimmed output; its error output goes into the failure.
fn tool(bin: &Path, arguments: &[&str]) -> Result<String, String> {
    let name = format!(
        "{} {}",
        bin.file_name().map_or_else(
            || bin.display().to_string(),
            |name| name.to_string_lossy().into_owned()
        ),
        arguments.first().unwrap_or(&"")
    );
    let mut child = Command::new(bin)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("{name} failed: {error}"))?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_string(&mut text);
            }
            text
        })
    };
    let out = drain(
        child
            .stdout
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    );
    let err = drain(
        child
            .stderr
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    );
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("{name} failed: {error}"))?
        {
            break Some(status);
        }
        if started.elapsed() > TOOL_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(TOOL_POLL);
    };
    let (stdout, stderr) = (
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    );
    match status {
        Some(status) if status.success() => Ok(stdout.trim().to_owned()),
        Some(_) => Err(format!("{name} failed: {}", stderr.trim())),
        None => Err(format!(
            "{name} failed: no answer within {} s",
            TOOL_TIMEOUT.as_secs()
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn stub(folder: &Path, name: &str, body: &str) -> PathBuf {
        let bin = folder.join(name);
        fs::write(&bin, format!("#!/bin/sh\n{body}\n")).expect("write stub");
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).expect("chmod stub");
        bin
    }

    #[test]
    fn sessions_resolve_through_relay_or_stand_as_thread_ids() {
        let dir = tempfile::tempdir().expect("temp dir");
        let cli = |relay: Option<PathBuf>| Cli {
            dir: dir.path().join("data"),
            relay_bin: relay,
            tekdek_bin: PathBuf::from("tekdek"),
        };
        assert_eq!(
            cli(None).session_thread("thread-1").as_deref(),
            Ok("thread-1")
        );
        let relay = stub(
            dir.path(),
            "relay",
            r#"[ "$1" = resolve-session ] && echo "resolved-$2""#,
        );
        assert_eq!(
            cli(Some(relay.clone()))
                .session_thread("--latest")
                .as_deref(),
            Ok("resolved---latest")
        );
        assert_eq!(
            cli(Some(relay)).session_thread("Ab3_-xyz0123").as_deref(),
            Ok("resolved-Ab3_-xyz0123")
        );
        let silent = stub(dir.path(), "silent", "exit 0");
        assert!(cli(Some(silent)).session_thread("thread-1").is_err());
        let failing = stub(dir.path(), "failing", "echo nope >&2; exit 3");
        let error = cli(Some(failing))
            .session_thread("--latest")
            .expect_err("relay failed");
        assert!(error.contains("nope"), "{error}");
        assert!(cli(None).session_thread("two words").is_err());
    }

    #[test]
    fn options_take_known_values_once_and_latest_is_a_word() {
        let words = |list: &[&str]| {
            list.iter()
                .map(|word| (*word).to_owned())
                .collect::<Vec<_>>()
        };
        let parsed = Options::parse(&words(&["--latest", "--name", "n", "f.json"]), &["name"])
            .expect("parse");
        assert_eq!(parsed.words, ["--latest", "f.json"]);
        assert_eq!(parsed.get("name"), Some("n"));
        for bad in [
            &["--bogus", "x"][..],
            &["--name"],
            &["--name", "--repo"],
            &["--name", "a", "--name", "b"],
        ] {
            assert!(
                Options::parse(&words(bad), &["name", "repo"]).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn attach_checks_a_diff_and_a_current_pointer_and_list_shows_them() {
        let (_keep, root) = super::super::tests::worktree();
        let data = tempfile::tempdir().expect("data dir");
        let cli = Cli {
            dir: data.path().join("data"),
            relay_bin: None,
            tekdek_bin: PathBuf::from("tekdek"),
        };
        let word = |path: PathBuf| path.to_string_lossy().into_owned();
        let store = root.join(PROJECT_STORE);
        let diff = word(store.join(diff::DIFFS).join("demo-diff.json"));
        cli.attach(&["thread-1".to_owned(), diff])
            .expect("attach the diff");
        let pointer = store
            .join("flows")
            .join(super::super::tests::DEMO_FLOW)
            .join("current.json");
        cli.attach(&["thread-1".to_owned(), word(pointer)])
            .expect("attach the flow");
        let stale = store.join("flows").join("old-flow").join("current.json");
        let error = cli
            .attach(&["thread-1".to_owned(), word(stale)])
            .expect_err("stale flow");
        assert!(error.contains("stale_schema"), "{error}");
        let records = list_records(&cli.dir);
        let text = listing(&records);
        assert!(text.starts_with("thread-1\n"), "{text}");
        assert!(text.contains("diff        demo-diff"), "{text}");
        assert!(
            text.contains(&format!("flow        {}", super::super::tests::DEMO_FLOW)),
            "{text}"
        );
        assert!(
            text.contains(&root.to_string_lossy().into_owned()),
            "the repo is recorded: {text}"
        );
        assert_eq!(listing(&[]), "No Tekdek artifact is attached.\n");
    }

    #[test]
    fn install_binds_the_manifest_to_this_binary_and_ships_the_page_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        stage_bundle(dir.path(), Path::new("/opt/tekdek/bin/tekdek")).expect("stage");
        let manifest: Value = serde_json::from_str(
            &fs::read_to_string(dir.path().join("manifest.json")).expect("manifest"),
        )
        .expect("json");
        assert_eq!(manifest["schemaVersion"], 1);
        assert_eq!(manifest["name"], NAME);
        assert_eq!(manifest["backend"]["command"], "/opt/tekdek/bin/tekdek");
        assert_eq!(
            manifest["backend"]["args"],
            serde_json::json!(["relay-ext", "serve"])
        );
        assert_eq!(manifest["cli"]["command"], "/opt/tekdek/bin/tekdek");
        for file in ["ui/tekdek.css", "ui/tekdek.js"] {
            assert!(dir.path().join(file).is_file(), "{file}");
            assert!(manifest.to_string().contains(file), "{file}");
        }
    }
}
