//! System views.
//!
//! This module builds the `/system` body of one valid artifact, joined to the
//! session's recorded file edits: a system diff's Before | After clusters and
//! steps, a flow's steps, an index's modules, or a structural diff's symbols.
//! Each step and file names the contributors that edited it. Paths match only
//! inside the artifact's own worktree, never by a guess.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};

use serde_json::{Map, Value, json};

use super::MAX_CHANGE_LINES;
use super::changes::FileRow;
use super::model::{
    DiffModel, Row, Run, Side, Step, SymbolChange, SymbolDiff, build_diff_model, number_lines,
    runs_of, side_steps,
};
use super::schema::{Kind, Payload, line_total, nat, text};

/// A path's folder as `path.posix.dirname` gives it.
pub(super) fn posix_dirname(p: &str) -> String {
    let trimmed = p.trim_end_matches('/');
    match trimmed.rfind('/') {
        None if p.starts_with('/') => "/".into(),
        None => ".".into(),
        Some(0) => "/".into(),
        Some(at) => trimmed[..at].to_string(),
    }
}

/// A path's last part as `path.posix.basename` gives it.
pub(super) fn posix_basename(p: &str) -> String {
    let trimmed = p.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or_default().to_string()
}

/// An order close to `localeCompare`: letters by their lower case first, then by exact text.
pub(super) fn locale_cmp(a: &str, b: &str) -> Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

/// The session's file rows that are one repo-relative path. Inside the artifact's worktree the display path must match;
/// an unbound artifact matches only when the session has at most one worktree, and only one row.
struct Matcher<'f> {
    files: &'f [&'f FileRow],
    /// The rows in the artifact's worktree, by display path.
    in_worktree: Option<HashMap<&'f str, Vec<&'f FileRow>>>,
    worktrees: usize,
}

impl<'f> Matcher<'f> {
    fn new(files: &'f [&'f FileRow], worktree: Option<&str>, worktrees: usize) -> Self {
        let in_worktree = worktree.map(|id| {
            let mut by_path: HashMap<&str, Vec<&FileRow>> = HashMap::new();
            for f in files
                .iter()
                .filter(|f| f.worktree_id.as_deref() == Some(id))
            {
                by_path.entry(f.display_path.as_str()).or_default().push(f);
            }
            by_path
        });
        Matcher {
            files,
            in_worktree,
            worktrees,
        }
    }

    fn find(&self, p: &str) -> Vec<&'f FileRow> {
        if let Some(by_path) = &self.in_worktree {
            return by_path.get(p).cloned().unwrap_or_default();
        }
        if self.worktrees > 1 {
            return Vec::new();
        }
        let hits: Vec<&FileRow> = self
            .files
            .iter()
            .copied()
            .filter(|f| f.path == p || f.path.ends_with(&format!("/{p}")))
            .collect();
        if hits.len() == 1 { hits } else { Vec::new() }
    }
}

struct Facts {
    touched: bool,
    contributors: Vec<String>,
    added: u64,
    removed: u64,
    file_row_id: Option<String>,
}

fn facts_of(found: &[&FileRow]) -> Facts {
    let mut contributors: Vec<String> = Vec::new();
    for c in found.iter().flat_map(|f| f.contributors.iter()) {
        if !contributors.contains(c) {
            contributors.push(c.clone());
        }
    }
    Facts {
        touched: !found.is_empty(),
        contributors,
        added: found.iter().map(|f| f.added).sum(),
        removed: found.iter().map(|f| f.removed).sum(),
        file_row_id: found.first().map(|f| f.id.clone()),
    }
}

fn put_facts(entry: &mut Map<String, Value>, facts: &Facts) {
    entry.insert("touchedBySession".into(), json!(facts.touched));
    entry.insert("contributors".into(), json!(facts.contributors));
    entry.insert("added".into(), json!(facts.added));
    entry.insert("removed".into(), json!(facts.removed));
    entry.insert("fileRowId".into(), json!(facts.file_row_id));
}

/// What one flow file holds: the kinds of its steps' changes, and the After steps it holds.
#[derive(Default)]
struct FlowFile {
    kinds: Vec<String>,
    steps: Vec<usize>,
}

const STRENGTH: [&str; 5] = ["changed", "moved", "new", "removed", "unchanged"];

fn strongest(kinds: &[String]) -> Option<&'static str> {
    STRENGTH
        .into_iter()
        .find(|k| kinds.iter().any(|kind| kind == k))
}

/// The file tree: every flow file, then every session file outside the flow. `added`/`removed` are recorded edit lines.
fn tree_of(flow_files: Vec<(String, FlowFile)>, matcher: &Matcher) -> (Vec<Value>, Vec<String>) {
    let mut flow_files = flow_files;
    flow_files.sort_by(|a, b| locale_cmp(&a.0, &b.0));
    let mut used = BTreeSet::new();
    let mut tree = Vec::new();
    for (p, info) in &flow_files {
        let found = matcher.find(p);
        used.extend(found.iter().map(|f| f.id.clone()));
        let mut entry = Map::new();
        entry.insert("path".into(), json!(p));
        entry.insert("dir".into(), json!(posix_dirname(p)));
        entry.insert("name".into(), json!(posix_basename(p)));
        entry.insert("inFlow".into(), json!(true));
        put_facts(&mut entry, &facts_of(&found));
        entry.insert("changeKind".into(), json!(strongest(&info.kinds)));
        entry.insert("stepIndices".into(), json!(info.steps));
        tree.push(Value::Object(entry));
    }
    let outside: Vec<&FileRow> = matcher
        .files
        .iter()
        .copied()
        .filter(|f| !used.contains(&f.id))
        .collect();
    for f in &outside {
        let mut entry = Map::new();
        entry.insert("path".into(), json!(f.display_path));
        entry.insert("dir".into(), json!(posix_dirname(&f.display_path)));
        entry.insert("name".into(), json!(posix_basename(&f.display_path)));
        entry.insert("inFlow".into(), json!(false));
        put_facts(&mut entry, &facts_of(&[*f]));
        entry.insert("changeKind".into(), Value::Null);
        entry.insert("stepIndices".into(), json!([]));
        tree.push(Value::Object(entry));
    }
    (tree, outside.iter().map(|f| f.id.clone()).collect())
}

/// One step as the page draws it: its node, its numbered lines (capped) and who edited its file.
struct StepView {
    index: usize,
    side: Side,
    kind: String,
    path: Option<String>,
    contributors: Vec<String>,
    body: Map<String, Value>,
}

/// A flow's nodes, step views and clusters by key, first one winning, as the linear `find` it replaces did.
struct FlowIndex<'v> {
    nodes: HashMap<&'v str, &'v Value>,
    views: HashMap<&'v str, &'v Value>,
    clusters: HashMap<&'v str, &'v Value>,
}

impl<'v> FlowIndex<'v> {
    fn new(flow: &'v Value) -> Self {
        let by = |pointer: &str, key: &str| {
            let mut map = HashMap::new();
            for item in flow
                .pointer(pointer)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(k) = text(item.get(key)) {
                    map.entry(k).or_insert(item);
                }
            }
            map
        };
        FlowIndex {
            nodes: by("/facts/nodes", "key"),
            views: by("/view/steps", "stepId"),
            clusters: by("/intent/clusters", "key"),
        }
    }
}

fn step_view(step: &Step, flow: &FlowIndex, matcher: &Matcher, span_side: &str) -> StepView {
    let node = flow.nodes.get(step.node_key).copied();
    let view = flow.views.get(step.id).copied();
    let row = step.row;
    let span = |side: &str| row.and_then(|r| r.get(side)).filter(|s| !s.is_null());
    let at = span(span_side)
        .or_else(|| span("headSpan"))
        .or_else(|| span("baseSpan"));
    let path = text(at.and_then(|s| s.get("path")))
        .or_else(|| text(node.and_then(|n| n.get("path"))))
        .map(str::to_string);
    let found = path.as_deref().map(|p| matcher.find(p)).unwrap_or_default();
    let facts = facts_of(&found);
    let cluster_label = step
        .cluster
        .and_then(|c| flow.clusters.get(c))
        .and_then(|c| c.get("label"));
    let lines = row.map(number_lines).unwrap_or_default();
    let truncated = lines.len() > MAX_CHANGE_LINES;
    let mut body = Map::new();
    body.insert("index".into(), json!(step.index));
    body.insert("id".into(), json!(step.id));
    body.insert("title".into(), json!(step.title));
    body.insert("clusterKey".into(), json!(step.cluster));
    body.insert(
        "clusterLabel".into(),
        cluster_label.cloned().unwrap_or(Value::Null),
    );
    body.insert("nodeKey".into(), json!(step.node_key));
    body.insert("path".into(), json!(path));
    body.insert(
        "fnName".into(),
        node.and_then(|n| n.get("name"))
            .cloned()
            .unwrap_or(Value::Null),
    );
    body.insert("kind".into(), json!(step.kind));
    body.insert(
        "transition".into(),
        view.and_then(|v| v.get("transition"))
            .cloned()
            .unwrap_or(Value::Null),
    );
    body.insert(
        "signature".into(),
        node.and_then(|n| n.get("signature"))
            .cloned()
            .unwrap_or(Value::Null),
    );
    body.insert("ledger".into(), step.ledger.clone());
    body.insert(
        "baseSpan".into(),
        span("baseSpan").cloned().unwrap_or(Value::Null),
    );
    body.insert(
        "headSpan".into(),
        span("headSpan").cloned().unwrap_or(Value::Null),
    );
    body.insert(
        "added".into(),
        json!(row.and_then(|r| nat(r.get("added"))).unwrap_or(0)),
    );
    body.insert(
        "removed".into(),
        json!(row.and_then(|r| nat(r.get("removed"))).unwrap_or(0)),
    );
    body.insert(
        "lines".into(),
        json!(lines[..lines.len().min(MAX_CHANGE_LINES)]),
    );
    body.insert("truncated".into(), json!(truncated));
    body.insert("contributors".into(), json!(facts.contributors));
    body.insert("fileRowId".into(), json!(facts.file_row_id));
    StepView {
        index: step.index,
        side: step.side,
        kind: step.kind.to_string(),
        path,
        contributors: facts.contributors,
        body,
    }
}

/// A cluster row as the page draws it.
struct ClusterRow<'r> {
    before: Option<&'r Run>,
    after: Option<&'r Run>,
    continues: bool,
    counts: [usize; 4],
    added: u64,
    removed: u64,
    changed: bool,
    notes: (Option<String>, Option<String>),
    entry: usize,
}

impl<'r> From<&'r Row> for ClusterRow<'r> {
    fn from(row: &'r Row) -> Self {
        ClusterRow {
            before: row.before.as_ref(),
            after: row.after.as_ref(),
            continues: row.continues,
            counts: row.counts,
            added: row.added,
            removed: row.removed,
            changed: row.changed,
            notes: row.notes.clone(),
            entry: row.entry,
        }
    }
}

/// What a cluster row adds to its runs: its step slots, unchanged count, contributors, and authored cluster.
struct ClusterExtras<'m> {
    slots: Vec<(Option<usize>, Option<usize>)>,
    unchanged: usize,
    contributors: Vec<String>,
    meta: Option<&'m Value>,
}

fn cluster_view(
    row: &ClusterRow,
    i: usize,
    extras: ClusterExtras,
    before_index: impl Fn(usize) -> usize,
    after_index: impl Fn(usize) -> usize,
) -> Value {
    let ClusterExtras {
        slots,
        unchanged,
        contributors,
        meta,
    } = extras;
    let run = row.after.or(row.before);
    let field = |k: &str| meta.and_then(|m| m.get(k)).cloned();
    json!({
        "index": i,
        "key": run.and_then(|r| r.cluster.clone()),
        "label": run.map(|r| r.label.clone()),
        "beforeLabel": row.before.map(|r| r.label.clone()),
        "afterLabel": row.after.map(|r| r.label.clone()),
        "continues": row.continues,
        "phase": field("phase").unwrap_or(Value::Null),
        "input": field("input").unwrap_or_else(|| json!([])),
        "output": field("output").unwrap_or_else(|| json!([])),
        "rules": field("rules").unwrap_or_else(|| json!([])),
        "counts": {"new": row.counts[0], "removed": row.counts[1], "changed": row.counts[2], "moved": row.counts[3], "unchanged": unchanged},
        "added": row.added,
        "removed": row.removed,
        "changed": row.changed,
        "authoredNotes": {"before": row.notes.0, "after": row.notes.1},
        "contributors": contributors,
        "slots": slots.iter().map(|(b, a)| json!({"before": b.map(&before_index), "after": a.map(&after_index)})).collect::<Vec<_>>(),
        "entryStep": row.entry,
        "beforeSteps": row.before.map_or(vec![], |r| r.steps.iter().map(|&s| before_index(s)).collect()),
        "afterSteps": row.after.map_or(vec![], |r| r.steps.iter().map(|&s| after_index(s)).collect()),
    })
}

fn flow_files_of<'s>(steps: impl Iterator<Item = &'s StepView>) -> Vec<(String, FlowFile)> {
    let mut files: Vec<(String, FlowFile)> = Vec::new();
    let mut at_of: HashMap<&str, usize> = HashMap::new();
    for s in steps {
        let Some(p) = &s.path else { continue };
        let at = *at_of.entry(p).or_insert_with(|| {
            files.push((p.clone(), FlowFile::default()));
            files.len() - 1
        });
        files[at].1.kinds.push(s.kind.clone());
        if s.side != Side::Before {
            files[at].1.steps.push(s.index);
        }
    }
    files
}

fn union(lists: impl Iterator<Item = Vec<String>>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in lists.flatten() {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

fn cluster_meta(flow: &Value) -> HashMap<&str, &Value> {
    flow.pointer("/intent/clusters")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| Some((text(c.get("key"))?, c)))
        .collect()
}

/// The cluster rows of a system diff, each with its contributors and its authored cluster.
fn diff_clusters(
    model: &DiffModel,
    steps: &[StepView],
    before_steps: &[StepView],
    head_flow: &Value,
    base_flow: &Value,
) -> Vec<Value> {
    let head_meta = cluster_meta(head_flow);
    let base_meta = cluster_meta(base_flow);
    model
        .rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let who = union(
                row.after
                    .iter()
                    .flat_map(|r| r.steps.iter().map(|&s| steps[s].contributors.clone()))
                    .chain(row.before.iter().flat_map(|r| {
                        r.steps
                            .iter()
                            .map(|&s| before_steps[s].contributors.clone())
                    })),
            );
            let meta = row
                .after
                .as_ref()
                .and_then(|r| r.cluster.as_deref())
                .and_then(|c| head_meta.get(c))
                .or_else(|| {
                    row.before
                        .as_ref()
                        .and_then(|r| r.cluster.as_deref())
                        .and_then(|c| base_meta.get(c))
                })
                .copied();
            let unchanged = row.after.as_ref().map_or(0, |r| {
                r.steps
                    .iter()
                    .filter(|&&s| model.after[s].kind == "unchanged")
                    .count()
            });
            let extras = ClusterExtras {
                slots: model.slots_of(row),
                unchanged,
                contributors: who,
                meta,
            };
            cluster_view(
                &row.into(),
                i,
                extras,
                |s| model.before[s].index,
                |s| model.after[s].index,
            )
        })
        .collect()
}

fn diff_view(diff: &Value, matcher: &Matcher) -> Map<String, Value> {
    let model = build_diff_model(diff);
    let base_flow = diff.pointer("/base/flow").unwrap_or(&Value::Null);
    let head_flow = diff.pointer("/head/flow").unwrap_or(&Value::Null);
    let (head_index, base_index) = (FlowIndex::new(head_flow), FlowIndex::new(base_flow));
    let steps: Vec<StepView> = model
        .after
        .iter()
        .map(|s| step_view(s, &head_index, matcher, "headSpan"))
        .collect();
    let mut before_steps: Vec<StepView> = model
        .before
        .iter()
        .map(|s| step_view(s, &base_index, matcher, "baseSpan"))
        .collect();
    for (k, view) in before_steps.iter_mut().enumerate() {
        let after_id = model.after_of(Side::Before, k).map(|a| model.after[a].id);
        view.body.insert("side".into(), json!("before"));
        view.body.insert("afterStepId".into(), json!(after_id));
    }
    let clusters = diff_clusters(&model, &steps, &before_steps, head_flow, base_flow);
    let totals = json!({"new": model.totals[0], "removed": model.totals[1], "changed": model.totals[2], "moved": model.totals[3]});
    let removed: Vec<&StepView> = before_steps
        .iter()
        .filter(|s| s.kind == "removed")
        .collect();
    let flow_files = flow_files_of(steps.iter().chain(removed.iter().copied()));
    let (tree, outside) = tree_of(flow_files, matcher);
    let mut body = Map::new();
    body.insert("referenceLabel".into(), json!("Verified system diff"));
    body.insert(
        "name".into(),
        diff.get("name").cloned().unwrap_or(Value::Null),
    );
    body.insert(
        "baseCommit".into(),
        diff.pointer("/base/commit").cloned().unwrap_or(Value::Null),
    );
    body.insert(
        "headCommit".into(),
        diff.pointer("/head/commit").cloned().unwrap_or(Value::Null),
    );
    body.insert(
        "behavior".into(),
        head_flow
            .pointer("/intent/behavior")
            .cloned()
            .unwrap_or(Value::Null),
    );
    body.insert(
        "summary".into(),
        json!({"beforeSteps": model.before.len(), "afterSteps": model.after.len(), "counts": totals, "added": line_total(diff, "added"), "removed": line_total(diff, "removed")}),
    );
    body.insert("totals".into(), totals);
    body.insert("clusters".into(), Value::Array(clusters));
    body.insert(
        "removedSteps".into(),
        Value::Array(
            removed
                .iter()
                .map(|s| Value::Object(s.body.clone()))
                .collect(),
        ),
    );
    body.insert(
        "steps".into(),
        Value::Array(steps.into_iter().map(|s| Value::Object(s.body)).collect()),
    );
    body.insert(
        "beforeSteps".into(),
        Value::Array(
            before_steps
                .into_iter()
                .map(|s| Value::Object(s.body))
                .collect(),
        ),
    );
    body.insert("tree".into(), Value::Array(tree));
    body.insert("outsideFlowFiles".into(), json!(outside));
    body
}

fn flow_view(flow: &Value, matcher: &Matcher) -> Map<String, Value> {
    let meta = cluster_meta(flow);
    let sides = side_steps(flow, Side::After, &HashMap::new());
    let index = FlowIndex::new(flow);
    let steps: Vec<StepView> = sides
        .iter()
        .map(|s| step_view(s, &index, matcher, "headSpan"))
        .collect();
    let mut seen = BTreeSet::new();
    let clusters: Vec<Value> = runs_of(&sides, flow)
        .iter()
        .enumerate()
        .map(|(i, run)| {
            let row = ClusterRow {
                before: None,
                after: Some(run),
                continues: !seen.insert(run.label.clone()),
                counts: [0; 4],
                added: 0,
                removed: 0,
                changed: false,
                notes: (None, None),
                entry: sides[run.steps[0]].index,
            };
            let slots: Vec<(Option<usize>, Option<usize>)> =
                run.steps.iter().map(|&s| (None, Some(s))).collect();
            let who = union(run.steps.iter().map(|&s| steps[s].contributors.clone()));
            let unchanged = run.steps.len();
            let meta = run.cluster.as_deref().and_then(|c| meta.get(c)).copied();
            cluster_view(
                &row,
                i,
                ClusterExtras {
                    slots,
                    unchanged,
                    contributors: who,
                    meta,
                },
                |s| s + 1,
                |s| sides[s].index,
            )
        })
        .collect();
    let (tree, outside) = tree_of(flow_files_of(steps.iter()), matcher);
    let mut body = Map::new();
    body.insert("referenceLabel".into(), json!("Reference flow"));
    body.insert(
        "name".into(),
        flow.get("flowId").cloned().unwrap_or(Value::Null),
    );
    body.insert(
        "behavior".into(),
        flow.pointer("/intent/behavior")
            .cloned()
            .unwrap_or(Value::Null),
    );
    body.insert("clusters".into(), Value::Array(clusters));
    body.insert(
        "steps".into(),
        Value::Array(steps.into_iter().map(|s| Value::Object(s.body)).collect()),
    );
    body.insert("beforeSteps".into(), json!([]));
    body.insert("removedSteps".into(), json!([]));
    body.insert("tree".into(), Value::Array(tree));
    body.insert("outsideFlowFiles".into(), json!(outside));
    body
}

/// A graph node as the module tree needs it. Structural diffs add a module node for a file only the base declared.
struct GraphNode {
    id: i64,
    key: String,
    name: String,
    kind: String,
    path: String,
}

fn graph_nodes(graph: &Value) -> Vec<GraphNode> {
    graph
        .pointer("/graph/nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|n| GraphNode {
            id: n.get("id").and_then(Value::as_i64).unwrap_or(-1),
            key: text(n.get("key")).unwrap_or_default().into(),
            name: text(n.get("name")).unwrap_or_default().into(),
            kind: text(n.get("kind")).unwrap_or_default().into(),
            path: text(n.get("path")).unwrap_or_default().into(),
        })
        .collect()
}

/// `contains` edges, child id -> parent id. An index records declarations and containment; calls are never read.
fn containment(graph: &Value) -> HashMap<i64, i64> {
    let mut parent = HashMap::new();
    for e in graph
        .pointer("/graph/edges")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if text(e.get("kind")) == Some("contains")
            && let (Some(source), Some(target)) = (
                e.get("source").and_then(Value::as_i64),
                e.get("target").and_then(Value::as_i64),
            )
        {
            parent.insert(target, source);
        }
    }
    parent
}

/// Directory -> files -> declared symbols, with the session's edits on each file.
fn modules_of(
    nodes: &[GraphNode],
    parent: &HashMap<i64, i64>,
    matcher: &Matcher,
    symbols_by_path: Option<&[(String, Vec<&SymbolChange>)]>,
) -> Vec<Value> {
    let by_id: HashMap<i64, &GraphNode> = nodes.iter().map(|n| (n.id, n)).collect();
    let diffs_of: HashMap<&str, &[&SymbolChange]> = symbols_by_path
        .unwrap_or_default()
        .iter()
        .map(|(p, list)| (p.as_str(), list.as_slice()))
        .collect();
    let mut files: Vec<(&str, Vec<Value>)> = Vec::new();
    let mut at_of: HashMap<&str, usize> = HashMap::new();
    for n in nodes {
        let at = *at_of.entry(&n.path).or_insert_with(|| {
            files.push((&n.path, Vec::new()));
            files.len() - 1
        });
        if n.kind == "module" {
            continue;
        }
        let up = parent.get(&n.id).and_then(|p| by_id.get(p));
        let container = up.filter(|u| u.kind != "module").map(|u| u.key.clone());
        files[at]
            .1
            .push(json!({"key": n.key, "name": n.name, "kind": n.kind, "container": container}));
    }
    let mut by_dir: HashMap<String, Vec<Value>> = HashMap::new();
    for (p, symbols) in files {
        let facts = facts_of(&matcher.find(p));
        let symbols: Vec<Value> = symbols
            .into_iter()
            .map(|mut s| {
                if let Some(entry) = s.as_object_mut() {
                    put_facts(entry, &facts);
                    entry.insert("added".into(), Value::Null);
                    entry.insert("removed".into(), Value::Null);
                }
                s
            })
            .collect();
        let mut entry = Map::new();
        entry.insert("path".into(), json!(p));
        entry.insert("name".into(), json!(posix_basename(p)));
        put_facts(&mut entry, &facts);
        entry.insert("symbols".into(), Value::Array(symbols));
        if symbols_by_path.is_some() {
            entry.insert(
                "symbolDiffs".into(),
                json!(diffs_of.get(p).copied().unwrap_or_default()),
            );
        }
        by_dir
            .entry(posix_dirname(p))
            .or_default()
            .push(Value::Object(entry));
    }
    let mut by_dir: Vec<(String, Vec<Value>)> = by_dir.into_iter().collect();
    by_dir.sort_by(|a, b| locale_cmp(&a.0, &b.0));
    by_dir
        .into_iter()
        .map(|(dir, mut list)| {
            list.sort_by(|a, b| {
                locale_cmp(
                    text(a.get("path")).unwrap_or_default(),
                    text(b.get("path")).unwrap_or_default(),
                )
            });
            json!({"dir": dir, "files": list})
        })
        .collect()
}

fn index_view(index: &Value, matcher: &Matcher) -> Map<String, Value> {
    let nodes = graph_nodes(index);
    let mut seen = HashSet::new();
    let flow_files: Vec<(String, FlowFile)> = nodes
        .iter()
        .filter(|n| seen.insert(n.path.as_str()))
        .map(|n| (n.path.clone(), FlowFile::default()))
        .collect();
    let (tree, outside) = tree_of(flow_files, matcher);
    let mut body = Map::new();
    body.insert(
        "referenceLabel".into(),
        json!("Indexed structure (declarations & containment only)"),
    );
    body.insert("tree".into(), Value::Array(tree));
    body.insert(
        "modules".into(),
        Value::Array(modules_of(&nodes, &containment(index), matcher, None)),
    );
    body.insert("outsideFlowFiles".into(), json!(outside));
    body
}

fn struct_view(
    found: &SymbolDiff,
    head: &Value,
    matcher: &Matcher,
    base_commit: Option<&str>,
    head_commit: Option<&str>,
) -> Map<String, Value> {
    let mut by_path: Vec<(String, Vec<&SymbolChange>)> = Vec::new();
    let mut at_of: HashMap<&str, usize> = HashMap::new();
    for d in &found.diffs {
        let at = *at_of.entry(&d.path).or_insert_with(|| {
            by_path.push((d.path.clone(), Vec::new()));
            by_path.len() - 1
        });
        by_path[at].1.push(d);
    }
    let flow_files = by_path
        .iter()
        .map(|(p, list)| {
            (
                p.clone(),
                FlowFile {
                    kinds: list.iter().map(|d| d.change.to_string()).collect(),
                    steps: Vec::new(),
                },
            )
        })
        .collect();
    let (tree, outside) = tree_of(flow_files, matcher);
    let mut nodes: Vec<GraphNode> = graph_nodes(head)
        .into_iter()
        .filter(|n| at_of.contains_key(n.path.as_str()))
        .collect();
    let declared: HashSet<&str> = nodes.iter().map(|n| n.path.as_str()).collect();
    let removed_only: Vec<String> = by_path
        .iter()
        .map(|(p, _)| p.clone())
        .filter(|p| !declared.contains(p.as_str()))
        .collect();
    // A file only the base declared gets a module node with an id no graph node has.
    for (id, p) in (i64::MIN..).zip(removed_only) {
        nodes.push(GraphNode {
            id,
            key: p.clone(),
            name: p.clone(),
            kind: "module".into(),
            path: p,
        });
    }
    let mut body = Map::new();
    body.insert(
        "referenceLabel".into(),
        json!("Offline structural diff (declarations & containment)"),
    );
    body.insert("baseCommit".into(), json!(base_commit));
    body.insert("headCommit".into(), json!(head_commit));
    body.insert("counts".into(), json!(found.counts));
    body.insert("tree".into(), Value::Array(tree));
    body.insert(
        "modules".into(),
        Value::Array(modules_of(
            &nodes,
            &containment(head),
            matcher,
            Some(&by_path),
        )),
    );
    body.insert("outsideFlowFiles".into(), json!(outside));
    body
}

/// What `system_view` needs of an artifact.
pub(super) struct ViewInput<'a> {
    pub kind: Kind,
    pub payload: &'a Payload,
    /// A structural diff's symbols, as its check computed them.
    pub symbols: Option<&'a SymbolDiff>,
    pub worktree_id: Option<&'a str>,
    pub base_commit: Option<&'a str>,
    pub head_commit: Option<&'a str>,
}

/// The `/api/system` body of one valid artifact.
pub(super) fn system_view(
    artifact: &ViewInput,
    files: &[&FileRow],
    worktrees: usize,
) -> Map<String, Value> {
    let matcher = Matcher::new(files, artifact.worktree_id, worktrees);
    match (artifact.kind, artifact.payload, artifact.symbols) {
        (Kind::Diff, payload, _) => diff_view(payload.one(), &matcher),
        (Kind::Flow, payload, _) => flow_view(payload.one(), &matcher),
        (Kind::Index, payload, _) => index_view(payload.one(), &matcher),
        (Kind::StructDiff, Payload::Pair(_, head), Some(found)) => struct_view(
            found,
            head,
            &matcher,
            artifact.base_commit,
            artifact.head_commit,
        ),
        (Kind::StructDiff, _, _) => Map::new(),
    }
}
