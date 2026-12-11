//! Session changes.
//!
//! This module answers the three routes from the session that Relay sends with
//! each request: the file edits T3 Code recorded for the coordinator and every
//! agent (`/changes`, `/change`), and the session's Tekdek artifacts as system
//! diffs (`/system`). It reads only: edit payloads come from Relay through the
//! `Host`, and nothing is written. Every file row and artifact id is an opaque
//! keyed digest of this process.
//!
//! # Sections
//!
//! `Session` holds what Relay sends of one session.
//! `Bodies` holds the route bodies.
//! `Reader` loads one session and answers the routes.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{
    CHANGES_API_VERSION, MAX_CHANGE_LINES, MAX_EDIT_CACHE, MAX_EDITS_PER_PAGE, OPAQUE_ID_LENGTH,
    REVISION_LENGTH, SALT_BYTES, SESSION_KEY_LENGTH,
    artifacts::{Artifact, Cache, attached_artifacts, git_head, store_artifacts},
    is_opaque, keyed_digest,
    patch::{Edit, PatchLine, edits_of},
    random_salt,
    read::{Recent, safe_parse},
    schema::{Counts, Kind},
    sha256_hex,
    views::{ViewInput, system_view},
};

/// Statuses of an item whose edit did not land. Only "completed" counts as applied; a running edit is held out.
const FAILED: [&str; 4] = ["failed", "error", "cancelled", "interrupted"];
const COMPLETED: &str = "completed";
const COVERAGE_LABEL: &str = "Recorded file edits (shell commands untracked)";

// -----------------------------------------------------------------------------
// Session
// -----------------------------------------------------------------------------

/// One session as Relay sends it with a request. Unknown fields are ignored, so Relay can add fields.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Session {
    pub key: String,
    pub thread_id: String,
    #[serde(default)]
    pub roots: Vec<Root>,
    #[serde(default)]
    pub contributors: Vec<Contributor>,
    #[serde(default)]
    pub edits: Vec<EditRow>,
}

/// A folder T3 says the session worked in, and which record said so.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Root {
    pub path: String,
    pub source: String,
    #[serde(default)]
    pub branch: Option<String>,
}

/// The coordinator or one agent, with the hue the page draws its line in.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Contributor {
    pub id: String,
    pub name: String,
    pub role: String,
    #[serde(default)]
    pub model: Option<String>,
    /// "lead" for the coordinator, the line's hue index for an agent, or null.
    #[serde(default)]
    pub hue: Value,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub t3_url: Option<String>,
}

/// One `file_change` item and who made it. Its payload stays with Relay.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EditRow {
    pub thread: String,
    #[serde(default)]
    pub run: Option<String>,
    #[serde(default)]
    pub turn: Option<i64>,
    pub ordinal: i64,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub at: Option<String>,
    pub contributor_id: String,
    /// With `thread`, `ordinal`, `at`, and `status` it keys the edit cache.
    pub payload_len: i64,
}

/// Relay's side of the worker: the payloads of recorded edits.
pub(super) trait Host {
    /// The payload of each `(thread, ordinal)` item, in order; None for an item Relay has no payload for.
    ///
    /// # Errors
    /// Returns a message when Relay cannot answer.
    fn edit_payloads(&mut self, items: &[(String, i64)]) -> Result<Vec<Option<String>>, String>;
}

/// Why a route fails: a bad request, or a failure on the worker's side.
#[derive(Debug)]
pub(super) enum RouteError {
    BadRequest(String),
    Failed(String),
}

/// A route's body: None when the session or the id names nothing.
type Body = Result<Option<Value>, RouteError>;

fn bad(message: impl Into<String>) -> RouteError {
    RouteError::BadRequest(message.into())
}

// -----------------------------------------------------------------------------
// Bodies
// -----------------------------------------------------------------------------

/// One file the session edited, as `/api/changes` lists it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FileRow {
    pub id: String,
    pub path: String,
    pub worktree_id: Option<String>,
    pub display_path: String,
    pub added: u64,
    pub removed: u64,
    pub edits: usize,
    pub write_only: bool,
    pub contributors: Vec<String>,
    pub turns: Vec<i64>,
    pub latest_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FailedFile {
    id: String,
    path: String,
    worktree_id: Option<String>,
    display_path: String,
    contributor: String,
    turn: Option<i64>,
    at: Option<String>,
    reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ContributorTotals {
    #[serde(flatten)]
    who: Contributor,
    applied_edits: usize,
    failed_edits: usize,
    files: usize,
    added: u64,
    removed: u64,
}

/// What the recorded edits cover, said honestly: shell commands record no file edits.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Coverage {
    applied_edits: usize,
    failed_edits: usize,
    multi_file_rows: usize,
    missing_run_id: usize,
    write_only_rows: usize,
    command_edits_untracked: bool,
    label: &'static str,
}

/// A folder the session worked in, with a label that tells same-named folders apart.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Worktree {
    pub id: String,
    pub path: String,
    #[serde(skip)]
    real: String,
    pub label: String,
    pub branch: Option<String>,
    pub source: String,
    #[serde(skip)]
    commit: Option<String>,
}

/// An artifact with its id, the worktree it belongs to, and how its head commit matches the session's checkouts.
struct Listed {
    artifact: Artifact,
    worktree_id: Option<String>,
    id: String,
    commit_match: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PublicArtifact<'a> {
    id: &'a str,
    worktree_id: Option<&'a str>,
    kind: &'static str,
    name: &'a str,
    schema_status: &'static str,
    schema_note: Option<&'a str>,
    commit_match: Option<&'static str>,
    base_commit: Option<&'a str>,
    head_commit: Option<&'a str>,
    behavior: Option<&'a str>,
    counts: &'a Counts,
    source: &'static str,
}

impl<'a> From<&'a Listed> for PublicArtifact<'a> {
    fn from(a: &'a Listed) -> Self {
        let d = &a.artifact.described;
        PublicArtifact {
            id: &a.id,
            worktree_id: a.worktree_id.as_deref(),
            kind: a.artifact.kind.as_str(),
            name: &a.artifact.name,
            schema_status: d.status.schema_status.as_str(),
            schema_note: d.status.schema_note.as_deref(),
            commit_match: a.commit_match,
            base_commit: d.base_commit.as_deref(),
            head_commit: d.head_commit.as_deref(),
            behavior: d.behavior.as_deref(),
            counts: &d.counts,
            source: a.artifact.source,
        }
    }
}

#[derive(Serialize)]
struct Totals {
    files: usize,
    added: u64,
    removed: u64,
    edits: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ChangesBody<'a> {
    schema_version: u64,
    revision: &'a str,
    session_key: &'a str,
    worktrees: &'a [Worktree],
    contributors: &'a [ContributorTotals],
    coverage: &'a Coverage,
    evidence_tier: u8,
    evidence_label: &'static str,
    totals: Totals,
    artifacts: Vec<PublicArtifact<'a>>,
    files: Vec<&'a FileRow>,
    failed_files: &'a [FailedFile],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EditView<'a> {
    item_id: &'a str,
    kind: &'static str,
    status: Option<&'a str>,
    contributor_id: &'a str,
    contributor_name: Option<&'a str>,
    hue: Value,
    run_id: Option<&'a str>,
    turn: Option<i64>,
    at: Option<&'a str>,
    added: u64,
    removed: u64,
    patch_status: &'static str,
    lines: &'a [PatchLine],
    truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ChangeBody<'a> {
    schema_version: u64,
    revision: &'a str,
    stale_revision: bool,
    id: &'a str,
    path: &'a str,
    display_path: &'a str,
    status: &'static str,
    total_edits: usize,
    cursor: usize,
    next_cursor: Option<usize>,
    edits: Vec<EditView<'a>>,
}

// -----------------------------------------------------------------------------
// Reader
// -----------------------------------------------------------------------------

/// One recorded item with the id it is known by and its edits' counts.
struct Item {
    row: EditRow,
    id: String,
    edits: Arc<Vec<Edit>>,
}

struct FileState {
    row: FileRow,
    /// (item position, path position within the item), in date order.
    list: Vec<(usize, usize)>,
}

impl FileState {
    /// Adds one applied edit of this file.
    fn add(&mut self, row: &EditRow, edit: &Edit, at: (usize, usize)) {
        self.row.added += edit.added;
        self.row.removed += edit.removed;
        self.row.edits += 1;
        self.row.write_only &= edit.write_only;
        if let Some(when) = &row.at
            && when.as_str() > self.row.latest_at.as_deref().unwrap_or_default()
        {
            self.row.latest_at = Some(when.clone());
        }
        if !self.row.contributors.contains(&row.contributor_id) {
            self.row.contributors.push(row.contributor_id.clone());
        }
        if let Some(turn) = row.turn.filter(|t| !self.row.turns.contains(t)) {
            self.row.turns.push(turn);
        }
        self.list.push(at);
    }
}

/// The edits of one session, counted by contributor and by file.
struct Tally {
    contributors: Vec<ContributorTotals>,
    coverage: Coverage,
    files: Vec<FileState>,
    failed_files: Vec<FailedFile>,
}

/// Everything the three routes need of one session.
struct State {
    set: Session,
    items: Vec<Item>,
    worktrees: Vec<Worktree>,
    artifacts: Vec<Listed>,
    contributors: Vec<ContributorTotals>,
    coverage: Coverage,
    files: Vec<FileState>,
    failed_files: Vec<FailedFile>,
    revision: String,
}

/// A payload as an object, or an empty one: a payload T3 could not write whole keeps its edit, with no patch.
fn parsed_payload(payload: Option<&str>) -> Map<String, Value> {
    match safe_parse(payload.unwrap_or("null").as_bytes()) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// `path.resolve` of an absolute path: `.` and `..` folded, repeated and trailing separators dropped.
fn resolve(p: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

/// A folder as one key, whatever link leads to it. A folder that is gone keeps its own name.
fn real_of(p: &str) -> String {
    std::fs::canonicalize(p).map_or_else(|_| p.to_string(), |r| r.to_string_lossy().into_owned())
}

fn worktrees_of(roots: &[Root], repos: &[String]) -> Vec<Worktree> {
    let mut list: Vec<Worktree> = Vec::new();
    let candidates = roots
        .iter()
        .map(|r| (r.path.as_str(), r.source.clone(), r.branch.clone()))
        .chain(
            repos
                .iter()
                .map(|p| (p.as_str(), "attachment".to_owned(), None)),
        );
    for (path, source, branch) in candidates {
        if !path.starts_with('/') {
            continue;
        }
        let path = resolve(path);
        let real = real_of(&path);
        if list.iter().any(|w| w.real == real) {
            continue;
        }
        let (commit, head_branch) = git_head(Path::new(&path));
        list.push(Worktree {
            id: format!("wt_{}", list.len()),
            label: path.rsplit('/').next().unwrap_or_default().to_string(),
            branch: branch.or(head_branch),
            source,
            commit,
            real,
            path,
        });
    }
    // Same-named folders (/a/feature and /b/feature) get the shortest tail that tells them apart.
    let labels: Vec<String> = list.iter().map(|w| w.label.clone()).collect();
    for (i, label) in labels.iter().enumerate() {
        let group: Vec<usize> = (0..list.len()).filter(|&k| labels[k] == *label).collect();
        if group.len() < 2 {
            continue;
        }
        let path = list[i].path.clone();
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let chosen = (2..=parts.len()).find_map(|depth| {
            let candidate = if depth == parts.len() {
                path.clone()
            } else {
                parts[parts.len() - depth..].join("/")
            };
            let unique = group.iter().all(|&k| {
                k == i
                    || (list[k].path != candidate
                        && !list[k].path.ends_with(&format!("/{candidate}")))
            });
            unique.then_some(candidate)
        });
        list[i].label = chosen.unwrap_or(path);
    }
    list
}

/// The worktree a file is in (the deepest one), and its path inside it; or no worktree and the path as recorded.
fn place_in(worktrees: &[Worktree], file: &str) -> (Option<String>, String) {
    let found = worktrees
        .iter()
        .filter(|w| file.starts_with('/') && file.starts_with(&format!("{}/", w.path)))
        .max_by_key(|w| w.path.len());
    match found {
        Some(w) => (Some(w.id.clone()), file[w.path.len() + 1..].to_string()),
        None => (None, file.to_string()),
    }
}

/// The session key of a query after every parameter is checked: none unknown, none repeated.
fn params(query: &[(String, String)], allowed: &[&str]) -> Result<String, RouteError> {
    if let Some((name, _)) = query
        .iter()
        .find(|(name, _)| !allowed.contains(&name.as_str()))
    {
        return Err(bad(format!("Unknown parameter: {name}")));
    }
    for name in allowed {
        if query.iter().filter(|(n, _)| n == name).count() > 1 {
            return Err(bad(format!("Repeated parameter: {name}")));
        }
    }
    match get(query, "session") {
        Some(session) if is_opaque(session, SESSION_KEY_LENGTH) => Ok(session.to_owned()),
        _ => Err(bad("session must be a session key")),
    }
}

fn get<'q>(query: &'q [(String, String)], name: &str) -> Option<&'q str> {
    query
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

/// The strongest evidence a session's valid artifacts give, as a tier and the label the page shows.
fn tier_of(artifacts: &[Listed]) -> (u8, &'static str) {
    let has = |test: &dyn Fn(&Listed) -> bool| {
        artifacts
            .iter()
            .any(|a| a.artifact.described.status.valid() && test(a))
    };
    if has(&|a| a.artifact.kind == Kind::Diff && a.commit_match == Some("verified")) {
        (1, "Verified system diff")
    } else if has(&|a| a.artifact.kind == Kind::Diff && a.artifact.source == "attachment") {
        (2, "Attached system diff")
    } else if has(&|a| matches!(a.artifact.kind, Kind::Diff | Kind::Flow)) {
        (2, "Reference flow")
    } else if has(&|a| a.artifact.kind == Kind::Index) {
        (2, "Indexed structure")
    } else if has(&|a| a.artifact.kind == Kind::StructDiff) {
        (3, "Offline structural diff")
    } else {
        (4, "Recorded file edits")
    }
}

/// Reads sessions' changes, keeping parsed artifacts and edit counts between polls.
pub(super) struct ChangeReader {
    salt: [u8; SALT_BYTES],
    /// The data folder that holds the attachment records.
    dir: PathBuf,
    artifacts: Cache,
    /// An item's id and edit counts, by everything that changes when T3 rewrites the item.
    edits: Recent<String, Counted>,
}

/// An item's id and its edits, counts only.
type Counted = (String, Arc<Vec<Edit>>);

/// The edit cache key of one item: everything that changes when T3 rewrites it.
fn edit_key(row: &EditRow) -> String {
    let at = row.at.as_deref().unwrap_or_default();
    let status = row.status.as_deref().unwrap_or_default();
    format!(
        "{}|{}|{at}|{status}|{}",
        row.thread, row.ordinal, row.payload_len
    )
}

/// The id T3 gave an item, or its thread and ordinal.
fn item_id_of(row: &EditRow, payload: &Map<String, Value>) -> String {
    payload
        .get("id")
        .and_then(Value::as_str)
        .map_or_else(|| format!("{}#{}", row.thread, row.ordinal), str::to_owned)
}

/// Asks the host for the payloads of `rows` in one call.
fn payloads_of(
    host: &mut dyn Host,
    rows: &[&EditRow],
) -> Result<Vec<Map<String, Value>>, RouteError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let items: Vec<(String, i64)> = rows
        .iter()
        .map(|row| (row.thread.clone(), row.ordinal))
        .collect();
    let payloads = host.edit_payloads(&items).map_err(RouteError::Failed)?;
    if payloads.len() != items.len() {
        return Err(RouteError::Failed(format!(
            "the host sent {} payloads for {} items",
            payloads.len(),
            items.len()
        )));
    }
    Ok(payloads
        .iter()
        .map(|payload| parsed_payload(payload.as_deref()))
        .collect())
}

impl ChangeReader {
    pub(super) fn new(dir: &Path) -> Self {
        Self {
            salt: random_salt(),
            dir: dir.to_path_buf(),
            artifacts: Cache::new(),
            edits: Recent::new(MAX_EDIT_CACHE),
        }
    }

    fn opaque(&self, text: &str) -> String {
        keyed_digest(&self.salt, text, OPAQUE_ID_LENGTH)
    }

    /// Each item's id and edits, counts only. Only new or rewritten items are fetched, in one host call.
    fn counts_of(
        &mut self,
        host: &mut dyn Host,
        rows: &[EditRow],
    ) -> Result<Vec<Counted>, RouteError> {
        let mut found: Vec<Option<Counted>> = rows
            .iter()
            .map(|row| self.edits.get(&edit_key(row)).cloned())
            .collect();
        let missing: Vec<usize> = (0..rows.len()).filter(|&k| found[k].is_none()).collect();
        let asked: Vec<&EditRow> = missing.iter().map(|&k| &rows[k]).collect();
        for (&k, payload) in missing.iter().zip(payloads_of(host, &asked)?) {
            let counted = (
                item_id_of(&rows[k], &payload),
                Arc::new(edits_of(&payload, false)),
            );
            self.edits.insert(edit_key(&rows[k]), counted.clone());
            found[k] = Some(counted);
        }
        Ok(found.into_iter().flatten().collect())
    }

    fn load(&mut self, host: &mut dyn Host, set: Session) -> Result<State, RouteError> {
        let (worktrees, artifacts) = self.artifacts_of(&set);
        // Edits in date order; the order of the thread breaks ties.
        let counted = self.counts_of(host, &set.edits)?;
        let mut items: Vec<Item> = set
            .edits
            .iter()
            .zip(counted)
            .map(|(row, (id, edits))| Item {
                row: row.clone(),
                id,
                edits,
            })
            .collect();
        items.sort_by(|a, b| {
            a.row
                .at
                .cmp(&b.row.at)
                .then(a.row.ordinal.cmp(&b.row.ordinal))
        });
        let tally = self.tally(&set.contributors, &items, &worktrees);
        let fingerprint = json!([
            items
                .iter()
                .map(|i| json!([i.id, i.row.status, i.row.at, i.row.payload_len]))
                .collect::<Vec<_>>(),
            artifacts
                .iter()
                .map(|a| json!([
                    a.id,
                    a.artifact.mtime,
                    a.artifact.described.status.schema_status.as_str()
                ]))
                .collect::<Vec<_>>(),
        ]);
        let revision = sha256_hex(fingerprint.to_string().as_bytes())[..REVISION_LENGTH].to_owned();
        let Tally {
            contributors,
            coverage,
            files,
            failed_files,
        } = tally;
        Ok(State {
            set,
            items,
            worktrees,
            artifacts,
            contributors,
            coverage,
            files,
            failed_files,
            revision,
        })
    }

    /// The session's worktrees, and its artifacts with their ids: attachments first, then each worktree's store.
    ///
    /// A store artifact with the kind and name of an attachment in the same worktree is left out.
    fn artifacts_of(&mut self, set: &Session) -> (Vec<Worktree>, Vec<Listed>) {
        let attached = attached_artifacts(&self.dir, &set.thread_id, &mut self.artifacts);
        let repos: Vec<String> = attached.iter().filter_map(|a| a.repo.clone()).collect();
        let worktrees = worktrees_of(&set.roots, &repos);
        let mut listed: Vec<(Artifact, Option<String>)> = Vec::new();
        let mut scoped = HashSet::new();
        for a in attached {
            let worktree_id = a.repo.as_deref().and_then(|repo| {
                let real = real_of(repo);
                worktrees
                    .iter()
                    .find(|w| w.real == real)
                    .map(|w| w.id.clone())
            });
            if let Some(id) = &worktree_id {
                scoped.insert(format!("{id}|{}|{}", a.kind.as_str(), a.name));
            }
            listed.push((a, worktree_id));
        }
        for wt in &worktrees {
            for a in store_artifacts(Path::new(&wt.path), &mut self.artifacts) {
                if scoped.insert(format!("{}|{}|{}", wt.id, a.kind.as_str(), a.name)) {
                    listed.push((
                        Artifact {
                            verified: false,
                            ..a
                        },
                        Some(wt.id.clone()),
                    ));
                }
            }
        }
        let artifacts: Vec<Listed> = listed
            .into_iter()
            .enumerate()
            .map(|(idx, (artifact, worktree_id))| {
                let id = self.opaque(
                    &[
                        "art",
                        artifact.source,
                        worktree_id.as_deref().unwrap_or_default(),
                        &artifact.reference,
                        artifact.kind.as_str(),
                        &artifact.name,
                        if artifact.verified { "v" } else { "u" },
                        &idx.to_string(),
                    ]
                    .join("|"),
                );
                let commit_match =
                    if artifact.kind != Kind::Diff || !artifact.described.status.valid() {
                        None
                    } else if artifact.verified {
                        Some("verified")
                    } else {
                        let head = artifact.described.head_commit.as_deref();
                        let mine = |w: &&Worktree| {
                            artifact.source != "repo_store"
                                || w.id.as_str() == worktree_id.as_deref().unwrap_or_default()
                        };
                        let matched = worktrees
                            .iter()
                            .filter(mine)
                            .any(|w| w.commit.is_some() && w.commit.as_deref() == head);
                        Some(if matched { "head_only" } else { "unmatched" })
                    };
                Listed {
                    artifact,
                    worktree_id,
                    id,
                    commit_match,
                }
            })
            .collect();

        (worktrees, artifacts)
    }

    /// Who edited which file how much: applied edits by file and contributor, and failed edits by file.
    fn tally(&self, people: &[Contributor], items: &[Item], worktrees: &[Worktree]) -> Tally {
        let mut contributors: Vec<ContributorTotals> = people
            .iter()
            .map(|c| ContributorTotals {
                who: c.clone(),
                applied_edits: 0,
                failed_edits: 0,
                files: 0,
                added: 0,
                removed: 0,
            })
            .collect();
        let index_of: HashMap<String, usize> = contributors
            .iter()
            .enumerate()
            .map(|(k, c)| (c.who.id.clone(), k))
            .collect();
        let mut coverage = Coverage {
            command_edits_untracked: true,
            label: COVERAGE_LABEL,
            ..Coverage::default()
        };
        let mut files: Vec<FileState> = Vec::new();
        let mut file_at: HashMap<String, usize> = HashMap::new();
        let mut failed_files = Vec::new();
        let mut touched: HashMap<usize, HashSet<String>> = HashMap::new();
        for (position, item) in items.iter().enumerate() {
            let row = &item.row;
            let edits = &item.edits;
            let who = index_of.get(&row.contributor_id).copied();
            if row.run.as_deref().is_none_or(str::is_empty) {
                coverage.missing_run_id += 1;
            }
            if edits.len() > 1 {
                coverage.multi_file_rows += 1;
            }
            let status = row.status.as_deref().unwrap_or_default();
            if FAILED.contains(&status) {
                coverage.failed_edits += 1;
                if let Some(k) = who {
                    contributors[k].failed_edits += 1;
                }
                failed_files.extend(
                    edits
                        .iter()
                        .map(|e| self.failed_file(worktrees, item, &e.path)),
                );
                continue;
            }
            if status != COMPLETED {
                continue; // An edit still running has not landed yet.
            }
            coverage.applied_edits += 1;
            if edits.iter().any(|e| e.write_only) {
                coverage.write_only_rows += 1;
            }
            if let Some(k) = who {
                contributors[k].applied_edits += 1;
            }
            for (part, e) in edits.iter().enumerate() {
                let at = *file_at.entry(e.path.clone()).or_insert_with(|| {
                    files.push(self.new_file(worktrees, &e.path));
                    files.len() - 1
                });
                files[at].add(row, e, (position, part));
                if let Some(k) = who {
                    contributors[k].added += e.added;
                    contributors[k].removed += e.removed;
                    touched.entry(k).or_default().insert(e.path.clone());
                }
            }
        }
        for (k, c) in contributors.iter_mut().enumerate() {
            c.files = touched.get(&k).map_or(0, HashSet::len);
        }
        for f in &mut files {
            f.row.turns.sort_unstable();
        }
        Tally {
            contributors,
            coverage,
            files,
            failed_files,
        }
    }

    fn new_file(&self, worktrees: &[Worktree], path: &str) -> FileState {
        let (worktree_id, display_path) = place_in(worktrees, path);
        FileState {
            row: FileRow {
                id: self.opaque(&format!("file|{path}")),
                path: path.to_owned(),
                worktree_id,
                display_path,
                added: 0,
                removed: 0,
                edits: 0,
                write_only: true,
                contributors: Vec::new(),
                turns: Vec::new(),
                latest_at: None,
            },
            list: Vec::new(),
        }
    }

    fn failed_file(&self, worktrees: &[Worktree], item: &Item, path: &str) -> FailedFile {
        let (worktree_id, display_path) = place_in(worktrees, path);
        FailedFile {
            id: self.opaque(&format!("fail|{}|{path}", item.id)),
            path: path.to_owned(),
            worktree_id,
            display_path,
            contributor: item.row.contributor_id.clone(),
            turn: item.row.turn,
            at: item.row.at.clone(),
            reason: item.row.status.clone(),
        }
    }

    /// `/changes?session=`: the session's edited files, contributors, coverage, artifacts, and evidence tier.
    pub(super) fn changes(
        &mut self,
        host: &mut dyn Host,
        query: &[(String, String)],
        session: Option<Session>,
    ) -> Body {
        params(query, &["session"])?;
        let Some(session) = session else {
            return Ok(None);
        };
        let state = self.load(host, session)?;
        let (evidence_tier, evidence_label) = tier_of(&state.artifacts);
        let body = ChangesBody {
            schema_version: CHANGES_API_VERSION,
            revision: &state.revision,
            session_key: &state.set.key,
            worktrees: &state.worktrees,
            contributors: &state.contributors,
            coverage: &state.coverage,
            evidence_tier,
            evidence_label,
            totals: Totals {
                files: state.files.len(),
                added: state.files.iter().map(|f| f.row.added).sum(),
                removed: state.files.iter().map(|f| f.row.removed).sum(),
                edits: state.coverage.applied_edits,
            },
            artifacts: state.artifacts.iter().map(PublicArtifact::from).collect(),
            files: state.files.iter().map(|f| &f.row).collect(),
            failed_files: &state.failed_files,
        };
        to_body(&body)
    }

    /// `/change?session=&revision=&id=[&cursor=]`: one file row's edits in date order, a page at a time.
    ///
    /// Only that page's payloads are fetched for their lines.
    pub(super) fn change(
        &mut self,
        host: &mut dyn Host,
        query: &[(String, String)],
        session: Option<Session>,
    ) -> Body {
        params(query, &["session", "revision", "id", "cursor"])?;
        let id = get(query, "id")
            .filter(|id| is_opaque(id, OPAQUE_ID_LENGTH))
            .ok_or_else(|| bad("id must be a file row id"))?;
        let revision = get(query, "revision")
            .filter(|r| {
                r.len() == REVISION_LENGTH
                    && r.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            .ok_or_else(|| bad("revision must be 16 hex characters"))?;
        let at = get(query, "cursor").unwrap_or("0");
        if at.is_empty() || at.len() > 9 || !at.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad("cursor must be a whole number"));
        }
        let cursor: usize = at
            .parse()
            .map_err(|_| bad("cursor must be a whole number"))?;
        let Some(session) = session else {
            return Ok(None);
        };
        let state = self.load(host, session)?;
        let Some(file) = state.files.iter().find(|f| f.row.id == id) else {
            return Ok(None);
        };
        if cursor > file.list.len() {
            return Err(bad("cursor is past the last edit"));
        }
        let end = (cursor + MAX_EDITS_PER_PAGE).min(file.list.len());
        let page = &file.list[cursor..end];
        let rows: Vec<&EditRow> = page
            .iter()
            .map(|&(position, _)| &state.items[position].row)
            .collect();
        let mut full: Vec<(usize, Edit)> = Vec::with_capacity(page.len());
        for (&(position, part), payload) in page.iter().zip(payloads_of(host, &rows)?) {
            // Checked: a payload T3 rewrote since the counts were read may hold fewer paths.
            if let Some(edit) = edits_of(&payload, true).into_iter().nth(part) {
                full.push((position, edit));
            }
        }
        let by_id: HashMap<&str, &ContributorTotals> = state
            .contributors
            .iter()
            .map(|c| (c.who.id.as_str(), c))
            .collect();
        let edits: Vec<EditView> = full
            .iter()
            .map(|(position, e)| {
                let item = &state.items[*position];
                let who = by_id.get(item.row.contributor_id.as_str());
                let lines = e.lines.as_deref().unwrap_or_default();
                EditView {
                    item_id: &item.id,
                    kind: e.kind,
                    status: item.row.status.as_deref(),
                    contributor_id: &item.row.contributor_id,
                    contributor_name: who.map(|c| c.who.name.as_str()),
                    hue: who.map_or(Value::Null, |c| c.who.hue.clone()),
                    run_id: item.row.run.as_deref().filter(|r| !r.is_empty()),
                    turn: item.row.turn,
                    at: item.row.at.as_deref(),
                    added: e.added,
                    removed: e.removed,
                    patch_status: e.patch_status,
                    lines: &lines[..lines.len().min(MAX_CHANGE_LINES)],
                    truncated: lines.len() > MAX_CHANGE_LINES,
                }
            })
            .collect();
        let kinds: HashSet<&str> = file
            .list
            .iter()
            .map(|&(position, part)| {
                state.items[position]
                    .edits
                    .get(part)
                    .map_or("patch_unavailable", |e| e.patch_status)
            })
            .collect();
        let status = match (kinds.len(), kinds.iter().next()) {
            (1, Some(&"new_only")) => "new_only",
            (1, Some(&"patch_unavailable")) => "patch_unavailable",
            _ => "ok",
        };
        let body = ChangeBody {
            schema_version: CHANGES_API_VERSION,
            revision: &state.revision,
            stale_revision: revision != state.revision,
            id,
            path: &file.row.path,
            display_path: &file.row.display_path,
            status,
            total_edits: file.list.len(),
            cursor,
            next_cursor: (end < file.list.len()).then_some(end),
            edits,
        };
        to_body(&body)
    }

    /// `/system?session=&artifact=`: one artifact as a system diff, flow, index, or structural diff.
    ///
    /// An artifact that fails its schema check answers with its status and versions, and nothing of its contents.
    pub(super) fn system(
        &mut self,
        host: &mut dyn Host,
        query: &[(String, String)],
        session: Option<Session>,
    ) -> Body {
        params(query, &["session", "artifact"])?;
        let id = get(query, "artifact")
            .filter(|id| is_opaque(id, OPAQUE_ID_LENGTH))
            .ok_or_else(|| bad("artifact must be an artifact id"))?;
        let Some(session) = session else {
            return Ok(None);
        };
        let state = self.load(host, session)?;
        let Some(listed) = state.artifacts.iter().find(|a| a.id == id) else {
            return Ok(None);
        };
        let artifact = &listed.artifact;
        let described = &artifact.described;
        let status = &described.status;
        let mut body = Map::new();
        body.insert("schemaVersion".into(), json!(CHANGES_API_VERSION));
        body.insert("artifactId".into(), json!(listed.id));
        body.insert("kind".into(), json!(artifact.kind.as_str()));
        body.insert("name".into(), json!(artifact.name));
        body.insert("schemaStatus".into(), json!(status.schema_status.as_str()));
        body.insert("schemaNote".into(), json!(status.schema_note));
        let Some(payload) = described.payload.as_ref().filter(|_| status.valid()) else {
            body.insert("expectedSchema".into(), json!(status.expected_schema));
            body.insert("foundSchema".into(), status.found_schema.clone());
            return Ok(Some(Value::Object(body)));
        };
        let files: Vec<&FileRow> = state.files.iter().map(|f| &f.row).collect();
        let input = ViewInput {
            kind: artifact.kind,
            payload,
            symbols: described.symbols.as_deref(),
            worktree_id: listed.worktree_id.as_deref(),
            base_commit: described.base_commit.as_deref(),
            head_commit: described.head_commit.as_deref(),
        };
        let view = system_view(&input, &files, state.worktrees.len());
        body.insert("revision".into(), json!(state.revision));
        body.insert("worktreeId".into(), json!(listed.worktree_id));
        body.insert("commitMatch".into(), json!(listed.commit_match));
        body.insert("source".into(), json!(artifact.source));
        body.extend(view);
        if artifact.kind == Kind::Diff {
            let label = if listed.commit_match == Some("verified") {
                "Verified system diff"
            } else if artifact.source == "attachment" {
                "Attached system diff"
            } else {
                "Reference flow"
            };
            body.insert("referenceLabel".into(), json!(label));
        }
        Ok(Some(Value::Object(body)))
    }
}

fn to_body(body: &impl Serialize) -> Body {
    serde_json::to_value(body)
        .map(Some)
        .map_err(|error| RouteError::Failed(error.to_string()))
}
