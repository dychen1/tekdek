//! Relay extension tests.
//!
//! These tests drive the worker and the attachments with tekdek's own `demo/`
//! artifacts: schema checks, the Before | After diff model, structural diffs,
//! edit attribution and paging, evidence tiers, and the NDJSON protocol with its
//! `edit_payloads` host call.

use std::{
    collections::HashMap,
    fs,
    io::Cursor,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde_json::{Value, json};

use super::{
    DIR_MODE_PRIVATE, FILE_MODE_PRIVATE, MAX_EDITS_PER_PAGE,
    artifacts::{Attachment, Via, read_record, record_name, write_attachment},
    changes::{ChangeReader, Host, RouteError, Session},
    model::{build_diff_model, symbol_diff},
    schema::{Kind, Payload, SchemaStatus, describe, diff_status, flow_status, index_status},
    serve::serve,
};

pub(super) const COMMIT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
pub(super) const COMMIT_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const DIGEST: &str = "sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const GONE_STEP: &str = "st-00000000000000aa";
pub(super) const DEMO_FLOW: &str = "flow-generation";
const DEMO_GENERATION: &str = "1-bf0bc47a8b95.json";
const THREAD: &str = "thread-lead";
const SESSION_KEY: &str = "Ab3_-xyz0123";

// -----------------------------------------------------------------------------
// Fixtures
// -----------------------------------------------------------------------------

fn demo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("demo")
}

fn read_value(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("read fixture")).expect("fixture JSON")
}

/// The demo's frozen flow generation: 21 steps in 4 clusters.
pub(super) fn demo_flow() -> Value {
    read_value(
        &demo()
            .join("flows")
            .join(DEMO_FLOW)
            .join("generations")
            .join(DEMO_GENERATION),
    )
}

fn step_id(flow: &Value, at: usize) -> String {
    flow["intent"]["steps"][at]["id"]
        .as_str()
        .expect("step id")
        .to_owned()
}

/// A system diff on the demo flow: step 0 changed, step 2 new, and one base step removed.
pub(super) fn demo_diff() -> Value {
    let head = demo_flow();
    let mut base = head.clone();
    let steps = base["intent"]["steps"].as_array_mut().expect("steps");
    steps.remove(2);
    let mut gone = steps[0].clone();
    gone["id"] = json!(GONE_STEP);
    gone["title"] = json!("Read the old flag");
    steps.push(gone);
    let common: Vec<Value> = head["intent"]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .enumerate()
        .filter(|(at, _)| *at != 2)
        .map(|(_, step)| json!({"before": step["id"], "after": step["id"]}))
        .collect();
    let line = |op: &str, text: &str| json!({"op": op, "text": text});
    json!({
        "kind": "tekdek.diff", "schemaVersion": 1, "name": "demo-diff",
        "base": {"commit": COMMIT_A, "flow": base}, "head": {"commit": COMMIT_B, "flow": head.clone()},
        "pairs": common,
        "notes": [{"side": "after", "clusterKey": "route-command", "text": "Routes through the new check."}],
        "rows": [
            {"kind": "changed", "beforeStep": step_id(&head, 0), "afterStep": step_id(&head, 0),
                "baseSpan": {"path": "src/main.rs", "start": 10, "end": 11}, "headSpan": {"path": "src/main.rs", "start": 10, "end": 12},
                "added": 1, "removed": 0, "lines": [line("context", "fn main() {"), line("added", "    check();"), line("context", "}")]},
            {"kind": "new", "beforeStep": null, "afterStep": step_id(&head, 2), "baseSpan": null,
                "headSpan": {"path": "src/cli/flow.rs", "start": 20, "end": 21}, "added": 2, "removed": 0,
                "lines": [line("added", "fn run() {"), line("added", "}")]},
            {"kind": "removed", "beforeStep": GONE_STEP, "afterStep": null, "baseSpan": {"path": "src/old.rs", "start": 5, "end": 6},
                "headSpan": null, "added": 0, "removed": 2, "lines": [line("removed", "fn gone() {"), line("removed", "}")]}
        ],
        "digest": DIGEST, "provenance": head["provenance"].clone()
    })
}

fn graph_node(id: u32, key: &str, kind: &str, path: &str, hash: &str) -> Value {
    let name = key.rsplit([':', '/']).next().unwrap_or_default();
    json!({"id": id, "language": "rust", "key": key, "name": name, "kind": kind, "contentHash": hash,
        "path": path, "origin": "syntax", "declarations": [], "scope": {"start": 0, "end": 1}})
}

fn graph(nodes: &[Value], contains: &[(u32, u32)]) -> Value {
    let edges: Vec<Value> = contains
        .iter()
        .map(|(source, target)| json!({"source": source, "target": target, "kind": "contains", "weight": 1, "origin": "syntax"}))
        .collect();
    json!({"schemaVersion": 1, "graph": {"languages": ["rust"], "nodes": nodes, "edges": edges}})
}

fn put(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().expect("parent")).expect("folders");
    fs::write(path, value.to_string()).expect("write");
}

/// A checkout with a `.tekdek` store: the demo diff, the demo flow, a stale v3 flow, and a small index.
pub(super) fn worktree() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = fs::canonicalize(dir.path()).expect("real").join("app");
    let store = root.join(".tekdek");
    put(&store.join("diffs").join("demo-diff.json"), &demo_diff());
    let flows = store.join("flows");
    let pointer = read_value(&demo().join("flows").join(DEMO_FLOW).join("current.json"));
    put(&flows.join(DEMO_FLOW).join("current.json"), &pointer);
    put(
        &flows
            .join(DEMO_FLOW)
            .join("generations")
            .join(DEMO_GENERATION),
        &demo_flow(),
    );
    let mut old = demo_flow();
    old["schemaVersion"] = json!(3);
    put(&flows.join("old-flow").join("current.json"), &pointer);
    put(
        &flows
            .join("old-flow")
            .join("generations")
            .join(DEMO_GENERATION),
        &old,
    );
    let index = graph(
        &[
            graph_node(
                0,
                "src/main.rs",
                "module",
                "src/main.rs",
                "1111111111111111",
            ),
            graph_node(
                1,
                "src/main.rs::callable:main",
                "callable",
                "src/main.rs",
                "2222222222222222",
            ),
        ],
        &[(0, 1)],
    );
    put(&store.join("app.json"), &index);
    (dir, root)
}

/// One recorded edit of a session, and its payload.
struct Recorded {
    row: Value,
    payload: Value,
}

fn recorded(ordinal: i64, who: &str, minute: u32, status: &str, payload: &Value) -> Recorded {
    Recorded {
        row: json!({"thread": THREAD, "run": format!("run-{ordinal}"), "turn": 1, "ordinal": ordinal, "status": status,
            "at": format!("2026-12-11T10:{minute:02}:00Z"), "contributorId": who, "payloadLen": payload.to_string().len()}),
        payload: payload.clone(),
    }
}

/// A session in `root`: the lead and one agent edit three files; one edit failed, one still runs.
fn session_edits(root: &Path) -> Vec<Recorded> {
    let file = |rel: &str| root.join(rel).to_string_lossy().into_owned();
    let mut list = vec![
        recorded(
            1,
            "lead",
            1,
            "completed",
            &json!({"fileName": file("src/main.rs"), "diffStr": "@@ -10,2 +10,3 @@\n fn main() {\n+    check();\n }\n"}),
        ),
        recorded(
            2,
            "a1",
            2,
            "completed",
            &json!({"fileName": file("src/cli/flow.rs"), "diffStr": "@@ -20,0 +20,2 @@\n+fn run() {\n+}\n"}),
        ),
        recorded(
            3,
            "a1",
            3,
            "completed",
            &json!({"fileName": file("notes.md"), "newStr": "one\ntwo\n"}),
        ),
        recorded(
            4,
            "a1",
            4,
            "failed",
            &json!({"fileName": file("src/broken.rs"), "diffStr": "@@ -1 +1 @@\n-a\n+b\n"}),
        ),
        recorded(
            5,
            "lead",
            5,
            "inProgress",
            &json!({"fileName": file("src/main.rs"), "diffStr": "@@ -1 +1 @@\n-x\n+y\n"}),
        ),
    ];
    // A hot file: more edits than one page holds.
    for k in 0..MAX_EDITS_PER_PAGE {
        let ordinal = 10 + i64::try_from(k).expect("small");
        let minute = 10 + u32::try_from(k).expect("small");
        list.push(recorded(ordinal, "lead", minute, "completed", &json!({"fileName": file("src/main.rs"), "diffStr": format!("@@ -{ordinal} +{ordinal} @@\n-old\n+new\n")})));
    }
    list
}

fn session_value(root: &Path, edits: &[Recorded]) -> Value {
    json!({
        "key": SESSION_KEY, "threadId": THREAD,
        "roots": [{"path": root.to_string_lossy(), "source": "worktree", "branch": "feat/x"}],
        "contributors": [
            {"id": "lead", "name": "Coordinator", "role": "coordinator", "model": null, "hue": "lead", "threadId": null, "t3Url": "t3code://threads/env/thread-lead"},
            {"id": "a1", "name": "Builder", "role": "agent", "model": "opus", "hue": 0, "threadId": "thread-a1", "t3Url": null}
        ],
        "edits": edits.iter().map(|e| e.row.clone()).collect::<Vec<_>>()
    })
}

/// Relay's side in tests: payloads by (thread, ordinal), and every call it got.
#[derive(Default)]
struct FakeHost {
    payloads: HashMap<(String, i64), String>,
    calls: Vec<usize>,
}

impl FakeHost {
    fn of(edits: &[Recorded]) -> Self {
        let payloads = edits
            .iter()
            .map(|e| {
                let key = (
                    e.row["thread"].as_str().expect("thread").to_owned(),
                    e.row["ordinal"].as_i64().expect("ordinal"),
                );
                (key, e.payload.to_string())
            })
            .collect();
        Self {
            payloads,
            calls: Vec::new(),
        }
    }
}

impl Host for FakeHost {
    fn edit_payloads(&mut self, items: &[(String, i64)]) -> Result<Vec<Option<String>>, String> {
        self.calls.push(items.len());
        Ok(items
            .iter()
            .map(|key| self.payloads.get(key).cloned())
            .collect())
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    data: tempfile::TempDir,
    root: PathBuf,
    session: Value,
    host: FakeHost,
    reader: ChangeReader,
}

impl Fixture {
    fn new() -> Self {
        let (dir, root) = worktree();
        let edits = session_edits(&root);
        let data = tempfile::tempdir().expect("data dir");
        let reader = ChangeReader::new(data.path());
        Self {
            session: session_value(&root, &edits),
            host: FakeHost::of(&edits),
            _dir: dir,
            data,
            root,
            reader,
        }
    }

    fn session(&self) -> Session {
        serde_json::from_value(self.session.clone()).expect("session")
    }

    fn route(&mut self, route: &str, extra: &[(&str, &str)]) -> Result<Option<Value>, RouteError> {
        let mut query = vec![("session".to_owned(), SESSION_KEY.to_owned())];
        query.extend(
            extra
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
        );
        let session = Some(self.session());
        match route {
            "/changes" => self.reader.changes(&mut self.host, &query, session),
            "/change" => self.reader.change(&mut self.host, &query, session),
            _ => self.reader.system(&mut self.host, &query, session),
        }
    }

    fn ok(&mut self, route: &str, extra: &[(&str, &str)]) -> Value {
        self.route(route, extra).ok().flatten().expect("a body")
    }
}

fn file_row<'a>(body: &'a Value, display: &str) -> &'a Value {
    body["files"]
        .as_array()
        .expect("files")
        .iter()
        .find(|f| f["displayPath"] == display)
        .unwrap_or_else(|| panic!("no file row {display}"))
}

fn artifact<'a>(body: &'a Value, kind: &str, name: &str) -> &'a Value {
    body["artifacts"]
        .as_array()
        .expect("artifacts")
        .iter()
        .find(|a| a["kind"] == kind && a["name"] == name)
        .unwrap_or_else(|| panic!("no artifact {kind} {name}"))
}

// -----------------------------------------------------------------------------
// Schema and models
// -----------------------------------------------------------------------------

#[test]
fn the_demo_flow_graph_and_a_diff_on_them_pass_tekdeks_own_types() {
    assert_eq!(flow_status(&demo_flow()).schema_status, SchemaStatus::Valid);
    assert_eq!(diff_status(&demo_diff()).schema_status, SchemaStatus::Valid);
    let demo_graph = read_value(&demo().join("tekdek.json"));
    assert_eq!(index_status(&demo_graph).schema_status, SchemaStatus::Valid);
    let described = describe(Kind::Index, Payload::One(Arc::new(demo_graph)));
    assert_eq!(described.counts.nodes, 4768);
}

#[test]
fn old_foreign_and_broken_artifacts_say_what_is_wrong() {
    let mut old = demo_flow();
    old["schemaVersion"] = json!(3);
    let stale = flow_status(&old);
    assert_eq!(stale.schema_status, SchemaStatus::Stale);
    assert_eq!(
        (stale.expected_schema, stale.found_schema.clone()),
        (Some(4), json!(3))
    );
    assert!(
        stale
            .schema_note
            .as_deref()
            .unwrap_or_default()
            .contains("Flow schema 3")
    );
    let mut diff = demo_diff();
    diff["base"]["flow"] = old;
    let nested = diff_status(&diff);
    assert_eq!(nested.schema_status, SchemaStatus::Stale);
    assert!(
        nested
            .schema_note
            .as_deref()
            .unwrap_or_default()
            .starts_with("Diff base flow:")
    );
    let mut extra = demo_flow();
    extra["intent"]["surprise"] = json!(true);
    assert_eq!(flow_status(&extra).schema_status, SchemaStatus::Invalid);
    let mut bad_step = demo_diff();
    bad_step["rows"][0]["afterStep"] = json!("st-ffffffffffffffff");
    let refused = diff_status(&bad_step);
    assert_eq!(refused.schema_status, SchemaStatus::Invalid);
    assert!(
        refused
            .schema_note
            .as_deref()
            .unwrap_or_default()
            .contains("rows[0]")
    );
    let mut short_commit = demo_diff();
    short_commit["head"]["commit"] = json!("abc");
    assert_eq!(
        diff_status(&short_commit).schema_status,
        SchemaStatus::Invalid
    );
    assert_eq!(
        flow_status(&json!({"kind": "other"})).schema_status,
        SchemaStatus::Invalid
    );
    let dangling = graph(
        &[graph_node(0, "a", "module", "a.rs", "1111111111111111")],
        &[(0, 9)],
    );
    assert_eq!(index_status(&dangling).schema_status, SchemaStatus::Invalid);
}

#[test]
fn the_diff_model_aligns_before_and_after_clusters_and_counts_each_change_once() {
    let diff = demo_diff();
    let model = build_diff_model(&diff);
    assert_eq!((model.before.len(), model.after.len()), (21, 21));
    assert_eq!(model.totals, [1, 1, 1, 0], "new, removed, changed, moved");
    let first = &model.rows[0];
    assert_eq!(
        first.after.as_ref().map(|r| r.label.as_str()),
        first.before.as_ref().map(|r| r.label.as_str())
    );
    assert_eq!(first.counts, [1, 0, 1, 0]);
    assert_eq!((first.added, first.removed), (3, 0));
    assert_eq!(
        first.notes.1.as_deref(),
        Some("Routes through the new check.")
    );
    let removed = model
        .rows
        .iter()
        .find(|row| row.counts[1] == 1)
        .expect("a row with the removed step");
    assert_eq!(removed.removed, 2);
}

#[test]
fn a_structural_diff_compares_declared_symbols_only() {
    let base = graph(
        &[
            graph_node(0, "a.rs", "module", "a.rs", "1111111111111111"),
            graph_node(
                1,
                "a.rs::callable:keep",
                "callable",
                "a.rs",
                "2222222222222222",
            ),
            graph_node(
                2,
                "a.rs::callable:edit",
                "callable",
                "a.rs",
                "3333333333333333",
            ),
            graph_node(
                3,
                "a.rs::callable:shift",
                "callable",
                "a.rs",
                "4444444444444444",
            ),
            graph_node(
                4,
                "a.rs::callable:drop",
                "callable",
                "a.rs",
                "5555555555555555",
            ),
        ],
        &[(0, 1), (0, 2), (0, 3), (0, 4)],
    );
    let head = graph(
        &[
            graph_node(0, "a.rs", "module", "a.rs", "1111111111111111"),
            graph_node(
                1,
                "a.rs::callable:keep",
                "callable",
                "a.rs",
                "2222222222222222",
            ),
            graph_node(
                2,
                "a.rs::callable:edit",
                "callable",
                "a.rs",
                "9999999999999999",
            ),
            graph_node(
                3,
                "b.rs::callable:shift",
                "callable",
                "b.rs",
                "4444444444444444",
            ),
            graph_node(
                4,
                "a.rs::callable:fresh",
                "callable",
                "a.rs",
                "6666666666666666",
            ),
        ],
        &[(0, 1), (0, 2), (0, 4)],
    );
    let found = symbol_diff(&base, &head);
    let counts = (
        found.counts.new,
        found.counts.removed,
        found.counts.changed,
        found.counts.moved,
        found.counts.unchanged,
    );
    assert_eq!(counts, (1, 1, 1, 1, 2));
    let described = describe(
        Kind::StructDiff,
        Payload::Pair(Arc::new(base), Arc::new(head)),
    );
    assert_eq!(described.status.schema_status, SchemaStatus::Valid);
    assert_eq!((described.counts.changed, described.counts.moved), (1, 1));
}

// -----------------------------------------------------------------------------
// Routes
// -----------------------------------------------------------------------------

#[test]
fn changes_attribute_edits_to_their_contributors_and_fetch_payloads_once() {
    let mut fixture = Fixture::new();
    let body = fixture.ok("/changes", &[]);
    assert_eq!(
        fixture.host.calls,
        [5 + MAX_EDITS_PER_PAGE],
        "one host call for every new item"
    );
    assert_eq!(body["sessionKey"], SESSION_KEY);
    assert_eq!(body["evidenceTier"], 2);
    assert_eq!(body["evidenceLabel"], "Reference flow");
    let main = file_row(&body, "src/main.rs");
    assert_eq!(
        main["edits"],
        1 + MAX_EDITS_PER_PAGE,
        "the running edit has not landed"
    );
    assert_eq!(main["contributors"], json!(["lead"]));
    let flow = file_row(&body, "src/cli/flow.rs");
    assert_eq!(
        (flow["added"].clone(), flow["contributors"].clone()),
        (json!(2), json!(["a1"]))
    );
    assert_eq!(file_row(&body, "notes.md")["writeOnly"], true);
    assert_eq!(body["failedFiles"][0]["displayPath"], "src/broken.rs");
    assert_eq!(body["coverage"]["failedEdits"], 1);
    let builder = body["contributors"]
        .as_array()
        .expect("contributors")
        .iter()
        .find(|c| c["id"] == "a1")
        .expect("a1");
    assert_eq!(
        (builder["appliedEdits"].clone(), builder["files"].clone()),
        (json!(2), json!(2))
    );
    assert_eq!(body["worktrees"][0]["label"], "app");
    let again = fixture.ok("/changes", &[]);
    assert_eq!(
        fixture.host.calls.len(),
        1,
        "unchanged items come from the cache"
    );
    assert_eq!(again["revision"], body["revision"]);
}

#[test]
fn a_files_edits_come_a_page_at_a_time_and_bad_parameters_are_refused() {
    let mut fixture = Fixture::new();
    let body = fixture.ok("/changes", &[]);
    let revision = body["revision"].as_str().expect("revision").to_owned();
    let id = file_row(&body, "src/main.rs")["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let page = fixture.ok("/change", &[("revision", &revision), ("id", &id)]);
    assert_eq!(page["totalEdits"], 1 + MAX_EDITS_PER_PAGE);
    assert_eq!(
        page["edits"].as_array().map(Vec::len),
        Some(MAX_EDITS_PER_PAGE)
    );
    assert_eq!(page["nextCursor"], MAX_EDITS_PER_PAGE);
    assert_eq!(page["staleRevision"], false);
    assert_eq!(
        *fixture.host.calls.last().expect("a call"),
        MAX_EDITS_PER_PAGE,
        "only the page's payloads"
    );
    let first = &page["edits"][0];
    assert_eq!(
        (
            first["contributorName"].clone(),
            first["patchStatus"].clone()
        ),
        (json!("Coordinator"), json!("unified"))
    );
    let added: Vec<&Value> = first["lines"]
        .as_array()
        .expect("lines")
        .iter()
        .filter(|l| l["op"] == "added")
        .collect();
    assert_eq!(
        (added[0]["text"].clone(), added[0]["newNo"].clone()),
        (json!("    check();"), json!(11))
    );
    let cursor = MAX_EDITS_PER_PAGE.to_string();
    let rest = fixture.ok(
        "/change",
        &[
            ("revision", "0000000000000000"),
            ("id", &id),
            ("cursor", &cursor),
        ],
    );
    assert_eq!(
        (
            rest["edits"].as_array().map(Vec::len),
            rest["nextCursor"].clone()
        ),
        (Some(1), Value::Null)
    );
    assert_eq!(rest["staleRevision"], true);
    let bad = |fixture: &mut Fixture, extra: &[(&str, &str)]| {
        matches!(
            fixture.route("/change", extra),
            Err(RouteError::BadRequest(_))
        )
    };
    assert!(bad(&mut fixture, &[("revision", "xyz"), ("id", &id)]));
    assert!(bad(
        &mut fixture,
        &[("revision", &revision), ("id", "short")]
    ));
    assert!(bad(
        &mut fixture,
        &[("revision", &revision), ("id", &id), ("cursor", "-1")]
    ));
    assert!(bad(
        &mut fixture,
        &[("revision", &revision), ("id", &id), ("cursor", "999")]
    ));
    assert!(bad(
        &mut fixture,
        &[("revision", &revision), ("id", &id), ("bogus", "1")]
    ));
    assert!(bad(
        &mut fixture,
        &[("revision", &revision), ("id", &id), ("id", &id)]
    ));
    let unknown = fixture.route(
        "/change",
        &[("revision", &revision), ("id", "AAAAAAAAAAAA")],
    );
    assert!(matches!(unknown, Ok(None)));
}

#[test]
fn the_system_route_serves_before_after_clusters_flows_indexes_and_stale_notes() {
    let mut fixture = Fixture::new();
    let body = fixture.ok("/changes", &[]);
    let id = |kind: &str, name: &str| {
        artifact(&body, kind, name)["id"]
            .as_str()
            .expect("id")
            .to_owned()
    };
    assert_eq!(
        artifact(&body, "flow", "old-flow")["schemaStatus"],
        "stale_schema"
    );
    assert_eq!(
        artifact(&body, "diff", "demo-diff")["commitMatch"],
        "unmatched"
    );
    let system = fixture.ok("/system", &[("artifact", &id("diff", "demo-diff"))]);
    assert_eq!(system["kind"], "diff");
    assert_eq!(system["referenceLabel"], "Reference flow");
    assert_eq!(
        system["summary"]["counts"],
        json!({"new": 1, "removed": 1, "changed": 1, "moved": 0})
    );
    assert_eq!(system["beforeSteps"].as_array().map(Vec::len), Some(21));
    assert_eq!(system["removedSteps"][0]["id"], GONE_STEP);
    let first = &system["clusters"][0];
    assert_eq!(first["key"], "route-command");
    assert!(first["phase"].is_string());
    assert_eq!(first["contributors"], json!(["lead", "a1"]));
    let changed = system["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|s| s["kind"] == "changed")
        .expect("changed step");
    assert_eq!(
        (
            changed["fileRowId"].clone(),
            changed["contributors"].clone()
        ),
        (
            file_row(&body, "src/main.rs")["id"].clone(),
            json!(["lead"])
        )
    );
    let before = system["beforeSteps"]
        .as_array()
        .expect("before")
        .iter()
        .find(|s| s["id"] != GONE_STEP)
        .expect("a paired step");
    assert!(before["afterStepId"].is_string());
    let outside: Vec<&Value> = system["tree"]
        .as_array()
        .expect("tree")
        .iter()
        .filter(|f| f["inFlow"] == false)
        .collect();
    assert!(outside.iter().any(|f| f["path"] == "notes.md"));
    let flow = fixture.ok("/system", &[("artifact", &id("flow", DEMO_FLOW))]);
    assert_eq!(
        (
            flow["referenceLabel"].clone(),
            flow["steps"].as_array().map(Vec::len)
        ),
        (json!("Reference flow"), Some(21))
    );
    let index = fixture.ok("/system", &[("artifact", &id("index", "app"))]);
    let symbols = &index["modules"][0]["files"][0]["symbols"];
    assert_eq!(
        (
            symbols[0]["name"].clone(),
            symbols[0]["touchedBySession"].clone()
        ),
        (json!("main"), json!(true))
    );
    let stale = fixture.ok("/system", &[("artifact", &id("flow", "old-flow"))]);
    assert_eq!(
        (
            stale["expectedSchema"].clone(),
            stale["foundSchema"].clone()
        ),
        (json!(4), json!(3))
    );
    assert!(
        stale.get("steps").is_none(),
        "a stale artifact shows nothing of its contents"
    );
    assert!(matches!(
        fixture.route("/system", &[("artifact", "nope")]),
        Err(RouteError::BadRequest(_))
    ));
    assert!(matches!(
        fixture.route("/system", &[("artifact", "AAAAAAAAAAAA")]),
        Ok(None)
    ));
}

#[test]
fn attachments_are_private_set_the_evidence_tier_and_refuse_a_linked_store() {
    let mut fixture = Fixture::new();
    let attach = |dir: &Path, verified: bool, repo: Option<&Path>| {
        let attachment = Attachment {
            kind: Kind::Diff,
            name: "demo-diff",
            texts: vec![demo_diff().to_string()],
            repo: repo.map(|r| r.to_string_lossy().into_owned()),
            verified,
            via: if verified { Via::Freeze } else { Via::Attach },
            base_commit: None,
            head_commit: None,
        };
        write_attachment(dir, THREAD, attachment).expect("attach")
    };
    let data = fixture.data.path().to_path_buf();
    attach(&data, false, None);
    let mode = |path: &Path| fs::metadata(path).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode(&data.join(record_name(THREAD))), FILE_MODE_PRIVATE);
    assert_eq!(mode(&data.join("blobs")), DIR_MODE_PRIVATE);
    let body = fixture.ok("/changes", &[]);
    assert_eq!(
        (body["evidenceTier"].clone(), body["evidenceLabel"].clone()),
        (json!(2), json!("Attached system diff"))
    );
    let root = fixture.root.clone();
    attach(&data, true, Some(&root));
    let (record, _) = read_record(&data, THREAD).expect("read").expect("a record");
    assert_eq!(
        record.artifacts.len(),
        2,
        "one entry per kind, name, and repo"
    );
    let body = fixture.ok("/changes", &[]);
    assert_eq!(
        (body["evidenceTier"].clone(), body["evidenceLabel"].clone()),
        (json!(1), json!("Verified system diff"))
    );
    let verified = body["artifacts"]
        .as_array()
        .expect("artifacts")
        .iter()
        .find(|a| a["commitMatch"] == "verified")
        .expect("verified");
    assert_eq!(verified["source"], "attachment");
    let store = fixture.root.join(".tekdek");
    fs::rename(&store, fixture.root.join("real-store")).expect("move");
    std::os::unix::fs::symlink(fixture.root.join("real-store"), &store).expect("link");
    let body = fixture.ok("/changes", &[]);
    let refused = artifact(&body, "index", ".tekdek");
    assert_eq!(refused["schemaStatus"], "invalid");
}

#[test]
fn a_bad_attachment_is_refused_before_anything_is_written() {
    let data = tempfile::tempdir().expect("data");
    let mut old = demo_flow();
    old["schemaVersion"] = json!(3);
    let attachment = Attachment {
        kind: Kind::Flow,
        name: "old",
        texts: vec![old.to_string()],
        repo: None,
        verified: false,
        via: Via::Attach,
        base_commit: None,
        head_commit: None,
    };
    let error = write_attachment(data.path(), THREAD, attachment).expect_err("stale");
    assert!(error.message.contains("stale_schema"), "{}", error.message);
    assert_eq!(fs::read_dir(data.path()).expect("list").count(), 0);
}

// -----------------------------------------------------------------------------
// Protocol
// -----------------------------------------------------------------------------

#[test]
fn the_worker_answers_ndjson_requests_and_asks_the_host_for_payloads_in_band() {
    let (_dir, root) = worktree();
    let edits = session_edits(&root);
    let data = tempfile::tempdir().expect("data");
    let session = session_value(&root, &edits);
    let request = |id: u32, route: &str, query: Value, session: &Value| {
        json!({"id": id, "route": route, "query": query, "session": session}).to_string()
    };
    let payloads: Vec<Value> = edits.iter().map(|e| json!(e.payload.to_string())).collect();
    let lines = [
        request(1, "/changes", json!([["session", SESSION_KEY]]), &session),
        json!({"id": 1, "payloads": payloads}).to_string(),
        request(2, "/changes", json!([["session", SESSION_KEY]]), &session),
        request(
            3,
            "/changes",
            json!([["session", SESSION_KEY], ["bogus", "1"]]),
            &session,
        ),
        request(
            4,
            "/changes",
            json!([["session", SESSION_KEY]]),
            &Value::Null,
        ),
        request(5, "/elsewhere", json!([["session", SESSION_KEY]]), &session),
        "not json".to_owned(),
        String::new(),
    ];
    let mut input = Cursor::new(lines.join("\n") + "\n");
    let mut output = Vec::new();
    serve(data.path(), &mut input, &mut output).expect("serve");
    let answers: Vec<Value> = String::from_utf8(output)
        .expect("UTF-8")
        .lines()
        .map(|line| serde_json::from_str(line).expect("one JSON document a line"))
        .collect();
    assert_eq!(answers.len(), 7);
    let call = &answers[0];
    assert_eq!(
        (call["id"].clone(), call["host"].clone()),
        (json!(1), json!("edit_payloads"))
    );
    assert_eq!(call["items"][0], json!([THREAD, 1]));
    assert_eq!(call["items"].as_array().map(Vec::len), Some(edits.len()));
    assert_eq!(
        (answers[1]["id"].clone(), answers[1]["status"].clone()),
        (json!(1), json!(200))
    );
    assert_eq!(answers[1]["body"]["schemaVersion"], 1);
    assert_eq!(
        (answers[2]["id"].clone(), answers[2]["status"].clone()),
        (json!(2), json!(200)),
        "no second payload call"
    );
    assert_eq!(
        answers[2]["body"]["revision"],
        answers[1]["body"]["revision"]
    );
    let statuses: Vec<(Value, Value)> = answers[3..]
        .iter()
        .map(|a| (a["id"].clone(), a["status"].clone()))
        .collect();
    assert_eq!(
        statuses,
        [
            (json!(3), json!(400)),
            (json!(4), json!(404)),
            (json!(5), json!(404)),
            (Value::Null, json!(400))
        ]
    );
    assert!(
        answers[3]["body"]["error"]
            .as_str()
            .unwrap_or_default()
            .contains("bogus")
    );
}

#[test]
fn a_host_that_answers_another_request_fails_only_that_request() {
    let (_dir, root) = worktree();
    let edits = session_edits(&root);
    let data = tempfile::tempdir().expect("data");
    let session = session_value(&root, &edits);
    let lines = [
        json!({"id": 7, "route": "/changes", "query": [["session", SESSION_KEY]], "session": session}).to_string(),
        json!({"id": 8, "payloads": []}).to_string(),
    ];
    let mut input = Cursor::new(lines.join("\n") + "\n");
    let mut output = Vec::new();
    serve(data.path(), &mut input, &mut output).expect("serve");
    let text = String::from_utf8(output).expect("UTF-8");
    let answer: Value =
        serde_json::from_str(text.lines().nth(1).expect("an answer")).expect("JSON");
    assert_eq!(
        (answer["id"].clone(), answer["status"].clone()),
        (json!(7), json!(500))
    );
}
