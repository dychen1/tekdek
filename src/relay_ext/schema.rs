//! Artifact checks.
//!
//! This module checks a parsed artifact against tekdek's own wire types
//! (`FlowArtifact`, `DiffArtifact`, `GraphArtifact`), and counts what a listing
//! shows of it. The header `{kind, schemaVersion}` is read first, so an old
//! artifact is `stale_schema` with both versions. An artifact that fails a
//! check is never served: the page gets the reason and the versions instead.

use std::{collections::HashSet, sync::Arc};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::model::{SymbolDiff, build_diff_model, symbol_diff};
use crate::{
    diff::models::{DIFF_ARTIFACT_SCHEMA_VERSION, DiffArtifact},
    flow::models::{FLOW_ARTIFACT_SCHEMA_VERSION, FlowArtifact, StepId, is_flow_id},
    store::graph::{GraphArtifact, SCHEMA_VERSION as GRAPH_SCHEMA_VERSION},
};

// -----------------------------------------------------------------------------
// Value access
// -----------------------------------------------------------------------------

pub(super) fn obj(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

pub(super) fn text(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

/// A whole, non-negative number.
pub(super) fn nat(value: Option<&Value>) -> Option<u64> {
    value.and_then(Value::as_u64)
}

fn lower_hex(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `^[0-9a-f]{40,64}$`: a git commit, SHA-1 or SHA-256.
pub(super) fn is_commit(text: &str) -> bool {
    (40..=64).contains(&text.len()) && lower_hex(text)
}

/// A flow or diff name, as tekdek's `FlowId` allows it.
pub(super) fn is_tekdek_name(text: &str) -> bool {
    is_flow_id(text)
}

// -----------------------------------------------------------------------------
// Status
// -----------------------------------------------------------------------------

/// Whether an artifact can be served.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SchemaStatus {
    Valid,
    Stale,
    Invalid,
}

impl SchemaStatus {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Stale => "stale_schema",
            Self::Invalid => "invalid",
        }
    }
}

/// Whether an artifact can be served, and if not, why, with the schema read and the one found.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct SchemaCheck {
    pub schema_status: SchemaStatus,
    pub schema_note: Option<String>,
    pub expected_schema: Option<u32>,
    pub found_schema: Value,
}

impl SchemaCheck {
    pub(super) fn valid(&self) -> bool {
        self.schema_status == SchemaStatus::Valid
    }
}

fn status(
    schema_status: SchemaStatus,
    note: Option<String>,
    expected: u32,
    found: Value,
) -> SchemaCheck {
    SchemaCheck {
        schema_status,
        schema_note: note,
        expected_schema: Some(expected),
        found_schema: found,
    }
}

/// A value as a JavaScript template literal prints it, for the page's notes.
fn js_text(value: &Value) -> String {
    match value {
        Value::Null => "undefined".into(),
        Value::String(text) => text.clone(),
        Value::Number(number)
            if number.as_f64().is_some_and(|f| f.fract() == 0.0)
                && !number.is_i64()
                && !number.is_u64() =>
        {
            format!("{:.0}", number.as_f64().unwrap_or_default())
        }
        other => other.to_string(),
    }
}

/// The header check every artifact gets first: its kind, then its version.
///
/// `kind` None means an index graph, which has no kind field.
fn header(
    value: &Value,
    kind: Option<&str>,
    label: &str,
    expected: u32,
    rerun: &str,
) -> Result<Value, SchemaCheck> {
    let found = value.get("schemaVersion").cloned().unwrap_or(Value::Null);
    let kind_ok = match kind {
        Some(kind) => text(value.get("kind")) == Some(kind),
        None => obj(value.get("graph")).is_some(),
    };
    if !kind_ok {
        let note = kind.map_or_else(
            || "Not a tekdek index graph.".to_owned(),
            |kind| format!("Not a {kind} artifact."),
        );
        return Err(status(SchemaStatus::Invalid, Some(note), expected, found));
    }
    if found.as_f64() != Some(f64::from(expected)) {
        let note = format!(
            "{label} schema {}; this tekdek reads schema {expected}.{rerun}",
            js_text(&found)
        );
        return Err(status(SchemaStatus::Stale, Some(note), expected, found));
    }
    Ok(found)
}

/// Checks the header, then the whole shape against `T`; `extra` runs once the shape holds.
fn check<'v, T: Deserialize<'v>>(
    value: &'v Value,
    kind: Option<&str>,
    (label, expected, rerun): (&str, u32, &str),
    extra: impl FnOnce(T) -> Option<String>,
) -> SchemaCheck {
    let found = match header(value, kind, label, expected, rerun) {
        Ok(found) => found,
        Err(stale_or_foreign) => return stale_or_foreign,
    };
    let problem = match T::deserialize(value) {
        Ok(typed) => extra(typed),
        Err(error) => Some(error.to_string()),
    };
    match problem {
        Some(bad) => status(
            SchemaStatus::Invalid,
            Some(format!("{label} {bad}.")),
            expected,
            found,
        ),
        None => status(SchemaStatus::Valid, None, expected, found),
    }
}

pub(super) fn flow_status(flow: &Value) -> SchemaCheck {
    let rerun = " Freeze it again with the current tekdek.";
    check::<FlowArtifact>(
        flow,
        Some("tekdek.flow"),
        ("Flow", FLOW_ARTIFACT_SCHEMA_VERSION, rerun),
        |_| None,
    )
}

fn step_ids(flow: &FlowArtifact) -> HashSet<&str> {
    flow.intent
        .steps
        .iter()
        .map(|step| step.id.as_str())
        .collect()
}

/// Every pair and row names steps of its own side's flow, no row names none, and both commits are commits.
fn diff_references(diff: &DiffArtifact) -> Option<String> {
    for (side, commit) in [("base", &diff.base.commit), ("head", &diff.head.commit)] {
        if !is_commit(commit) {
            return Some(format!("{side}.commit is not a git commit"));
        }
    }
    let (base, head) = (step_ids(&diff.base.flow), step_ids(&diff.head.flow));
    if let Some(at) = diff.pairs.iter().position(|pair| {
        !base.contains(pair.before.as_str()) || !head.contains(pair.after.as_str())
    }) {
        return Some(format!(
            "pairs[{at}] needs before/after step ids of its flows"
        ));
    }
    let known = |id: Option<&str>, ids: &HashSet<&str>| id.is_none_or(|id| ids.contains(id));
    diff.rows
        .iter()
        .position(|row| {
            let (before, after) = (
                row.before_step.as_ref().map(StepId::as_str),
                row.after_step.as_ref().map(StepId::as_str),
            );
            !known(before, &base) || !known(after, &head) || (before.is_none() && after.is_none())
        })
        .map(|at| format!("rows[{at}] needs step ids of its flows, at least one"))
}

pub(super) fn diff_status(diff: &Value) -> SchemaCheck {
    if let Err(stale_or_foreign) = header(
        diff,
        Some("tekdek.diff"),
        "Diff",
        DIFF_ARTIFACT_SCHEMA_VERSION,
        "",
    ) {
        return stale_or_foreign;
    }
    // Each side's flow is checked on its own first, so a stale nested flow says so.
    for side in ["base", "head"] {
        let flow = flow_status(
            diff.pointer(&format!("/{side}/flow"))
                .unwrap_or(&Value::Null),
        );
        if !flow.valid() {
            let note = format!(
                "Diff {side} flow: {} Run tekdek diff import again.",
                flow.schema_note.clone().unwrap_or_default()
            );
            return SchemaCheck {
                schema_note: Some(note),
                ..flow
            };
        }
    }
    check::<DiffArtifact>(
        diff,
        Some("tekdek.diff"),
        ("Diff", DIFF_ARTIFACT_SCHEMA_VERSION, ""),
        |typed| diff_references(&typed),
    )
}

pub(super) fn index_status(graph: &Value) -> SchemaCheck {
    check::<GraphArtifact>(
        graph,
        None,
        ("Index", GRAPH_SCHEMA_VERSION, " Run tekdek index again."),
        |typed| typed.graph.validate().err().map(|error| error.to_string()),
    )
}

// -----------------------------------------------------------------------------
// Kinds and payloads
// -----------------------------------------------------------------------------

/// What an artifact is: a frozen system diff, one flow, an index graph, or two graphs compared offline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Diff,
    Flow,
    Index,
    StructDiff,
}

impl Kind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Diff => "diff",
            Self::Flow => "flow",
            Self::Index => "index",
            Self::StructDiff => "struct_diff",
        }
    }
}

/// The kind a parsed artifact claims, or None.
pub(super) fn kind_of(value: &Value) -> Option<Kind> {
    match text(value.get("kind")) {
        Some("tekdek.diff") => Some(Kind::Diff),
        Some("tekdek.flow") => Some(Kind::Flow),
        _ if obj(value.get("graph")).is_some() => Some(Kind::Index),
        _ => None,
    }
}

/// The parsed artifact: one document, or the base and head graphs of a structural diff.
#[derive(Debug, Clone)]
pub(super) enum Payload {
    One(Arc<Value>),
    Pair(Arc<Value>, Arc<Value>),
}

impl Payload {
    /// The document, or the head graph of a pair.
    pub(super) fn one(&self) -> &Value {
        match self {
            Self::One(value) | Self::Pair(_, value) => value,
        }
    }
}

/// The counts a listing shows of one artifact.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Counts {
    pub steps_before: usize,
    pub steps_after: usize,
    pub new: usize,
    pub removed: usize,
    pub changed: usize,
    pub moved: usize,
    pub unchanged: usize,
    pub added: u64,
    pub removed_lines: u64,
    pub nodes: usize,
    pub files: usize,
}

/// One artifact checked: its status, and, when valid, the parsed value and what a listing shows of it.
#[derive(Debug, Clone)]
pub(super) struct Described {
    pub status: SchemaCheck,
    pub payload: Option<Payload>,
    pub counts: Counts,
    pub behavior: Option<String>,
    pub base_commit: Option<String>,
    pub head_commit: Option<String>,
    /// A structural diff's symbols, computed once for its counts and reused by its view.
    pub symbols: Option<Arc<SymbolDiff>>,
}

impl Described {
    /// An artifact that could not be read at all.
    pub(super) fn failed(message: &str) -> Self {
        let status = SchemaCheck {
            schema_status: SchemaStatus::Invalid,
            schema_note: Some(format!("Cannot read: {message}")),
            expected_schema: None,
            found_schema: Value::Null,
        };
        Self {
            status,
            payload: None,
            counts: Counts::default(),
            behavior: None,
            base_commit: None,
            head_commit: None,
            symbols: None,
        }
    }
}

fn graph_nodes(graph: &Value) -> &[Value] {
    graph
        .pointer("/graph/nodes")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn distinct_paths(nodes: &[Value]) -> usize {
    nodes
        .iter()
        .filter_map(|node| text(node.get("path")))
        .collect::<HashSet<_>>()
        .len()
}

pub(super) fn line_total(diff: &Value, field: &str) -> u64 {
    diff["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| nat(row.get(field)))
        .sum()
}

fn counts_of(kind: Kind, value: &Value, symbols: Option<&SymbolDiff>) -> Counts {
    match (kind, symbols) {
        // Count steps and changes of a system diff.
        (Kind::Diff, _) => {
            let model = build_diff_model(value);
            Counts {
                steps_before: model.before.len(),
                steps_after: model.after.len(),
                new: model.totals[0],
                removed: model.totals[1],
                changed: model.totals[2],
                moved: model.totals[3],
                unchanged: model
                    .after
                    .iter()
                    .filter(|step| step.kind == "unchanged")
                    .count(),
                added: line_total(value, "added"),
                removed_lines: line_total(value, "removed"),
                ..Counts::default()
            }
        }
        // Count steps and nodes of one flow.
        (Kind::Flow, _) => {
            let steps = value
                .pointer("/intent/steps")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let nodes = value
                .pointer("/facts/nodes")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice);
            Counts {
                steps_after: steps,
                unchanged: steps,
                nodes: nodes.len(),
                files: distinct_paths(nodes),
                ..Counts::default()
            }
        }
        // Count declarations of one index.
        (Kind::Index, _) => {
            let nodes = graph_nodes(value);
            Counts {
                nodes: nodes.len(),
                files: distinct_paths(nodes),
                ..Counts::default()
            }
        }
        // Count symbol changes of a structural diff.
        (Kind::StructDiff, Some(found)) => Counts {
            new: found.counts.new,
            removed: found.counts.removed,
            changed: found.counts.changed,
            moved: found.counts.moved,
            unchanged: found.counts.unchanged,
            nodes: graph_nodes(value).len(),
            files: found.files.len(),
            ..Counts::default()
        },
        (Kind::StructDiff, None) => Counts::default(),
    }
}

fn pair_status(base: &Value, head: &Value) -> SchemaCheck {
    for (side, graph) in [("base", base), ("head", head)] {
        let checked = index_status(graph);
        if !checked.valid() {
            let note = format!(
                "Structural diff {side}: {}",
                checked.schema_note.clone().unwrap_or_default()
            );
            return SchemaCheck {
                schema_note: Some(note),
                ..checked
            };
        }
    }
    status(
        SchemaStatus::Valid,
        None,
        GRAPH_SCHEMA_VERSION,
        Value::from(GRAPH_SCHEMA_VERSION),
    )
}

/// Checks one parsed artifact and, when it is valid, counts what a listing shows of it.
pub(super) fn describe(kind: Kind, payload: Payload) -> Described {
    let checked = match (&payload, kind) {
        (Payload::Pair(base, head), Kind::StructDiff) => pair_status(base, head),
        (Payload::One(_), Kind::StructDiff) => status(
            SchemaStatus::Invalid,
            Some("A structural diff needs two graphs.".into()),
            GRAPH_SCHEMA_VERSION,
            Value::Null,
        ),
        (_, Kind::Diff) => diff_status(payload.one()),
        (_, Kind::Flow) => flow_status(payload.one()),
        (_, Kind::Index) => index_status(payload.one()),
    };
    if !checked.valid() {
        return Described {
            status: checked,
            ..Described::failed("")
        };
    }
    let value = payload.one();
    let symbols = match &payload {
        Payload::Pair(base, head) => Some(Arc::new(symbol_diff(base, head))),
        Payload::One(_) => None,
    };
    let behavior = match kind {
        Kind::Diff => value.pointer("/head/flow/intent/behavior"),
        Kind::Flow => value.pointer("/intent/behavior"),
        Kind::Index | Kind::StructDiff => None,
    };
    let commit = |side: &str| {
        (kind == Kind::Diff)
            .then(|| text(value.pointer(&format!("/{side}/commit"))).map(str::to_owned))
            .flatten()
    };
    Described {
        counts: counts_of(kind, value, symbols.as_deref()),
        behavior: text(behavior).map(str::to_owned),
        base_commit: commit("base"),
        head_commit: commit("head"),
        status: checked,
        payload: Some(payload),
        symbols,
    }
}
