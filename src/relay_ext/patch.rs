//! Recorded edit patches.
//!
//! This module turns one T3 `file_change` payload into numbered edit lines:
//! unified hunks, raw text, whole-file writes, and missing patches. A hunk ends
//! when its header's line counts are used up, so a removed line that starts with
//! "--" is never a file header. A patch that T3 stored cut short says so.

use serde::Serialize;
use serde_json::{Map, Value};

/// One line of a recorded edit.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PatchLine {
    /// "hunk", "meta", "context", "added" or "removed".
    pub op: &'static str,
    pub text: String,
    pub old_no: Option<i64>,
    pub new_no: Option<i64>,
}

impl PatchLine {
    fn meta(text: impl Into<String>) -> Self {
        PatchLine {
            op: "meta",
            text: text.into(),
            old_no: None,
            new_no: None,
        }
    }
}

/// One file's part of a unified diff. With `keep` off it counts its lines without storing them.
#[derive(Debug, Clone, Default)]
pub(super) struct Section {
    pub file: Option<String>,
    pub lines: Vec<PatchLine>,
    /// Lines seen, kept or not.
    pub seen: usize,
    pub added: u64,
    pub removed: u64,
    /// The text of the last line when it reads as an old-file header ("--- "), for the "+++ " line that may follow.
    header: Option<String>,
    keep: bool,
}

impl Section {
    fn new(keep: bool) -> Self {
        Section {
            keep,
            ..Section::default()
        }
    }

    fn push(&mut self, op: &'static str, text: &str, old_no: Option<i64>, new_no: Option<i64>) {
        self.header = text.starts_with("--- ").then(|| text.to_string());
        self.seen += 1;
        if self.keep {
            self.lines.push(PatchLine {
                op,
                text: text.into(),
                old_no,
                new_no,
            });
        }
    }

    /// Takes back the last line when it is an old-file header.
    fn take_header(&mut self) -> Option<String> {
        let header = self.header.take()?;
        self.seen -= 1;
        if self.keep {
            self.lines.pop();
        }
        Some(header)
    }
}

/// `@@ -a[,b] +c[,d] @@`: the old start and count, and the new start and count.
fn hunk(line: &str) -> Option<(i64, i64, i64, i64)> {
    fn number(rest: &str) -> Option<(i64, &str)> {
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        Some((rest[..end].parse().ok()?, &rest[end..]))
    }
    fn range(rest: &str) -> Option<(i64, i64, &str)> {
        let (start, rest) = number(rest)?;
        match rest.strip_prefix(',') {
            Some(more) => {
                let (count, rest) = number(more)?;
                Some((start, count, rest))
            }
            None => Some((start, 1, rest)),
        }
    }
    let (old, old_count, rest) = range(line.strip_prefix("@@ -")?)?;
    let (new, new_count, rest) = range(rest.strip_prefix(" +")?)?;
    rest.starts_with(" @@")
        .then_some((old, old_count, new, new_count))
}

fn lines_of(text: &str) -> Vec<&str> {
    let mut rows: Vec<&str> = text.split('\n').collect();
    if rows.last() == Some(&"") {
        rows.pop();
    }
    rows
}

fn header_path(line: &str) -> String {
    line[4..]
        .split('\t')
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Splits a unified diff into file sections, numbering each line. A diff with no "+++" header is one section. With
/// `keep` off only the counts are made.
pub(super) fn parse_unified(text: &str, keep: bool) -> Vec<Section> {
    let mut sections = vec![Section::new(keep)];
    let (mut old, mut next, mut old_left, mut new_left) = (0i64, 0i64, 0i64, 0i64);
    for raw in lines_of(text) {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some((o, oc, n, nc)) = hunk(line) {
            (old, old_left, next, new_left) = (o, oc, n, nc);
            if let Some(cur) = sections.last_mut() {
                cur.push("hunk", line, None, None);
            }
            continue;
        }
        let Some(cur) = sections.last_mut() else {
            break;
        };
        if old_left <= 0 && new_left <= 0 {
            if line.starts_with("+++ ") {
                let raw_new = header_path(line);
                let prev = cur.take_header();
                let raw_old = prev.as_deref().map(header_path).unwrap_or_default();
                let file =
                    if raw_new == "/dev/null" && !raw_old.is_empty() && raw_old != "/dev/null" {
                        raw_old.strip_prefix("a/").unwrap_or(&raw_old).to_string()
                    } else {
                        raw_new.strip_prefix("b/").unwrap_or(&raw_new).to_string()
                    };
                if cur.file.is_some() || cur.seen > 0 {
                    sections.push(Section {
                        file: Some(file),
                        ..Section::new(keep)
                    });
                } else {
                    cur.file = Some(file);
                }
                if let Some(last) = sections.last_mut() {
                    if let Some(prev) = &prev {
                        last.push("meta", prev, None, None);
                    }
                    last.push("meta", line, None, None);
                }
            } else {
                cur.push("meta", line, None, None);
            }
        } else if line.starts_with('\\') {
            cur.push("meta", line, None, None);
        } else if let Some(body) = line.strip_prefix('+') {
            cur.push("added", body, None, Some(next));
            next += 1;
            cur.added += 1;
            new_left -= 1;
        } else if let Some(body) = line.strip_prefix('-') {
            cur.push("removed", body, Some(old), None);
            old += 1;
            cur.removed += 1;
            old_left -= 1;
        } else {
            // "" is a context line whose leading space was trimmed.
            let body = line.char_indices().nth(1).map_or("", |(at, _)| &line[at..]);
            cur.push("context", body, Some(old), Some(next));
            old += 1;
            next += 1;
            old_left -= 1;
            new_left -= 1;
        }
    }
    if (old_left > 0 || new_left > 0)
        && let Some(last) = sections.last_mut()
    {
        last.push(
            "meta",
            "recorded patch ends early: the rest of this hunk was not recorded",
            None,
            None,
        );
    }
    sections.retain(|s| s.file.is_some() || s.seen > 0);
    sections
}

/// One path's part of one recorded item.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Edit {
    pub path: String,
    /// `edit`, or `write` for a whole file written with no patch.
    pub kind: &'static str,
    /// `unified`, `raw`, `new_only`, or `patch_unavailable`.
    pub patch_status: &'static str,
    pub write_only: bool,
    pub added: u64,
    pub removed: u64,
    /// None when only the counts were asked for.
    pub lines: Option<Vec<PatchLine>>,
}

/// The paths one item touched: `fileName`, then `changes[].path` and `files[]` when a provider records several.
fn paths_of(payload: &Map<String, Value>) -> Vec<String> {
    let mut all: Vec<Option<&str>> = vec![payload.get("fileName").and_then(Value::as_str)];
    if let Some(changes) = payload.get("changes").and_then(Value::as_array) {
        all.extend(
            changes
                .iter()
                .map(|c| c.get("path").and_then(Value::as_str)),
        );
    }
    if let Some(files) = payload.get("files").and_then(Value::as_array) {
        all.extend(
            files
                .iter()
                .map(|f| f.as_str().or_else(|| f.get("path").and_then(Value::as_str))),
        );
    }
    let mut paths: Vec<String> = Vec::new();
    for p in all.into_iter().flatten().filter(|p| !p.is_empty()) {
        if !paths.iter().any(|known| known == p) {
            paths.push(p.to_string());
        }
    }
    paths
}

/// True when some line of the text starts a unified hunk (`^@@ -\d` in multiline mode).
fn has_hunk(text: &str) -> bool {
    text.split(['\n', '\r']).any(|line| {
        line.strip_prefix("@@ -")
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    })
}

/// The lines, lines seen, added, and removed counts of some sections together.
fn merged(list: &[&Section]) -> (Vec<PatchLine>, usize, u64, u64) {
    let lines: Vec<PatchLine> = list.iter().flat_map(|s| s.lines.iter().cloned()).collect();
    let seen: usize = list.iter().map(|s| s.seen).sum();
    (
        lines,
        seen,
        list.iter().map(|s| s.added).sum::<u64>(),
        list.iter().map(|s| s.removed).sum::<u64>(),
    )
}

/// The named sections of each path: an exact header match first, else a suffix match that names a single path.
fn split_by_path<'s>(paths: &[String], named: Vec<&'s Section>) -> Vec<Vec<&'s Section>> {
    let mut by_path: Vec<Vec<&Section>> = vec![Vec::new(); paths.len()];
    for section in named {
        let file = section.file.as_deref().unwrap_or_default();
        if let Some(exact) = paths.iter().position(|p| p == file) {
            by_path[exact].push(section);
            continue;
        }
        let candidates: Vec<usize> = (0..paths.len())
            .filter(|&k| {
                paths[k].ends_with(&format!("/{file}")) || file.ends_with(&format!("/{}", paths[k]))
            })
            .collect();
        if let [only] = candidates[..] {
            by_path[only].push(section);
        }
    }
    by_path
}

/// One item as one edit per path, each with its patch. `with_lines` false keeps counts only, for the list.
pub(super) fn edits_of(payload: &Map<String, Value>, with_lines: bool) -> Vec<Edit> {
    let mut paths = paths_of(payload);
    if paths.is_empty() {
        paths.push("(unrecorded file)".into());
    }
    let one = |path: &str,
               patch_status: &'static str,
               lines: Vec<PatchLine>,
               added: u64,
               removed: u64,
               write_only: bool| Edit {
        path: path.to_string(),
        kind: if write_only { "write" } else { "edit" },
        patch_status,
        write_only,
        added,
        removed,
        lines: with_lines.then_some(lines),
    };
    let none = |path: &str| one(path, "patch_unavailable", Vec::new(), 0, 0, false);
    // JavaScript's `!diff`: an empty patch counts as none.
    let diff = payload
        .get("diffStr")
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty());
    let full = payload.get("newStr").and_then(Value::as_str);
    let rest = |first: Edit| {
        std::iter::once(first)
            .chain(paths[1..].iter().map(|p| none(p)))
            .collect()
    };
    match (diff, full) {
        (None, Some(full)) => {
            let rows = lines_of(full);
            let lines = rows
                .iter()
                .enumerate()
                .filter(|_| with_lines)
                .map(|(i, text)| PatchLine {
                    op: "added",
                    text: (*text).into(),
                    old_no: None,
                    new_no: Some(i64::try_from(i + 1).unwrap_or(i64::MAX)),
                })
                .collect();
            rest(one(
                &paths[0],
                "new_only",
                lines,
                u64::try_from(rows.len()).unwrap_or(u64::MAX),
                0,
                true,
            ))
        }
        (None, None) => paths.iter().map(|p| none(p)).collect(),
        (Some(diff), _) if !has_hunk(diff) => {
            let lines = lines_of(diff)
                .into_iter()
                .filter(|_| with_lines)
                .map(PatchLine::meta)
                .collect();
            rest(one(&paths[0], "raw", lines, 0, 0, false))
        }
        (Some(diff), _) => {
            let sections = parse_unified(diff, with_lines);
            let named: Vec<&Section> = sections.iter().filter(|s| s.file.is_some()).collect();
            if paths.len() == 1 || named.is_empty() {
                // One path, or several with no per-file headers: the whole patch is the first path's, said so.
                let (mut lines, _, added, removed) = merged(&sections.iter().collect::<Vec<_>>());
                if paths.len() > 1 && with_lines {
                    let combined = format!(
                        "combined patch for {} files; the per-file split was not recorded",
                        paths.len()
                    );
                    lines.insert(0, PatchLine::meta(combined));
                }
                return rest(one(&paths[0], "unified", lines, added, removed, false));
            }
            paths
                .iter()
                .zip(split_by_path(&paths, named))
                .map(|(p, mine)| {
                    let (lines, seen, added, removed) = merged(&mine);
                    if seen == 0 {
                        none(p)
                    } else {
                        one(p, "unified", lines, added, removed, false)
                    }
                })
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn edits(payload: &Value) -> Vec<Edit> {
        edits_of(payload.as_object().expect("test value"), true)
    }

    fn numbers(e: &Edit) -> Vec<(&str, Option<i64>, Option<i64>)> {
        e.lines
            .as_ref()
            .expect("test value")
            .iter()
            .map(|l| (l.op, l.old_no, l.new_no))
            .collect()
    }

    #[test]
    fn unified_hunks_number_their_lines_and_dashes_stay_removed_lines() {
        let unified = edits(
            &json!({"fileName": "/w/src/a.rs", "diffStr": "--- /w/src/a.rs\n+++ /w/src/a.rs\n@@ -3,3 +3,4 @@ fn x()\n keep\n--- dashes are a removed line\n+one\n+two\n tail\n"}),
        );
        assert_eq!(unified.len(), 1);
        assert_eq!(
            (
                unified[0].patch_status,
                unified[0].added,
                unified[0].removed
            ),
            ("unified", 2, 1)
        );
        assert_eq!(
            numbers(&unified[0]),
            [
                ("meta", None, None),
                ("meta", None, None),
                ("hunk", None, None),
                ("context", Some(3), Some(3)),
                ("removed", Some(4), None),
                ("added", None, Some(4)),
                ("added", None, Some(5)),
                ("context", Some(5), Some(6))
            ]
        );
        assert_eq!(
            unified[0].lines.as_ref().expect("test value")[4].text,
            "-- dashes are a removed line"
        );
        assert_eq!(
            parse_unified("--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n", true).len(),
            1
        );
    }

    #[test]
    fn short_raw_whole_and_missing_patches_say_what_they_are() {
        let cut = &edits(&json!({"fileName": "/w/a", "diffStr": "@@ -0,0 +1,5 @@\n+a\n+b\n"}))[0];
        let last = cut
            .lines
            .as_ref()
            .expect("test value")
            .last()
            .expect("test value");
        assert_eq!((cut.added, last.op), (2, "meta"));
        assert!(last.text.contains("ends early"));
        let raw = &edits(
            &json!({"fileName": "/w/r.md", "diffStr": "File created successfully at: /w/r.md"}),
        )[0];
        assert_eq!(
            (
                raw.patch_status,
                raw.added,
                raw.lines.as_ref().expect("test value")[0].op
            ),
            ("raw", 0, "meta")
        );
        let write = &edits(&json!({"fileName": "/w/n.txt", "newStr": "one\ntwo\n"}))[0];
        assert_eq!(
            (
                write.patch_status,
                write.kind,
                write.write_only,
                write.added
            ),
            ("new_only", "write", true, 2)
        );
        assert_eq!(
            write
                .lines
                .as_ref()
                .expect("test value")
                .iter()
                .map(|l| l.new_no)
                .collect::<Vec<_>>(),
            [Some(1), Some(2)]
        );
        assert_eq!(
            edits(&json!({"fileName": "/w/q"}))[0].patch_status,
            "patch_unavailable"
        );
        assert_eq!(
            edits(&json!({"fileName": "/w/q", "diffStr": ""}))[0].patch_status,
            "patch_unavailable"
        );
        assert_eq!(edits(&json!({}))[0].path, "(unrecorded file)");
        assert!(
            edits_of(
                json!({"fileName": "/w/a"}).as_object().expect("test value"),
                false
            )[0]
            .lines
            .is_none()
        );
    }

    #[test]
    fn counts_only_match_the_full_parse_without_keeping_lines() {
        let split = json!({"fileName": "/w/x.py", "changes": [{"path": "/w/x.py"}, {"path": "/w/sub/y.py"}, {"path": "/w/z.py"}],
            "diffStr": "--- a/x.py\n+++ b/x.py\n@@ -1 +1 @@\n-a\n+b\n--- a/sub/y.py\n+++ b/sub/y.py\n@@ -1 +1,2 @@\n c\n+d\n"});
        for payload in [
            split,
            json!({"fileName": "/w/n.txt", "newStr": "a\nb\n"}),
            json!({"fileName": "/w/r", "diffStr": "plain"}),
        ] {
            let map = payload.as_object().expect("test value");
            let strip = |e: Edit| Edit { lines: None, ..e };
            let full: Vec<Edit> = edits_of(map, true).into_iter().map(strip).collect();
            let counts = edits_of(map, false);
            assert_eq!(counts, full);
        }
        assert!(
            parse_unified("--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n", false)
                .iter()
                .all(|s| s.lines.is_empty() && s.seen > 0)
        );
    }

    #[test]
    fn multi_file_rows_split_by_header_exact_first_and_never_guess() {
        let combined = edits(
            &json!({"fileName": "/w/x.py", "changes": [{"path": "/w/x.py"}, {"path": "/w/y.py"}], "diffStr": "@@ -1 +1 @@\n-a\n+b\n@@ -4 +4 @@\n-c\n+d\n"}),
        );
        let summary: Vec<_> = combined
            .iter()
            .map(|e| (e.path.as_str(), e.patch_status, e.added))
            .collect();
        assert_eq!(
            summary,
            [
                ("/w/x.py", "unified", 2),
                ("/w/y.py", "patch_unavailable", 0)
            ]
        );
        assert!(
            combined[0].lines.as_ref().expect("test value")[0]
                .text
                .contains("combined patch for 2 files")
        );
        let split = edits(
            &json!({"fileName": "/w/x.py", "changes": [{"path": "/w/x.py"}, {"path": "/w/sub/y.py"}],
            "diffStr": "--- a/x.py\n+++ b/x.py\n@@ -1 +1 @@\n-a\n+b\n--- a/sub/y.py\n+++ b/sub/y.py\n@@ -1 +1,2 @@\n c\n+d\n"}),
        );
        let summary: Vec<_> = split
            .iter()
            .map(|e| (e.path.as_str(), e.patch_status, e.added, e.removed))
            .collect();
        assert_eq!(
            summary,
            [
                ("/w/x.py", "unified", 1, 1),
                ("/w/sub/y.py", "unified", 1, 0)
            ]
        );
        let deleted = "--- a/main.rs\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-fn legacy() {}\n--- a/src/utils/main.rs\n+++ b/src/utils/main.rs\n@@ -1,1 +1,1 @@\n-const v = 1;\n+const v = 2;";
        let both = edits(&json!({"files": ["main.rs", "src/utils/main.rs"], "diffStr": deleted}));
        let summary: Vec<_> = both
            .iter()
            .map(|e| (e.path.as_str(), e.patch_status, e.added, e.removed))
            .collect();
        assert_eq!(
            summary,
            [
                ("main.rs", "unified", 0, 1),
                ("src/utils/main.rs", "unified", 1, 1)
            ]
        );
        let one_deleted = edits(
            &json!({"files": ["main.rs", "src/utils/main.rs"], "diffStr": "--- a/src/utils/main.rs\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-fn helper() {}"}),
        );
        let summary: Vec<_> = one_deleted
            .iter()
            .map(|e| (e.path.as_str(), e.patch_status, e.removed))
            .collect();
        assert_eq!(
            summary,
            [
                ("main.rs", "patch_unavailable", 0),
                ("src/utils/main.rs", "unified", 1)
            ]
        );
        let ambiguous = edits(
            &json!({"files": ["src/a/main.rs", "src/b/main.rs"], "diffStr": "--- a/main.rs\n+++ b/main.rs\n@@ -1,1 +1,1 @@\n-old\n+new"}),
        );
        assert!(
            ambiguous
                .iter()
                .all(|e| e.patch_status == "patch_unavailable")
        );
    }
}
