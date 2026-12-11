//! Diff model.
//!
//! This module is the Rust form of the viewer's `viewer/src/diff/model.ts`:
//! Before and After steps, cluster runs aligned by the longest common
//! subsequence of their labels, each change counted once. It also numbers step
//! lines and compares the declared symbols of two index graphs (declarations
//! and containment only, never call edges). Inputs passed `schema` first.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::Value;

use super::schema::{nat, text};

/// The four kinds a change counts as, in this order: new, removed, changed, moved.
const KINDS: [&str; 4] = ["new", "removed", "changed", "moved"];

fn kind_slot(kind: &str) -> Option<usize> {
    KINDS.iter().position(|k| *k == kind)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    Before,
    After,
}

/// One step of one side, with the diff row that changed it.
#[derive(Debug, Clone)]
pub(super) struct Step<'a> {
    pub side: Side,
    pub id: &'a str,
    /// 1-based position on its side.
    pub index: usize,
    pub title: &'a str,
    pub ledger: &'a Value,
    pub cluster: Option<&'a str>,
    pub node_key: &'a str,
    pub kind: &'a str,
    pub row: Option<&'a Value>,
}

/// Consecutive steps of one cluster.
#[derive(Debug, Clone)]
pub(super) struct Run {
    pub cluster: Option<String>,
    pub label: String,
    /// Positions (0-based) in the side's steps.
    pub steps: Vec<usize>,
}

/// One aligned row of Before and After runs.
#[derive(Debug, Clone)]
pub(super) struct Row {
    pub before: Option<Run>,
    pub after: Option<Run>,
    pub continues: bool,
    pub counts: [usize; 4],
    pub added: u64,
    pub removed: u64,
    pub changed: bool,
    pub notes: (Option<String>, Option<String>),
    /// The After step (1-based) a page opens the row at.
    pub entry: usize,
}

pub(super) struct DiffModel<'a> {
    pub before: Vec<Step<'a>>,
    pub after: Vec<Step<'a>>,
    pub rows: Vec<Row>,
    pub totals: [usize; 4],
    /// Before step position -> the After step position it became.
    pair_of: Vec<Option<usize>>,
}

fn list(v: Option<&Value>) -> &[Value] {
    v.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

pub(super) fn side_steps<'a>(
    flow: &'a Value,
    side: Side,
    rows: &HashMap<&str, &'a Value>,
) -> Vec<Step<'a>> {
    list(flow.pointer("/intent/steps"))
        .iter()
        .enumerate()
        .map(|(i, step)| {
            let id = text(step.get("id")).unwrap_or_default();
            let row = rows.get(id).copied();
            Step {
                side,
                id,
                index: i + 1,
                title: text(step.get("title")).unwrap_or_default(),
                ledger: step.get("ledger").unwrap_or(&Value::Null),
                cluster: text(step.get("clusterKey")),
                node_key: text(step.get("nodeKey")).unwrap_or_default(),
                kind: row.and_then(|r| text(r.get("kind"))).unwrap_or("unchanged"),
                row,
            }
        })
        .collect()
}

pub(super) fn runs_of(steps: &[Step], flow: &Value) -> Vec<Run> {
    let labels: HashMap<&str, &str> = list(flow.pointer("/intent/clusters"))
        .iter()
        .filter_map(|c| {
            Some((
                text(c.get("key"))?,
                text(c.get("label")).unwrap_or_default(),
            ))
        })
        .collect();
    let mut runs: Vec<Run> = Vec::new();
    for (i, step) in steps.iter().enumerate() {
        match runs.last_mut() {
            Some(last) if last.cluster.as_deref() == step.cluster => last.steps.push(i),
            _ => runs.push(Run {
                cluster: step.cluster.map(str::to_string),
                label: step
                    .cluster
                    .and_then(|c| labels.get(c))
                    .filter(|l| !l.is_empty())
                    .map_or("No cluster", |l| l)
                    .to_string(),
                steps: vec![i],
            }),
        }
    }
    runs
}

/// Aligns two lists by the longest common subsequence of a match. Unmatched items get no partner, in list order.
pub(super) fn lcs(
    b: usize,
    a: usize,
    matches: impl Fn(usize, usize) -> bool,
) -> Vec<(Option<usize>, Option<usize>)> {
    let mut table = vec![vec![0usize; a + 1]; b + 1];
    for i in (0..b).rev() {
        for j in (0..a).rev() {
            table[i][j] = if matches(i, j) {
                table[i + 1][j + 1] + 1
            } else {
                table[i + 1][j].max(table[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, Vec::with_capacity(a + b));
    while i < b || j < a {
        if i < b && j < a && matches(i, j) {
            out.push((Some(i), Some(j)));
            i += 1;
            j += 1;
        } else if j >= a || (i < b && table[i + 1][j] >= table[i][j + 1]) {
            out.push((Some(i), None));
            i += 1;
        } else {
            out.push((None, Some(j)));
            j += 1;
        }
    }
    out
}

fn span_key(row: &Value) -> Option<String> {
    let at = [row.get("headSpan"), row.get("baseSpan")]
        .into_iter()
        .flatten()
        .find(|s| !s.is_null())?;
    Some(format!(
        "{}:{}",
        text(at.get("path")).unwrap_or_default(),
        nat(at.get("start")).unwrap_or(0)
    ))
}

impl DiffModel<'_> {
    /// The After step a step is or became, as a position in `after`.
    pub(super) fn after_of(&self, side: Side, position: usize) -> Option<usize> {
        match side {
            Side::After => Some(position),
            Side::Before => self.pair_of.get(position).copied().flatten(),
        }
    }

    /// The Before and After steps of a row, paired where the diff paired them.
    pub(super) fn slots_of(&self, row: &Row) -> Vec<(Option<usize>, Option<usize>)> {
        let before = row.before.as_ref().map_or(&[][..], |r| r.steps.as_slice());
        let after = row.after.as_ref().map_or(&[][..], |r| r.steps.as_slice());
        lcs(before.len(), after.len(), |i, j| {
            self.after_of(Side::Before, before[i]) == Some(after[j])
        })
        .into_iter()
        .map(|(i, j)| (i.map(|i| before[i]), j.map(|j| after[j])))
        .collect()
    }

    fn describe_row(
        &self,
        b: Option<Run>,
        a: Option<Run>,
        notes: &HashMap<(String, String), String>,
    ) -> Row {
        let mut counts = [0usize; 4];
        let mut seen = HashSet::new();
        let (mut added, mut removed) = (0, 0);
        let after_steps = a
            .iter()
            .flat_map(|r| r.steps.iter().map(|&i| &self.after[i]));
        let removed_steps = b
            .iter()
            .flat_map(|r| r.steps.iter().map(|&i| &self.before[i]))
            .filter(|s| s.kind == "removed");
        for step in after_steps.chain(removed_steps) {
            let (Some(slot), Some(row)) = (kind_slot(step.kind), step.row) else {
                continue;
            };
            counts[slot] += 1;
            let key = span_key(row).unwrap_or_else(|| format!("{:?}:{}", step.side, step.id));
            if seen.insert(key) {
                added += nat(row.get("added")).unwrap_or(0);
                removed += nat(row.get("removed")).unwrap_or(0);
            }
        }
        let note = |side: &str, run: &Option<Run>| {
            run.as_ref()
                .and_then(|r| r.cluster.clone())
                .and_then(|c| notes.get(&(side.to_string(), c)).cloned())
        };
        let first_after = |run: &Option<Run>, side: Side| -> usize {
            let Some(run) = run else { return 0 };
            let steps: Vec<&Step> = run
                .steps
                .iter()
                .filter_map(|&i| self.after_of(side, i))
                .map(|i| &self.after[i])
                .collect();
            steps
                .iter()
                .find(|s| s.kind != "unchanged")
                .or(steps.first())
                .map_or(0, |s| s.index)
        };
        let entry = match first_after(&a, Side::After) {
            0 => first_after(&b, Side::Before),
            found => found,
        };
        Row {
            notes: (note("before", &b), note("after", &a)),
            before: b,
            after: a,
            continues: false,
            changed: counts.iter().any(|&n| n > 0),
            counts,
            added,
            removed,
            entry,
        }
    }
}

pub(super) fn build_diff_model(diff: &Value) -> DiffModel<'_> {
    let (mut by_after, mut by_before) = (HashMap::new(), HashMap::new());
    for row in list(diff.get("rows")) {
        if let Some(id) = text(row.get("afterStep")) {
            by_after.insert(id, row);
        }
        if let Some(id) = text(row.get("beforeStep")) {
            by_before.insert(id, row);
        }
    }
    let base_flow = diff.pointer("/base/flow").unwrap_or(&Value::Null);
    let head_flow = diff.pointer("/head/flow").unwrap_or(&Value::Null);
    let before = side_steps(base_flow, Side::Before, &by_before);
    let after = side_steps(head_flow, Side::After, &by_after);
    let after_by_id: HashMap<&str, usize> =
        after.iter().enumerate().map(|(i, s)| (s.id, i)).collect();
    let pairs: HashMap<&str, &str> = list(diff.get("pairs"))
        .iter()
        .filter_map(|p| Some((text(p.get("before"))?, text(p.get("after"))?)))
        .collect();
    let pair_of = before
        .iter()
        .map(|s| pairs.get(s.id).and_then(|a| after_by_id.get(a)).copied())
        .collect();
    let notes: HashMap<(String, String), String> = list(diff.get("notes"))
        .iter()
        .filter_map(|n| {
            Some((
                (
                    text(n.get("side"))?.to_string(),
                    text(n.get("clusterKey"))?.to_string(),
                ),
                text(n.get("text"))?.to_string(),
            ))
        })
        .collect();
    let mut model = DiffModel {
        before,
        after,
        rows: Vec::new(),
        totals: [0; 4],
        pair_of,
    };
    let before_runs = runs_of(&model.before, base_flow);
    let after_runs = runs_of(&model.after, head_flow);
    let aligned = lcs(before_runs.len(), after_runs.len(), |i, j| {
        before_runs[i].label == after_runs[j].label
    });
    let mut rows: Vec<Row> = aligned
        .into_iter()
        .map(|(b, a)| {
            model.describe_row(
                b.map(|i| before_runs[i].clone()),
                a.map(|j| after_runs[j].clone()),
                &notes,
            )
        })
        .collect();
    let mut seen = HashSet::new();
    for row in &mut rows {
        if let Some(after) = &row.after {
            row.continues = !seen.insert(after.label.clone());
        }
    }
    for i in 0..rows.len() {
        if rows[i].entry == 0 {
            rows[i].entry = rows[i + 1..]
                .iter()
                .find_map(|next| next.after.as_ref().map(|a| model.after[a.steps[0]].index))
                .unwrap_or(model.after.len());
        }
    }
    for step in model
        .after
        .iter()
        .chain(model.before.iter().filter(|s| s.kind == "removed"))
    {
        if let Some(slot) = kind_slot(step.kind) {
            model.totals[slot] += 1;
        }
    }
    model.rows = rows;
    model
}

/// One numbered line of a step's diff.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NumberedLine {
    pub op: String,
    pub text: String,
    pub no: Option<u64>,
    pub old_no: Option<u64>,
    pub new_no: Option<u64>,
}

/// Numbers one step diff: context moves both counters, a removed line the old one, an added line the new one.
pub(super) fn number_lines(row: &Value) -> Vec<NumberedLine> {
    let start = |side: &str| nat(row.get(side).and_then(|s| s.get("start")));
    let (mut old, mut next) = (start("baseSpan"), start("headSpan"));
    list(row.get("lines"))
        .iter()
        .map(|line| {
            let op = text(line.get("op")).unwrap_or_default();
            let old_no = if op == "added" { None } else { old };
            let new_no = if op == "removed" { None } else { next };
            if op != "added" {
                old = old.map(|n| n + 1);
            }
            if op != "removed" {
                next = next.map(|n| n + 1);
            }
            NumberedLine {
                op: op.to_string(),
                text: text(line.get("text")).unwrap_or_default().to_string(),
                no: if op == "removed" {
                    old_no
                } else {
                    new_no.or(old_no)
                },
                old_no,
                new_no,
            }
        })
        .collect()
}

/// One declared symbol that changed between two index snapshots.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SymbolChange {
    pub key: String,
    pub name: String,
    pub kind: String,
    pub path: String,
    pub base_path: Option<String>,
    pub change: &'static str,
    pub change_kind: &'static str,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(super) struct SymbolCounts {
    pub new: usize,
    pub removed: usize,
    pub changed: usize,
    pub moved: usize,
    pub unchanged: usize,
}

#[derive(Debug)]
pub(super) struct SymbolDiff {
    pub diffs: Vec<SymbolChange>,
    pub counts: SymbolCounts,
    pub files: Vec<String>,
}

/// A graph's nodes by key, in first-seen order, the last node of a key winning (as a JavaScript Map keeps them).
fn by_key(graph: &Value) -> Vec<&Value> {
    let mut order: Vec<&Value> = Vec::new();
    let mut at: HashMap<&str, usize> = HashMap::new();
    for node in list(graph.pointer("/graph/nodes")) {
        let key = text(node.get("key")).unwrap_or_default();
        if let Some(&i) = at.get(key) {
            order[i] = node;
        } else {
            at.insert(key, order.len());
            order.push(node);
        }
    }
    order
}

/// Declared symbols of two index snapshots: the same key compares contentHash; a symbol whose key vanished and
/// reappears at another path with the same name, kind and contentHash moved.
pub(super) fn symbol_diff(base: &Value, head: &Value) -> SymbolDiff {
    let field = |n: &Value, k: &str| text(n.get(k)).unwrap_or_default().to_string();
    let change = |n: &Value, base_path: Option<String>, kind: &'static str| SymbolChange {
        key: field(n, "key"),
        name: field(n, "name"),
        kind: field(n, "kind"),
        path: field(n, "path"),
        base_path,
        change: kind,
        change_kind: kind,
    };
    let b = by_key(base);
    let h = by_key(head);
    let head_keys: HashSet<&str> = h
        .iter()
        .map(|n| text(n.get("key")).unwrap_or_default())
        .collect();
    let base_by: HashMap<&str, &Value> = b
        .iter()
        .map(|n| (text(n.get("key")).unwrap_or_default(), *n))
        .collect();
    let gone: Vec<&Value> = b
        .iter()
        .copied()
        .filter(|n| !head_keys.contains(text(n.get("key")).unwrap_or_default()))
        .collect();
    let mut diffs = Vec::new();
    let mut fresh = Vec::new();
    let mut counts = SymbolCounts::default();
    for n in &h {
        match base_by.get(text(n.get("key")).unwrap_or_default()) {
            None => fresh.push(*n),
            Some(was) if was.get("contentHash") == n.get("contentHash") => counts.unchanged += 1,
            Some(was) => diffs.push(change(n, Some(field(was, "path")), "changed")),
        }
    }
    // `[name, kind, contentHash].join("\n")`: null and absent hashes join as the same empty text.
    let sig = |n: &Value| {
        format!(
            "{}\n{}\n{}",
            field(n, "name"),
            field(n, "kind"),
            text(n.get("contentHash")).unwrap_or_default()
        )
    };
    let mut used = vec![false; gone.len()];
    for n in fresh {
        let path = field(n, "path");
        let was = (0..gone.len())
            .find(|&i| !used[i] && sig(gone[i]) == sig(n) && field(gone[i], "path") != path);
        match was {
            Some(i) => {
                used[i] = true;
                diffs.push(change(n, Some(field(gone[i], "path")), "moved"));
            }
            None => diffs.push(change(n, None, "new")),
        }
    }
    for (i, n) in gone.iter().enumerate() {
        if !used[i] {
            diffs.push(change(n, Some(field(n, "path")), "removed"));
        }
    }
    let mut files = Vec::new();
    for d in &diffs {
        match d.change {
            "new" => counts.new += 1,
            "removed" => counts.removed += 1,
            "changed" => counts.changed += 1,
            _ => counts.moved += 1,
        }
        if !files.contains(&d.path) {
            files.push(d.path.clone());
        }
    }
    SymbolDiff {
        diffs,
        counts,
        files,
    }
}
