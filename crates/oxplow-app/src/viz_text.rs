//! Every viz has a text rendering (design rule 17,
//! `.context/extensions-pages.md`): what an agent reads instead
//! of the rows, what `copy` puts on the clipboard, and what a panel says
//! when read as text. One renderer per kit component, each saying what
//! the component shows — a chart's series, a treemap's sizes, a grid's
//! children in order, a tree's nesting, a hunk's diff — capped at
//! [`MAX_ROWS`] rows.

use std::collections::BTreeMap;
use std::path::Path;

use oxplow_db::SqlCell;
use oxplow_domain::DomainError;

use crate::pages::spec::{ColumnFormat, Viz, VizRun};

/// Rows a table-like rendering shows before saying how many more there
/// are.
pub const MAX_ROWS: usize = 50;

/// Files a `hunks` rendering diffs, and the bytes of each file's diff.
pub const MAX_HUNK_FILES: usize = 20;
pub const MAX_HUNK_BYTES: usize = 8_000;

/// What a component needs beyond its rows: a `hunks` viz's diffs (one per
/// row, in row order, up to [`MAX_HUNK_FILES`]) or a `diff` viz's one, a
/// `code` viz's files, an `approvals` viz's proposals.
#[derive(Debug, Clone, Default)]
pub struct Resolved {
    pub diffs: Vec<String>,
    /// A `code` viz's files, one per row (up to [`MAX_HUNK_FILES`]): each
    /// one's text at its revision, cut to its marked lines.
    pub files: Vec<String>,
    /// An `approvals` viz's pending proposals, one line each.
    pub approvals: Vec<String>,
}

/// `run`'s text, resolved first.
pub async fn text_of(
    svc: &crate::Services,
    root: &Path,
    run: &VizRun,
) -> Result<String, DomainError> {
    Ok(render(run, &resolve(svc, root, run).await?))
}

/// What `run`'s component needs beyond its rows: a `hunks` or `diff`
/// viz's diffs, each file read at both revisions in `root`, a `code` or
/// `editor` viz's files, an `approvals` viz's proposals.
pub async fn resolve(
    svc: &crate::Services,
    root: &Path,
    run: &VizRun,
) -> Result<Resolved, DomainError> {
    let mut out = Resolved::default();
    match run.config.viz {
        Viz::Approvals => out.approvals = pending_proposals(svc, run).await?,
        Viz::Code => {
            let c = run.config.code.clone().unwrap_or_default();
            let Some(p) = column(run, c.path.as_ref()) else {
                return Ok(out);
            };
            let (r, f) = (
                column(run, c.revision.as_ref()),
                column(run, c.filesystem.as_ref()),
            );
            let l = column(run, c.lines.as_ref());
            for row in run.result.rows.iter().take(MAX_HUNK_FILES) {
                let at = |i: usize| row.get(i).map(cell).unwrap_or_default();
                let lines = l.and_then(|i| parse_lines(&at(i)));
                let rev = r.map(at).unwrap_or_default();
                let filesystem = f.map(at).unwrap_or_default();
                out.files
                    .push(file_text(svc, root, &filesystem, &at(p), &rev, lines).await);
            }
        }
        Viz::Editor => {
            let e = run.config.editor.clone().unwrap_or_default();
            let (Some(p), Some(row)) = (column(run, e.path.as_ref()), run.result.rows.first())
            else {
                return Ok(out);
            };
            let path = row.get(p).map(cell).unwrap_or_default();
            out.files
                .push(file_text(svc, root, "", &path, "working", None).await);
        }
        Viz::Diff => {
            let d = run.config.diff.clone().unwrap_or_default();
            let (Some(p), Some(f), Some(t), Some(row)) = (
                column(run, d.path.as_ref()),
                column(run, d.from.as_ref()),
                column(run, d.to.as_ref()),
                run.result.rows.first(),
            ) else {
                return Ok(out);
            };
            let at = |i: usize| row.get(i).map(cell).unwrap_or_default();
            out.diffs
                .push(file_diff(svc, root, &at(p), &at(f), &at(t)).await);
        }
        Viz::Hunks => {
            let h = run.config.hunks.clone().unwrap_or_default();
            let (Some(p), Some(f), Some(t)) = (
                column(run, h.path.as_ref()),
                column(run, h.from.as_ref()),
                column(run, h.to.as_ref()),
            ) else {
                return Ok(out);
            };
            for r in run.result.rows.iter().take(MAX_HUNK_FILES) {
                let (path, from, to) = (
                    r.get(p).map(cell).unwrap_or_default(),
                    r.get(f).map(cell).unwrap_or_default(),
                    r.get(t).map(cell).unwrap_or_default(),
                );
                out.diffs
                    .push(file_diff(svc, root, &path, &from, &to).await);
            }
        }
        _ => {}
    }
    Ok(out)
}

/// The pending proposals an `approvals` viz shows, one line each: its
/// params `thread` (a thread ref) and `setting` (a config key) narrow them.
async fn pending_proposals(
    svc: &crate::Services,
    run: &VizRun,
) -> Result<Vec<String>, DomainError> {
    let param = |name: &str| run.params.get(name).map(cell).filter(|v| !v.is_empty());
    let result = svc
        .sql
        .query_sql(
            "SELECT uri, COALESCE(json_extract(preview, '$.summary'), command), actor_kind, \
                    (SELECT title FROM v_thread t WHERE t.id = p.thread_id) \
             FROM v_command_proposal p \
             WHERE decision = 'pending' \
               AND (?1 IS NULL OR thread_id = (SELECT id FROM v_thread WHERE uri = ?1)) \
               AND (?2 IS NULL OR key = ?2) \
             ORDER BY id DESC",
            vec![
                param("thread").map_or(SqlCell::Null(()), SqlCell::Text),
                param("setting")
                    .map(|key| oxplow_domain::uri::build::config_uri(&key))
                    .map_or(SqlCell::Null(()), SqlCell::Text),
            ],
            None,
        )
        .await?;
    Ok(result
        .rows
        .iter()
        .map(|r| {
            let at = |i: usize| r.get(i).map(cell).unwrap_or_default();
            let by = match at(3) {
                title if !title.is_empty() => format!("the {} in “{title}”", at(2)),
                _ => format!("a {}", at(2)),
            };
            format!("- {} — {} (proposed by {by})", at(0), at(1))
        })
        .collect())
}

/// Lines `"12-40"` (or `"12"`) as a 1-based inclusive range, ends in
/// order; none when the text isn't one.
pub fn parse_lines(text: &str) -> Option<(usize, usize)> {
    let (a, b) = match text.trim().split_once('-') {
        Some((a, b)) => (a.trim(), b.trim()),
        None => (text.trim(), text.trim()),
    };
    let (a, b): (usize, usize) = (a.parse().ok()?, b.parse().ok()?);
    (a > 0 && b > 0).then(|| (a.min(b), a.max(b)))
}

/// `path` at revision `rev` of `filesystem` (empty: the local one, whose
/// empty revision is the working tree), cut to `lines` when given and to
/// [`MAX_HUNK_BYTES`], or why it can't be shown.
async fn file_text(
    svc: &crate::Services,
    root: &Path,
    filesystem: &str,
    path: &str,
    rev: &str,
    lines: Option<(usize, usize)>,
) -> String {
    let bytes = if filesystem.is_empty() || filesystem == oxplow_domain::filesystem::LOCAL {
        let parsed: oxplow_domain::vcs::Revision =
            match if rev.is_empty() { "working" } else { rev }.parse() {
                Ok(r) => r,
                Err(e) => return format!("(can't read it: {e})"),
            };
        svc.trees
            .read_at(root, &parsed, path)
            .await
            .map_err(|e| e.to_string())
    } else {
        let cx = oxplow_domain::filesystem::FsCx { stream: None };
        match svc.filesystems.resolve(Some(filesystem)) {
            Ok(fs) => fs
                .read(&cx, (!rev.is_empty()).then_some(rev), path, None)
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        }
    };
    let text = match bytes {
        Ok(Some(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        Ok(None) => {
            return format!(
                "(not there at {})",
                if rev.is_empty() { filesystem } else { rev }
            )
        }
        Err(e) => return format!("(can't read it: {e})"),
    };
    let text = match lines {
        Some((from, to)) => text
            .lines()
            .skip(from - 1)
            .take(to + 1 - from)
            .collect::<Vec<_>>()
            .join("\n"),
        None => text,
    };
    if text.len() <= MAX_HUNK_BYTES {
        return text;
    }
    let mut end = MAX_HUNK_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n(cut at {MAX_HUNK_BYTES} bytes)", &text[..end])
}

/// `path`'s unified diff from revision `from` to `to`, or why there is
/// none.
async fn file_diff(svc: &crate::Services, root: &Path, path: &str, from: &str, to: &str) -> String {
    let side = |rev: &str| {
        let rev = rev.to_string();
        async move {
            let parsed: oxplow_domain::vcs::Revision = rev.parse()?;
            let bytes = svc
                .trees
                .read_at(root, &parsed, path)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<String, String>(
                bytes
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default(),
            )
        }
    };
    match (side(from).await, side(to).await) {
        (Ok(old), Ok(new)) if old == new => "(no changes)".to_string(),
        (Ok(old), Ok(new)) => {
            crate::pin_drift::unified_diff(
                &old,
                &new,
                &format!("{path}@{from}"),
                &format!("{path}@{to}"),
                MAX_HUNK_BYTES,
            )
            .0
        }
        (Err(e), _) | (_, Err(e)) => format!("(can't read it: {e})"),
    }
}

/// `run` as text: a `hunks` viz its resolved diffs; every other component
/// renders its rows.
pub fn render(run: &VizRun, resolved: &Resolved) -> String {
    let rows = &run.result.rows;
    if run.config.viz == Viz::Form {
        // An agent runs the command itself; the text says which.
        let f = run.config.form.clone().unwrap_or_default();
        return format!(
            "A form that runs `{}`{}.",
            f.command.unwrap_or_default(),
            f.defaults
                .filter(|d| d.as_object().is_some_and(|o| !o.is_empty()))
                .map(|d| format!(", starting from {d}"))
                .unwrap_or_default()
        );
    }
    if rows.is_empty() {
        return run
            .config
            .empty
            .clone()
            .unwrap_or_else(|| "No rows.".to_string());
    }
    let body = match run.config.viz {
        Viz::Markdown => {
            // Its `text` column (else the first) of the first row.
            let at = run
                .config
                .markdown
                .as_ref()
                .and_then(|m| m.text.as_deref())
                .and_then(|t| run.result.columns.iter().position(|c| c == t))
                .unwrap_or(0);
            rows.first()
                .and_then(|r| r.get(at))
                .map(cell)
                .unwrap_or_default()
        }
        Viz::Number => rows
            .first()
            .and_then(|r| r.first())
            .map(cell)
            .unwrap_or_default(),
        Viz::Bar => bar(run),
        Viz::Line => line(run),
        Viz::Treemap | Viz::Flame => hierarchy(run),
        Viz::Walkthrough => walkthrough(run),
        Viz::Pager => pager(run),
        Viz::Graph => graph(run),
        Viz::Matrix => matrix(run),
        Viz::Tree => tree(run),
        Viz::Timeline => timeline(run),
        Viz::Spans => spans(run),
        Viz::Detail => detail(run),
        Viz::Sections => sections(run),
        // A board reads as its columns, each a section of its cards.
        Viz::Board => table(run),
        Viz::Steps => steps(run),
        Viz::Hunks => hunks(run, &resolved.diffs),
        Viz::Code => code(run, &resolved.files),
        Viz::Editor => editor(run, &resolved.files),
        Viz::Terminal => terminals(run),
        Viz::Embed => embed(run),
        Viz::Media => media(run),
        Viz::Diff => one_diff(run, &resolved.diffs),
        Viz::Approvals => {
            if resolved.approvals.is_empty() {
                "No proposals wait for a decision.".to_string()
            } else {
                format!(
                    "Proposals waiting for a person's decision (an agent can't decide them):\n{}",
                    resolved.approvals.join("\n")
                )
            }
        }
        Viz::Table | Viz::List | Viz::Icons | Viz::Form | Viz::Settings => table(run),
        // A component's rendering is its own; an agent reads its rows.
        Viz::Custom => format!(
            "(custom component `{}/{}`; its table rendering)\n{}",
            run.config.extension,
            run.config
                .custom
                .as_ref()
                .and_then(|c| c.component.clone())
                .unwrap_or_default(),
            table(run)
        ),
    };
    let mut out = body;
    if run.result.truncated {
        out.push_str("\n(the query stopped at its row limit)");
    }
    for note in &run.result.notes {
        out.push_str(&format!("\n({note})"));
    }
    out
}

fn cell(c: &SqlCell) -> String {
    match c {
        SqlCell::Null(()) => String::new(),
        SqlCell::Text(t) => t.clone(),
        SqlCell::Int(i) => i.to_string(),
        SqlCell::Real(r) => r.to_string(),
        SqlCell::Bool(b) => b.to_string(),
    }
}

/// An `items` cell: a JSON array of strings and `{ text, hint? }` objects
/// as `text (hint) · text`. A value that isn't such a list reads as it is.
fn items(c: &SqlCell) -> String {
    let raw = cell(c);
    let Ok(serde_json::Value::Array(list)) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return raw;
    };
    list.iter()
        .filter_map(|item| match item {
            serde_json::Value::String(text) => Some(text.clone()),
            serde_json::Value::Object(o) => {
                let text = o.get("text")?.as_str()?;
                Some(match o.get("hint").and_then(|h| h.as_str()) {
                    Some(hint) if !hint.is_empty() => format!("{text} ({hint})"),
                    _ => text.to_string(),
                })
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// A `marks` cell as its marks joined by spaces, a hint in parentheses
/// (`1A (added) 2M`); a value that is not a list of marks reads as it is.
fn marks(c: &SqlCell) -> String {
    let raw = cell(c);
    let Ok(serde_json::Value::Array(list)) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return raw;
    };
    // A mark with `gap` starts a new group: a dot before it.
    let mut out = String::new();
    for m in &list {
        let (text, gap) = match m {
            serde_json::Value::String(text) => (text.clone(), false),
            serde_json::Value::Object(o) => {
                let Some(text) = o.get("text").and_then(|t| t.as_str()) else {
                    continue;
                };
                let gap = matches!(o.get("gap"), Some(serde_json::Value::Bool(true)))
                    || o.get("gap").and_then(|g| g.as_i64()) == Some(1);
                let text = match o.get("hint").and_then(|h| h.as_str()) {
                    Some(hint) if !hint.is_empty() => format!("{text} ({hint})"),
                    _ => text.to_string(),
                };
                (text, gap)
            }
            _ => continue,
        };
        if !out.is_empty() {
            out.push_str(if gap { " · " } else { " " });
        }
        out.push_str(&text);
    }
    out
}

/// A `source` cell (`{ kind, label, uri? }`) as who: `agent in <label>`,
/// `<kind> <label>`, `You`. A value that isn't one reads as it is.
fn source(c: &SqlCell) -> String {
    let raw = cell(c);
    let Ok(serde_json::Value::Object(o)) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return raw;
    };
    let (Some(kind), Some(label)) = (
        o.get("kind").and_then(|k| k.as_str()),
        o.get("label").and_then(|l| l.as_str()),
    ) else {
        return raw;
    };
    match kind {
        "you" => label.to_string(),
        "agent" => format!("agent in {label}"),
        other => format!("{other} {label}"),
    }
}

/// Row `r`'s value in result column `i`, as the person reads it: an
/// `items` column as its items, a `source` column as who.
fn value(run: &VizRun, r: &[SqlCell], i: usize) -> String {
    let Some(c) = r.get(i) else {
        return String::new();
    };
    let format = run
        .result
        .columns
        .get(i)
        .and_then(|key| run.config.columns.iter().find(|c| &c.key == key))
        .and_then(|c| c.format);
    // A column's `badges` read as its marks.
    let badges = run.result.columns.get(i).is_some_and(|key| {
        run.config
            .columns
            .iter()
            .any(|c| c.badges.as_ref() == Some(key))
    });
    if badges {
        return marks(c);
    }
    match format {
        Some(ColumnFormat::Items) => items(c),
        Some(ColumnFormat::Marks) => marks(c),
        Some(ColumnFormat::Source) => source(c),
        Some(ColumnFormat::Snippet) => cell(c).replace(['«', '»'], ""),
        _ => cell(c),
    }
}

/// A number: a finite JSON number, or text that is a finite decimal number
/// once trimmed (`" 2.5 "`, `"1e3"`; not `nan`, `inf` or `0x10`). The view
/// (`colorScale.ts` `num`) reads numbers the same way.
fn number(c: &SqlCell) -> Option<f64> {
    let n = match c {
        SqlCell::Int(i) => *i as f64,
        SqlCell::Real(r) => *r,
        // Rust's float parse takes `inf`, `nan` and `infinity`: the finite
        // check drops them; it takes no hex.
        SqlCell::Text(t) => t.trim().parse().ok()?,
        _ => return None,
    };
    n.is_finite().then_some(n)
}

/// A number without float noise: a float's sum shows as `0.3`, not
/// `0.30000000000000004`, and a small value keeps its digits (`0.0042`).
fn fmt_number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    let s = format!("{v:.12}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" {
        "0".into()
    } else {
        s.to_string()
    }
}

/// A markdown table of `header` and `rows`, capped at [`MAX_ROWS`].
fn markdown_table(header: &[String], rows: &[Vec<String>]) -> String {
    let esc = |t: &str| t.replace('|', "\\|").replace('\n', " ");
    let mut out = format!(
        "| {} |\n|{}\n",
        header
            .iter()
            .map(|h| esc(h))
            .collect::<Vec<_>>()
            .join(" | "),
        " --- |".repeat(header.len())
    );
    for r in rows.iter().take(MAX_ROWS) {
        out.push_str(&format!(
            "| {} |\n",
            r.iter().map(|c| esc(c)).collect::<Vec<_>>().join(" | ")
        ));
    }
    if rows.len() > MAX_ROWS {
        out.push_str(&format!("({} more rows)\n", rows.len() - MAX_ROWS));
    }
    out
}

/// What a table or list shows: the declared columns in their order (with
/// their labels), or every result column when none are declared; a
/// grouped one, a section per group in the order each first appears.
fn table(run: &VizRun) -> String {
    let body = table_body(run);
    let hidden = hidden_columns(run);
    if hidden.is_empty() {
        body
    } else {
        format!("{body}\n(not shown: {})", hidden.join(", "))
    }
}

/// The loader columns a viz with `columns:` leaves out: the list names the
/// columns to show, so the rest are hidden (they still exist for actions
/// and links). Never the row-styling ones, which are left out on purpose.
fn hidden_columns(run: &VizRun) -> Vec<String> {
    let c = &run.config;
    if c.columns.is_empty() {
        return Vec::new();
    }
    let named: Vec<&String> = c
        .columns
        .iter()
        .flat_map(|c| std::iter::once(&c.key).chain(c.badges.iter()))
        .chain(c.group.iter().map(|g| &g.by))
        .chain(c.emphasis.iter())
        .chain(c.reveal.iter())
        .chain(c.depth.iter())
        .collect();
    run.result
        .columns
        .iter()
        .filter(|k| !named.contains(k))
        .cloned()
        .collect()
}

fn table_body(run: &VizRun) -> String {
    let shown = shown(run);
    let header: Vec<String> = shown.iter().map(|(_, l)| l.clone()).collect();
    let line = |r: &Vec<SqlCell>| -> Vec<String> {
        shown.iter().map(|(i, _)| value(run, r, *i)).collect()
    };
    let by = run
        .config
        .group
        .as_ref()
        .and_then(|g| column(run, Some(&g.by)));
    let Some(by) = by else {
        let rows: Vec<Vec<String>> = run.result.rows.iter().map(line).collect();
        return markdown_table(&header, &rows);
    };
    // The declared values first, in order (an empty one reads as none),
    // then the rest as each first appears.
    let mut groups: Vec<(String, Vec<Vec<String>>)> = run
        .config
        .group
        .as_ref()
        .map(|g| g.values.iter().map(|v| (v.clone(), Vec::new())).collect())
        .unwrap_or_default();
    for r in &run.result.rows {
        let name = r.get(by).map(cell).unwrap_or_default();
        match groups.iter_mut().find(|(g, _)| *g == name) {
            Some((_, rows)) => rows.push(line(r)),
            None => groups.push((name, vec![line(r)])),
        }
    }
    groups
        .iter()
        .map(|(name, rows)| match rows.is_empty() {
            true => format!("### {name}\n\n(none)\n"),
            false => format!("### {name}\n\n{}", markdown_table(&header, rows)),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The displayed columns (the UI's `displayColumns`): the declared ones in
/// their order with their labels, else every result column — never the
/// row-styling ones (`group.by`, `emphasis`, `reveal`, `depth`) nor a
/// `lanes` column (how the rows look, not what they say).
fn shown(run: &VizRun) -> Vec<(usize, String)> {
    let styling: Vec<&String> = run
        .config
        .group
        .iter()
        .map(|g| &g.by)
        .chain(run.config.emphasis.iter())
        .chain(run.config.reveal.iter())
        .chain(run.config.depth.iter())
        .chain(
            run.config
                .columns
                .iter()
                .filter(|c| c.format == Some(crate::pages::spec::ColumnFormat::Lanes))
                .map(|c| &c.key),
        )
        .collect();
    let all: Vec<(usize, String)> = if run.config.columns.is_empty() {
        run.result.columns.iter().cloned().enumerate().collect()
    } else {
        run.config
            .columns
            .iter()
            .flat_map(|c| {
                let at = |key: &String| run.result.columns.iter().position(|k| k == key);
                let Some(i) = at(&c.key) else {
                    return vec![];
                };
                // Its `badges` read as a column of their own, after it.
                let badges = c.badges.as_ref().and_then(|b| Some((at(b)?, b.clone())));
                std::iter::once((i, c.label.clone().unwrap_or_else(|| c.key.clone())))
                    .chain(badges)
                    .collect()
            })
            .collect()
    };
    all.into_iter()
        .filter(|(i, _)| !styling.contains(&&run.result.columns[*i]))
        .collect()
}

/// A tree: each row under the row its parent names, indented; rows whose
/// parent isn't in the result are roots.
fn tree(run: &VizRun) -> String {
    let t = run.config.tree.clone().unwrap_or_default();
    if let Some(path) = column(run, t.path.as_ref()) {
        return path_tree(run, &t, path);
    }
    let (Some(id), Some(parent), Some(label)) = (
        column(run, t.id.as_ref()),
        column(run, t.parent.as_ref()),
        column(run, t.label.as_ref()),
    ) else {
        return table(run);
    };
    // A lazy tree's run is one level: a row the `branch` column marks
    // opens by running the viz again with `lazy` set to its id.
    let lazy = t.lazy.as_deref().and_then(|p| {
        let branch = column(run, t.branch.as_ref())?;
        Some((p, branch))
    });
    let rows = &run.result.rows;
    let ids: Vec<String> = rows
        .iter()
        .map(|r| r.get(id).map(cell).unwrap_or_default())
        .collect();
    let parent_of: Vec<Option<usize>> = rows
        .iter()
        .map(|r| {
            let p = r.get(parent).map(cell).unwrap_or_default();
            (!p.is_empty())
                .then(|| ids.iter().position(|i| *i == p))
                .flatten()
        })
        .collect();
    // A row that opens lazily: marked `branch`, with no children here.
    let opens = |at: usize| -> bool {
        lazy.is_some_and(|(_, branch)| {
            rows[at].get(branch).is_some_and(truthy) && !parent_of.contains(&Some(at))
        })
    };
    struct Walk<'a> {
        rows: &'a [Vec<SqlCell>],
        label: usize,
        value: Option<usize>,
        count: Option<usize>,
        parent_of: &'a [Option<usize>],
        opens: &'a dyn Fn(usize) -> bool,
        seen: Vec<bool>,
        lines: Vec<String>,
    }
    impl Walk<'_> {
        fn walk(&mut self, at: usize, depth: usize) {
            if self.seen[at] {
                return;
            }
            self.seen[at] = true;
            let shown = |column: Option<usize>| {
                column
                    .and_then(|c| self.rows[at].get(c))
                    .map(cell)
                    .filter(|v| !v.is_empty())
            };
            let value = shown(self.value).map_or(String::new(), |v| {
                let (first, rest) = v.split_once('\n').unwrap_or((&v, ""));
                let more = if rest.is_empty() { "" } else { " …" };
                format!(": {first}{more}")
            });
            let count = shown(self.count).map_or(String::new(), |n| format!(" ({n})"));
            self.lines.push(format!(
                "{}- {}{}{value}{count}",
                "  ".repeat(depth),
                if (self.opens)(at) { "▸ " } else { "" },
                self.rows[at].get(self.label).map(cell).unwrap_or_default()
            ));
            for child in 0..self.parent_of.len() {
                if self.parent_of[child] == Some(at) {
                    self.walk(child, depth + 1);
                }
            }
        }
    }
    let mut w = Walk {
        rows,
        label,
        value: column(run, t.value.as_ref()),
        count: column(run, t.count.as_ref()),
        parent_of: &parent_of,
        opens: &opens,
        seen: vec![false; rows.len()],
        lines: Vec::new(),
    };
    for root in (0..rows.len()).filter(|i| parent_of[*i].is_none()) {
        w.walk(root, 0);
    }
    let lines = w.lines;
    let mut text = capped_lines(lines);
    if let Some((param, _)) = lazy {
        let now = run.params.get(param).map(cell).unwrap_or_default();
        text.push_str(&format!(
            "\n\nA ▸ row opens with `{param}=<id>`: run the viz with it to read that level (this run: `{param}={now}`)."
        ));
    }
    text
}

/// A tree over paths (`tree.path`): its folders made from the paths, each
/// name with its status letters (`pages/path_tree.rs`). A lazy one is one
/// folder's level: each row by its name, a branch marked `▸`.
fn path_tree(run: &VizRun, t: &crate::pages::spec::VizTree, path: usize) -> String {
    use crate::pages::path_tree;
    let rows = &run.result.rows;
    let status_col = column(run, t.status.as_ref());
    let status_of = |r: &[SqlCell]| -> Option<String> {
        status_col
            .and_then(|c| r.get(c))
            .map(cell)
            .filter(|s| !s.is_empty())
    };
    let letters = |marks: &[&path_tree::Mark]| -> String {
        let l: String = marks.iter().map(|m| m.letter).collect();
        if l.is_empty() {
            l
        } else {
            format!(" {l}")
        }
    };
    if let Some(param) = t.lazy.as_deref() {
        let branch = column(run, t.branch.as_ref());
        let lines: Vec<String> = rows
            .iter()
            .map(|r| {
                let p = r.get(path).map(cell).unwrap_or_default();
                let name = p
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .to_string();
                let opens = branch.and_then(|b| r.get(b)).is_some_and(truthy);
                let mark: Vec<&path_tree::Mark> = status_of(r)
                    .as_deref()
                    .and_then(path_tree::mark)
                    .into_iter()
                    .collect();
                format!(
                    "- {}{name}{}",
                    if opens { "▸ " } else { "" },
                    letters(&mark)
                )
            })
            .collect();
        let now = run.params.get(param).map(cell).unwrap_or_default();
        return format!(
            "{}\n\nA ▸ row opens with `{param}=<id>`: run the viz with it to read that level (this run: `{param}={now}`).",
            capped_lines(lines)
        );
    }
    let paths: Vec<(String, Option<String>)> = rows
        .iter()
        .map(|r| (r.get(path).map(cell).unwrap_or_default(), status_of(r)))
        .collect();
    fn walk(
        nodes: &[path_tree::PathNode],
        depth: usize,
        letters: &dyn Fn(&[&path_tree::Mark]) -> String,
        out: &mut Vec<String>,
    ) {
        for n in nodes {
            let slash = if n.is_folder() { "/" } else { "" };
            out.push(format!(
                "{}- {}{slash}{}",
                "  ".repeat(depth),
                n.label,
                letters(&n.marks)
            ));
            walk(&n.children, depth + 1, letters, out);
        }
    }
    let mut lines = Vec::new();
    walk(&path_tree::build(&paths), 0, &letters, &mut lines);
    capped_lines(lines)
}

/// A cell that counts as true: not null, zero, empty or false.
fn truthy(c: &SqlCell) -> bool {
    match c {
        SqlCell::Null(()) => false,
        SqlCell::Bool(b) => *b,
        SqlCell::Int(i) => *i != 0,
        SqlCell::Real(r) => *r != 0.0,
        SqlCell::Text(s) => !s.is_empty() && s != "0" && s != "false",
    }
}

/// A timeline: each row's time and label, oldest first, with its ref.
fn timeline(run: &VizRun) -> String {
    let t = run.config.timeline.clone().unwrap_or_default();
    let (Some(at), Some(label)) = (column(run, t.at.as_ref()), column(run, t.label.as_ref()))
    else {
        return table(run);
    };
    let link = column(run, t.uri_column.as_ref());
    let mut entries: Vec<(String, String)> = run
        .result
        .rows
        .iter()
        .map(|r| {
            let mut line = format!(
                "{} — {}",
                r.get(at).map(cell).unwrap_or_default(),
                r.get(label).map(cell).unwrap_or_default()
            );
            if let Some(v) = link
                .and_then(|l| r.get(l))
                .map(cell)
                .filter(|v| !v.is_empty())
            {
                line.push_str(&format!(" ({v})"));
            }
            (r.get(at).map(cell).unwrap_or_default(), format!("- {line}"))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    capped_lines(entries.into_iter().map(|(_, l)| l).collect())
}

/// A time cell as epoch ms: a number of ms, RFC 3339 text, or SQLite's own
/// `YYYY-MM-DD HH:MM:SS[.fff]` (no zone), read as UTC as the desktop reads it.
fn time_ms(c: &SqlCell) -> Option<i64> {
    let ms = |at: time::OffsetDateTime| (at.unix_timestamp_nanos() / 1_000_000) as i64;
    match c {
        SqlCell::Int(i) => Some(*i),
        SqlCell::Real(r) => Some(*r as i64),
        SqlCell::Text(t) => {
            let t = t.trim();
            if let Ok(at) =
                time::OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339)
            {
                return Some(ms(at));
            }
            let plain = time::macros::format_description!(
                version = 2,
                "[year]-[month]-[day][first [ ][T]][hour]:[minute][optional [:[second][optional [.[subsecond]]]]]"
            );
            time::PrimitiveDateTime::parse(t, &plain)
                .ok()
                .map(|at| ms(at.assume_utc()))
        }
        _ => None,
    }
}

/// How long `ms` is, as a person says it: `450ms`, `2s`, `2m 30s`, `1h 5m`.
fn span_length(ms: i64) -> String {
    let ms = ms.max(0);
    let s = ms / 1000;
    match s {
        _ if ms < 1000 => format!("{ms}ms"),
        0..=59 => format!("{s}s"),
        60..=3599 if s % 60 == 0 => format!("{}m", s / 60),
        60..=3599 => format!("{}m {}s", s / 60, s % 60),
        _ if (s % 3600) / 60 == 0 => format!("{}h", s / 3600),
        _ => format!("{}h {}m", s / 3600, (s % 3600) / 60),
    }
}

/// Spans: each lane (in the order its first span starts), its spans under
/// their parents in start order, each with its start and how long it took
/// (a moment: its time alone). The rows with no start are counted.
fn spans(run: &VizRun) -> String {
    let s = run.config.spans.clone().unwrap_or_default();
    let (Some(start), Some(label)) = (column(run, s.start.as_ref()), column(run, s.label.as_ref()))
    else {
        return table(run);
    };
    let [end, lane, id, parent] =
        [&s.end, &s.lane, &s.id, &s.parent].map(|c| column(run, c.as_ref()));
    struct Span {
        id: Option<String>,
        parent: Option<String>,
        lane: String,
        start: i64,
        line: String,
    }
    let text = |r: &[SqlCell], at: Option<usize>| {
        at.and_then(|i| r.get(i))
            .map(cell)
            .filter(|v| !v.is_empty())
    };
    let mut unplaced = 0;
    let mut all: Vec<Span> = Vec::new();
    for r in &run.result.rows {
        let Some(begin) = r.get(start).and_then(time_ms) else {
            unplaced += 1;
            continue;
        };
        let at = r.get(start).map(cell).unwrap_or_default();
        let name = r.get(label).map(cell).unwrap_or_default();
        // An end before the start is a moment, as the desktop draws it.
        let line = match end.and_then(|e| r.get(e)).and_then(time_ms) {
            Some(finish) if finish >= begin => {
                format!("{name} — {at}, {}", span_length(finish - begin))
            }
            _ => format!("{name} — at {at}"),
        };
        all.push(Span {
            id: text(r, id),
            parent: text(r, parent),
            lane: text(r, lane).unwrap_or_default(),
            start: begin,
            line,
        });
    }
    all.sort_by_key(|sp| sp.start);
    let ids: std::collections::HashSet<&str> =
        all.iter().filter_map(|sp| sp.id.as_deref()).collect();
    let mut lanes: Vec<&str> = Vec::new();
    for sp in &all {
        if !lanes.contains(&sp.lane.as_str()) {
            lanes.push(&sp.lane);
        }
    }
    // A span and its children, in start order, under it (a parent that
    // isn't in the result leaves the span a root; `seen` stops a cycle).
    fn walk<'a>(
        all: &'a [Span],
        of: &'a Span,
        depth: usize,
        seen: &mut std::collections::HashSet<*const Span>,
        out: &mut Vec<String>,
    ) {
        if !seen.insert(of as *const Span) {
            return;
        }
        out.push(format!("{}- {}", "  ".repeat(depth), of.line));
        let Some(me) = of.id.as_deref() else { return };
        for child in all.iter().filter(|c| c.parent.as_deref() == Some(me)) {
            walk(all, child, depth + 1, seen, out);
        }
    }
    // Each lane gets its share of the line budget, so a late lane is never
    // crowded out by a busy one; past its share a lane keeps its shallow
    // spans (roots before calls) and says how many it left out.
    let headed = lanes.len() > 1 || lanes.first().is_some_and(|l| !l.is_empty());
    let share = (MAX_ROWS / lanes.len().max(1)).max(5);
    let mut lines = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for lane in lanes {
        if headed {
            lines.push(format!("**{}**", if lane.is_empty() { "—" } else { lane }));
        }
        let mine: Vec<&Span> = all.iter().filter(|sp| sp.lane == lane).collect();
        let mut walked = Vec::new();
        for root in mine
            .iter()
            .filter(|sp| sp.parent.as_deref().is_none_or(|p| !ids.contains(p)))
        {
            walk(&all, root, 0, &mut seen, &mut walked);
        }
        // What a cycle kept from being reached, as roots.
        for sp in &mine {
            walk(&all, sp, 0, &mut seen, &mut walked);
        }
        if walked.len() <= share {
            lines.extend(walked);
            continue;
        }
        let roots = walked.iter().filter(|l| l.starts_with("- ")).count();
        // Every root while they fit, then the first children with the room left.
        let mut room = share.saturating_sub(roots);
        let mut taken = 0;
        let kept: Vec<String> = walked
            .into_iter()
            .filter(|l| {
                let keep = if l.starts_with("- ") {
                    taken < share
                } else {
                    let fits = room > 0;
                    room = room.saturating_sub(1);
                    fits
                };
                taken += usize::from(keep);
                keep
            })
            .collect();
        let left = mine.len() - kept.len();
        lines.extend(kept);
        lines.push(format!("({left} more in this lane)"));
    }
    let mut out = lines.join("\n");
    match unplaced {
        0 => {}
        1 => out.push_str("\n\n1 row has no start and isn't drawn."),
        n => out.push_str(&format!("\n\n{n} rows have no start and aren't drawn.")),
    }
    out
}

/// A detail: the first row's displayed columns as label/value lines. A
/// column with a `when` is a fact only while that column of the row is
/// truthy.
fn detail(run: &VizRun) -> String {
    let Some(row) = run.result.rows.first() else {
        return String::new();
    };
    let drawn = |i: usize| {
        let key = &run.result.columns[i];
        let when = run
            .config
            .columns
            .iter()
            .find(|c| &c.key == key)
            .and_then(|c| c.when.as_ref());
        match when.and_then(|w| run.result.columns.iter().position(|k| k == w)) {
            Some(at) => row.get(at).is_some_and(truthy),
            None => true,
        }
    };
    shown(run)
        .into_iter()
        .filter(|(i, _)| drawn(*i))
        .map(|(i, l)| format!("**{l}**: {}", value(run, row, i)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Sections: per row, a `###` heading (its link after it), the row's
/// displayed `columns` as label/value lines, then its markdown body — as
/// the person reads the subsections. The role columns are not facts. With
/// a `group`, a `###` heading per group (its link after it, groups in the
/// order each first appears) and the rows' headings one level deeper; a
/// row with no group stays at the groups' level.
fn sections(run: &VizRun) -> String {
    let s = run.config.sections.clone().unwrap_or_default();
    let Some(title) = column(run, s.title.as_ref()) else {
        return table(run);
    };
    let link = column(run, s.link.as_ref());
    let body = column(run, s.body.as_ref());
    let group = column(run, s.group.as_ref());
    let group_link = column(run, s.group_link.as_ref());
    let role: Vec<usize> = [
        Some(title),
        link,
        body,
        column(run, s.id.as_ref()),
        group,
        group_link,
    ]
    .into_iter()
    .flatten()
    .collect();
    let facts: Vec<(usize, String)> = shown(run)
        .into_iter()
        .filter(|(i, _)| !role.contains(i))
        .collect();
    let block = |r: &Vec<SqlCell>, hashes: &str| {
        let at = |i: usize| Some(value(run, r, i)).filter(|v| !v.is_empty());
        let mut out = format!("{hashes} {}", at(title).unwrap_or_default());
        if let Some(uri) = link.and_then(at) {
            out.push_str(&format!(" ({uri})"));
        }
        for (i, label) in &facts {
            out.push_str(&format!("\n**{label}**: {}", at(*i).unwrap_or_default()));
        }
        if let Some(text) = body.and_then(at) {
            out.push_str(&format!("\n\n{text}"));
        }
        out
    };
    let named = |r: &Vec<SqlCell>| group.map(|g| value(run, r, g)).filter(|v| !v.is_empty());
    // Each group once, in the order it first appears, with its rows; a row
    // with no group is a block of its own where it falls.
    enum Part<'a> {
        Group(String, &'a Vec<SqlCell>, Vec<&'a Vec<SqlCell>>),
        Loose(&'a Vec<SqlCell>),
    }
    let mut parts: Vec<Part> = Vec::new();
    for r in &run.result.rows {
        match named(r) {
            Some(name) => match parts.iter_mut().find_map(|p| match p {
                Part::Group(n, _, rows) if *n == name => Some(rows),
                _ => None,
            }) {
                Some(rows) => rows.push(r),
                None => parts.push(Part::Group(name, r, vec![r])),
            },
            None => parts.push(Part::Loose(r)),
        }
    }
    let blocks: Vec<String> = parts
        .iter()
        .map(|p| match p {
            Part::Loose(r) => block(r, "###"),
            Part::Group(name, first, rows) => {
                let mut out = format!("### {name}");
                if let Some(uri) = group_link
                    .map(|g| value(run, first, g))
                    .filter(|v| !v.is_empty())
                {
                    out.push_str(&format!(" ({uri})"));
                }
                for r in rows {
                    out.push_str("\n\n");
                    out.push_str(&block(r, "####"));
                }
                out
            }
        })
        .collect();
    let more = blocks.len().saturating_sub(MAX_ROWS);
    let mut out: Vec<String> = blocks.into_iter().take(MAX_ROWS).collect();
    if more > 0 {
        out.push(format!("({more} more rows)"));
    }
    out.join("\n\n")
}

/// Steps: a numbered checklist — `[x]` done, `[>]` active, `[!]` failed,
/// `[ ]` anything else.
fn steps(run: &VizRun) -> String {
    let s = run.config.steps.clone().unwrap_or_default();
    let Some(label) = column(run, s.label.as_ref()) else {
        return table(run);
    };
    let status = column(run, s.status.as_ref());
    capped_lines(
        run.result
            .rows
            .iter()
            .enumerate()
            .map(|(n, r)| {
                let mark = match status.and_then(|c| r.get(c)).map(cell).as_deref() {
                    Some("done") => "[x]",
                    Some("active") => "[>]",
                    Some("failed") => "[!]",
                    _ => "[ ]",
                };
                format!(
                    "{}. {mark} {}",
                    n + 1,
                    r.get(label).map(cell).unwrap_or_default()
                )
            })
            .collect(),
    )
}

/// Hunks: each row's file and revisions, then its diff.
fn hunks(run: &VizRun, diffs: &[String]) -> String {
    let h = run.config.hunks.clone().unwrap_or_default();
    let (Some(p), Some(f), Some(t)) = (
        column(run, h.path.as_ref()),
        column(run, h.from.as_ref()),
        column(run, h.to.as_ref()),
    ) else {
        return table(run);
    };
    let rows = &run.result.rows;
    let mut out: Vec<String> = rows
        .iter()
        .zip(diffs)
        .map(|(r, diff)| {
            format!(
                "#### {} ({} → {})\n\n```diff\n{}\n```",
                r.get(p).map(cell).unwrap_or_default(),
                r.get(f).map(cell).unwrap_or_default(),
                r.get(t).map(cell).unwrap_or_default(),
                diff.trim_end()
            )
        })
        .collect();
    if rows.len() > diffs.len() {
        out.push(format!("({} more files)", rows.len() - diffs.len()));
    }
    out.join("\n\n")
}

/// Code: each row's file, revision and marked lines, then its text in a
/// fence named for its extension.
/// The terminals a viz shows, one line each. Their output isn't read here
/// (an agent never reads a person's terminal; a session's transcript is).
fn terminals(run: &VizRun) -> String {
    let t = run.config.terminal.clone().unwrap_or_default();
    let Some(of) = column(run, t.of.as_ref()) else {
        return table(run);
    };
    let title = column(run, t.title.as_ref());
    let lines: Vec<String> = run
        .result
        .rows
        .iter()
        .map(|row| {
            let at = |i: usize| row.get(i).map(cell).unwrap_or_default();
            let uri = at(of);
            let name = title.map(at).filter(|n| !n.is_empty()).unwrap_or_else(|| uri.clone());
            if uri.contains("/agent_session?") {
                format!("- Agent session {name} ({uri}): its output isn't readable here; read its transcript.")
            } else {
                format!("- Terminal {name} ({uri})")
            }
        })
        .collect();
    if lines.is_empty() {
        "No terminals.".into()
    } else {
        lines.join("\n")
    }
}

/// The file an editor shows, as saved: what an agent reads of it (the
/// person's unsaved edits stay in their window).
fn editor(run: &VizRun, files: &[String]) -> String {
    let e = run.config.editor.clone().unwrap_or_default();
    let (Some(p), Some(row), Some(text)) = (
        column(run, e.path.as_ref()),
        run.result.rows.first(),
        files.first(),
    ) else {
        return table(run);
    };
    let path = row.get(p).map(cell).unwrap_or_default();
    format!(
        "#### {path}, being edited (as saved; unsaved edits aren't here)\n\n```{}\n{}\n```",
        fence_of(&path),
        text.trim_end()
    )
}

/// A web page: the first row's URL, as a link line (the page itself is
/// opened on the person's machine, never read here).
fn embed(run: &VizRun) -> String {
    let e = run.config.embed.clone().unwrap_or_default();
    let (Some(u), Some(row)) = (column(run, e.url.as_ref()), run.result.rows.first()) else {
        return table(run);
    };
    let url = row.get(u).map(cell).unwrap_or_default();
    format!("[{url}]({url}) — a web page, opened in its own window")
}

/// Media is a line per file saying where it is and what it is: text can't
/// show an image or a PDF, so the agent learns the file to read instead.
fn media(run: &VizRun) -> String {
    let m = run.config.media.clone().unwrap_or_default();
    let Some(p) = column(run, m.path.as_ref()) else {
        return table(run);
    };
    let (f, r) = (
        column(run, m.filesystem.as_ref()),
        column(run, m.revision.as_ref()),
    );
    run.result
        .rows
        .iter()
        .map(|row| {
            let at = |i: Option<usize>| i.and_then(|i| row.get(i)).map(cell).unwrap_or_default();
            let path = at(Some(p));
            let what = if is_pdf(&path) { "a PDF" } else { "an image" };
            let fs = at(f);
            let rev = at(r);
            let where_ = match (fs.as_str(), rev.as_str()) {
                ("" | "oxplow:local", "") => String::new(),
                ("" | "oxplow:local", rev) => format!("@{rev}"),
                (fs, "") => format!(" on {fs}"),
                (fs, rev) => format!(" on {fs}@{rev}"),
            };
            format!("- {path}{where_} — {what}, shown in the app")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_pdf(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// A fence's language for `path`: its extension, when it is one word.
fn fence_of(path: &str) -> String {
    std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn code(run: &VizRun, files: &[String]) -> String {
    let c = run.config.code.clone().unwrap_or_default();
    let (Some(p), Some(r)) = (
        column(run, c.path.as_ref()),
        column(run, c.revision.as_ref()),
    ) else {
        return table(run);
    };
    let l = column(run, c.lines.as_ref());
    let rows = &run.result.rows;
    let mut out: Vec<String> = rows
        .iter()
        .zip(files)
        .map(|(row, text)| {
            let at = |i: usize| row.get(i).map(cell).unwrap_or_default();
            let path = at(p);
            let lines = l
                .and_then(|i| parse_lines(&at(i)))
                .map(|(a, b)| format!(":{a}-{b}"))
                .unwrap_or_default();
            let fence = fence_of(&path);
            format!(
                "#### {path}@{}{lines}\n\n```{fence}\n{}\n```",
                at(r),
                text.trim_end()
            )
        })
        .collect();
    if rows.len() > files.len() {
        out.push(format!("({} more files)", rows.len() - files.len()));
    }
    out.join("\n\n")
}

/// Diff: the first row's file and revisions, then its diff.
fn one_diff(run: &VizRun, diffs: &[String]) -> String {
    let d = run.config.diff.clone().unwrap_or_default();
    let (Some(p), Some(f), Some(t), Some(row), Some(diff)) = (
        column(run, d.path.as_ref()),
        column(run, d.from.as_ref()),
        column(run, d.to.as_ref()),
        run.result.rows.first(),
        diffs.first(),
    ) else {
        return table(run);
    };
    let at = |i: usize| row.get(i).map(cell).unwrap_or_default();
    format!(
        "#### {} ({} → {})\n\n```diff\n{}\n```",
        at(p),
        at(f),
        at(t),
        diff.trim_end()
    )
}

/// `lines` joined, capped at [`MAX_ROWS`] with how many more.
fn capped_lines(lines: Vec<String>) -> String {
    let more = lines.len().saturating_sub(MAX_ROWS);
    let mut out: Vec<String> = lines.into_iter().take(MAX_ROWS).collect();
    if more > 0 {
        out.push(format!("({more} more rows)"));
    }
    out.join("\n")
}

fn column(run: &VizRun, name: Option<&String>) -> Option<usize> {
    let name = name?;
    run.result.columns.iter().position(|c| c == name)
}

/// Bars: each label and its value, and the total.
fn bar(run: &VizRun) -> String {
    let chart = run.config.chart.clone().unwrap_or_default();
    let (Some(x), Some(y)) = (column(run, chart.x.as_ref()), column(run, chart.y.as_ref())) else {
        return table(run);
    };
    let mut total = 0.0;
    let mut rows: Vec<Vec<String>> = Vec::new();
    for r in &run.result.rows {
        let v = r.get(y).and_then(number).unwrap_or(0.0);
        total += v;
        rows.push(vec![r.get(x).map(cell).unwrap_or_default(), fmt_number(v)]);
    }
    let header = vec![
        chart.x.clone().unwrap_or_default(),
        chart.y.clone().unwrap_or_default(),
    ];
    format!(
        "{}Total: {}",
        markdown_table(&header, &rows),
        fmt_number(total)
    )
}

/// Lines: one row per x, one column per series, and each series' total.
fn line(run: &VizRun) -> String {
    let chart = run.config.chart.clone().unwrap_or_default();
    let (Some(x), Some(y)) = (column(run, chart.x.as_ref()), column(run, chart.y.as_ref())) else {
        return table(run);
    };
    let s = column(run, chart.series.as_ref());
    let mut series: Vec<String> = Vec::new();
    let mut xs: Vec<String> = Vec::new();
    let mut values: BTreeMap<(String, String), f64> = BTreeMap::new();
    for r in &run.result.rows {
        let xv = r.get(x).map(cell).unwrap_or_default();
        let name = s
            .and_then(|s| r.get(s))
            .map(cell)
            .unwrap_or_else(|| chart.y.clone().unwrap_or_default());
        let Some(v) = r.get(y).and_then(number) else {
            continue;
        };
        if !xs.contains(&xv) {
            xs.push(xv.clone());
        }
        if !series.contains(&name) {
            series.push(name.clone());
        }
        *values.entry((xv, name)).or_default() += v;
    }
    xs.sort();
    let mut header = vec![chart.x.clone().unwrap_or_default()];
    header.extend(series.iter().cloned());
    let rows: Vec<Vec<String>> = xs
        .iter()
        .map(|xv| {
            let mut row = vec![xv.clone()];
            row.extend(series.iter().map(|name| {
                values
                    .get(&(xv.clone(), name.clone()))
                    .map(|v| fmt_number(*v))
                    .unwrap_or_default()
            }));
            row
        })
        .collect();
    let totals: Vec<String> = series
        .iter()
        .map(|name| {
            let t: f64 = values
                .iter()
                .filter(|((_, n), _)| n == name)
                .map(|(_, v)| v)
                .sum();
            format!("{name} {}", fmt_number(t))
        })
        .collect();
    format!(
        "{}Totals: {}",
        markdown_table(&header, &rows),
        totals.join(", ")
    )
}

/// A graph: each node's edges out, the busiest node first (then by name),
/// each target with its label, approximate when its certainty isn't
/// `exact`; then how many nodes and edges.
fn graph(run: &VizRun) -> String {
    let g = run.config.graph.clone().unwrap_or_default();
    let (Some(source), Some(target)) = (
        column(run, g.source.as_ref()),
        column(run, g.target.as_ref()),
    ) else {
        return table(run);
    };
    let [label, certainty, weight] =
        [&g.label, &g.certainty, &g.weight].map(|c| column(run, c.as_ref()));
    let text = |r: &[SqlCell], at: Option<usize>| {
        at.and_then(|i| r.get(i))
            .map(cell)
            .filter(|v| !v.is_empty())
    };
    // One edge per (source, target), as the picture draws it: the rows'
    // weights added up, approximate only when every row is.
    struct Edge {
        source: String,
        target: String,
        label: Option<String>,
        weight: f64,
        approximate: bool,
    }
    let mut edges: Vec<Edge> = Vec::new();
    let mut nodes = std::collections::BTreeSet::new();
    for r in &run.result.rows {
        let (Some(s), Some(t)) = (text(r, Some(source)), text(r, Some(target))) else {
            continue;
        };
        nodes.insert(s.clone());
        nodes.insert(t.clone());
        let w = weight
            .and_then(|i| r.get(i))
            .and_then(number)
            .unwrap_or(1.0);
        let approximate = certainty.is_some() && text(r, certainty).as_deref() != Some("exact");
        match edges.iter_mut().find(|e| e.source == s && e.target == t) {
            Some(e) => {
                e.weight += w;
                e.approximate &= approximate;
            }
            None => edges.push(Edge {
                source: s,
                target: t,
                label: text(r, label),
                weight: w,
                approximate,
            }),
        }
    }
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for e in &edges {
        let mut to = e.target.clone();
        if let Some(l) = &e.label {
            to.push_str(&format!(" ({l})"));
        } else if weight.is_some() {
            to.push_str(&format!(" (×{})", fmt_number(e.weight)));
        }
        if e.approximate {
            to.push_str(" (approximate)");
        }
        match out.iter_mut().find(|(n, _)| *n == e.source) {
            Some((_, list)) => list.push(to),
            None => out.push((e.source.clone(), vec![to])),
        }
    }
    out.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
    let lines: Vec<String> = out
        .into_iter()
        .map(|(n, to)| format!("- **{n}** → {}", to.join(", ")))
        .collect();
    format!(
        "{}\n\n{} nodes, {} edges.",
        capped_lines(lines),
        nodes.len(),
        edges.len()
    )
}

/// A matrix: one line per row, its filled cells in column order. The same
/// aggregation and limit as the view (`matrix.ts`): a repeated cell adds up,
/// at most [`MATRIX_LIMIT`] rows and columns with the largest totals stay,
/// and what was left out is said.
fn matrix(run: &VizRun) -> String {
    let m = run.config.matrix.clone().unwrap_or_default();
    let (Some(row), Some(col), Some(value)) = (
        column(run, m.row.as_ref()),
        column(run, m.column.as_ref()),
        column(run, m.value.as_ref()),
    ) else {
        return table(run);
    };
    let label = column(run, m.label.as_ref());
    let text = |r: &[SqlCell], at: usize| Some(cell(r.get(at)?)).filter(|v| !v.is_empty());
    // Each key's place in the order first seen, one sequence for both axes.
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut seen_at = |k: &str| {
        let n = seen.len();
        *seen.entry(k.to_string()).or_insert(n)
    };
    // (row, column) -> (sum of numbers, text, label)
    let mut cells: MatrixCells = std::collections::HashMap::new();
    let mut rows: Vec<String> = Vec::new();
    let mut cols: Vec<String> = Vec::new();
    for r in &run.result.rows {
        let (Some(rk), Some(ck)) = (text(r, row), text(r, col)) else {
            continue;
        };
        seen_at(&rk);
        seen_at(&ck);
        if !rows.contains(&rk) {
            rows.push(rk.clone());
        }
        if !cols.contains(&ck) {
            cols.push(ck.clone());
        }
        let v = r.get(value).cloned().unwrap_or(SqlCell::Null(()));
        let entry = cells.entry((rk, ck)).or_insert((None, String::new(), None));
        // A NULL (or empty text) never overwrites a value.
        match number(&v) {
            Some(n) => entry.0 = Some(entry.0.unwrap_or(0.0) + n),
            None if !cell(&v).is_empty() => entry.1 = cell(&v),
            None => {}
        }
        if let Some(l) = label.and_then(|i| text(r, i)) {
            entry.2 = Some(l);
        }
    }
    // A cell with nothing but NULLs is not a cell: not drawn, not weighed.
    // Its row and column stay.
    cells.retain(|_, (n, t, _)| n.is_some() || !t.is_empty());
    let weight = |c: &(Option<f64>, String, Option<String>)| c.0.unwrap_or(1.0);
    let totals = |keys: &[String], of: &dyn Fn(&str, &str) -> Option<f64>, others: &[String]| {
        keys.iter()
            .map(|k| others.iter().filter_map(|o| of(k, o)).sum::<f64>())
            .collect::<Vec<f64>>()
    };
    let by_row = |r: &str, c: &str| cells.get(&(r.to_string(), c.to_string())).map(weight);
    let by_col = |c: &str, r: &str| cells.get(&(r.to_string(), c.to_string())).map(weight);
    let keep = |keys: Vec<String>, totals: Vec<f64>| {
        let mut idx: Vec<usize> = (0..keys.len()).collect();
        // Largest first; a tie keeps the one seen first.
        idx.sort_by(|a, b| totals[*b].total_cmp(&totals[*a]).then(a.cmp(b)));
        let left = idx.len().saturating_sub(MATRIX_LIMIT);
        idx.truncate(MATRIX_LIMIT);
        let mut kept: Vec<String> = idx.into_iter().map(|i| keys[i].clone()).collect();
        kept.sort_by_key(|k| seen[k]);
        (kept, left)
    };
    let square = m.square;
    let (rows, left_rows, cols, left_cols) = if square {
        // One set of keys on both axes: every row and column key, in first-seen
        // order, each weighed by what it has as a row and as a column.
        let mut keys: Vec<String> = rows.iter().chain(cols.iter()).cloned().collect();
        keys.sort_by_key(|k| seen[k]);
        keys.dedup();
        let weights = totals(&keys, &by_row, &keys)
            .into_iter()
            .zip(totals(&keys, &by_col, &keys))
            .map(|(a, b)| a + b)
            .collect();
        let (kept, left) = keep(keys, weights);
        (kept.clone(), left, kept, left)
    } else {
        let row_totals = totals(&rows, &by_row, &cols);
        let col_totals = totals(&cols, &by_col, &rows);
        let (rows, left_rows) = keep(rows, row_totals);
        let (cols, left_cols) = keep(cols, col_totals);
        (rows, left_rows, cols, left_cols)
    };
    let lines: Vec<String> = rows
        .iter()
        .map(|r| {
            let filled: Vec<String> = cols
                .iter()
                .filter_map(|c| {
                    let (n, t, l) = cells.get(&(r.clone(), c.clone()))?;
                    let shown = l
                        .clone()
                        .unwrap_or_else(|| n.map(fmt_number).unwrap_or_else(|| t.clone()));
                    Some(format!("{c}: {shown}"))
                })
                .collect();
            if square && filled.is_empty() {
                format!("- **{r}** → (none)")
            } else {
                format!("- **{r}** → {}", filled.join(", "))
            }
        })
        .collect();
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    let mut out = format!(
        "{}\n\n{} × {}{}.",
        capped_lines(lines),
        plural(rows.len(), "row"),
        plural(cols.len(), "column"),
        if square {
            " (the same keys on both axes)"
        } else {
            ""
        }
    );
    let left: Vec<String> = [(left_rows, "row"), (left_cols, "column")]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, w)| plural(n, w))
        .collect();
    if square && left_rows > 0 {
        out.push_str(&format!(
            "\nLeft out (the {MATRIX_LIMIT} keys with the largest totals are drawn on both axes): {}. Aggregate in SQL (GROUP BY) to fit.",
            plural(left_rows, "key")
        ));
    } else if !left.is_empty() {
        out.push_str(&format!(
            "\nLeft out (the {MATRIX_LIMIT} rows and {MATRIX_LIMIT} columns with the largest totals are drawn): {}. Aggregate in SQL (GROUP BY) to fit.",
            left.join(" and ")
        ));
    }
    out
}

/// A matrix's cells by (row, column): the numbers added up, the text, the label.
type MatrixCells =
    std::collections::HashMap<(String, String), (Option<f64>, String, Option<String>)>;

/// The most rows, and the most columns, a matrix draws.
const MATRIX_LIMIT: usize = 40;

/// A pager: which page this is of how many, and how many rows in all
/// (`Page 2 of 9 (172 rows)`); nothing for one page.
fn pager(run: &VizRun) -> String {
    let Some(p) = run.config.pager.as_ref() else {
        return String::new();
    };
    let total = column(run, p.total.as_ref())
        .and_then(|i| run.result.rows.first().and_then(|r| r.get(i)))
        .and_then(|c| cell(c).parse::<i64>().ok())
        .unwrap_or(0);
    let param = run.config.params.iter().find(|q| q.name == p.param);
    let size = i64::from(
        param
            .and_then(|q| q.size)
            .unwrap_or(crate::pages::spec::DEFAULT_PAGE_SIZE),
    );
    let pages = (total + size - 1) / size;
    if pages <= 1 {
        return String::new();
    }
    let at = run
        .params
        .get(&p.param)
        .and_then(|v| param.and_then(|q| q.take(v).ok()))
        .and_then(|v| match v {
            SqlCell::Int(n) => Some(n),
            _ => None,
        })
        .unwrap_or(1)
        .min(pages);
    format!(
        "Page {at} of {pages} ({total} rows); `{}` sets the page.",
        p.param
    )
}

/// A walkthrough: each step in order, its title, where its anchor is now
/// and whether that changed since the step was written, then its text.
fn walkthrough(run: &VizRun) -> String {
    let w = run.config.walkthrough.clone().unwrap_or_default();
    let Some(title) = column(run, w.title.as_ref()) else {
        return table(run);
    };
    let body = column(run, w.body.as_ref());
    let named = |name: &str| run.result.columns.iter().position(|c| c == name);
    let [path, from, to, state] =
        ["anchor_path", "anchor_from", "anchor_to", "anchor_state"].map(named);
    let text = |r: &[SqlCell], at: Option<usize>| {
        at.and_then(|i| r.get(i))
            .map(cell)
            .filter(|v| !v.is_empty())
    };
    let mut out = Vec::new();
    for (i, r) in run.result.rows.iter().enumerate() {
        let mut line = format!(
            "{}. **{}**",
            i + 1,
            text(r, Some(title)).unwrap_or_default()
        );
        match (text(r, state).as_deref(), text(r, path)) {
            (Some("missing"), _) => line.push_str(" — (its code isn't in this stream)"),
            (Some("invalid"), _) => line.push_str(" — (its anchor isn't a symbol or a file range)"),
            (state, Some(p)) => {
                line.push_str(&format!(" — {p}"));
                if let (Some(a), Some(b)) = (text(r, from), text(r, to)) {
                    line.push_str(&format!(":{a}-{b}"));
                }
                match state {
                    Some("changed") => line.push_str(" (changed since it was written)"),
                    Some("pin_gone") => {
                        line.push_str(" (the version it was written against is gone)")
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        out.push(line);
        if let Some(b) = text(r, body) {
            out.extend(b.lines().map(|l| format!("   {l}")));
        }
    }
    out.join("\n")
}

/// A node of a `hierarchy` as the text reads it.
struct HNode {
    label: String,
    own: f64,
    color: Option<SqlCell>,
    children: Vec<usize>,
}

/// The rows of a `treemap` or `flame` as a tree: nodes, their roots. Over
/// paths every folder is a node; over ids a parent missing from the
/// result (or in a cycle) leaves its child a root.
fn hierarchy_nodes(run: &VizRun) -> Option<(Vec<HNode>, Vec<usize>)> {
    let h = run.config.hierarchy.clone().unwrap_or_default();
    let size = column(run, h.size.as_ref())?;
    let [path, id, parent, label, color] =
        [&h.path, &h.id, &h.parent, &h.label, &h.color].map(|c| column(run, c.as_ref()));
    let mut nodes: Vec<HNode> = Vec::new();
    let mut roots = Vec::new();
    let text = |r: &[SqlCell], at: Option<usize>| {
        at.and_then(|i| r.get(i))
            .map(cell)
            .filter(|v| !v.is_empty())
    };
    if let Some(path) = path {
        let mut by_path: std::collections::HashMap<String, usize> = Default::default();
        for r in &run.result.rows {
            let Some(p) = text(r, Some(path)) else {
                continue;
            };
            let parts: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();
            let mut up: Option<usize> = None;
            for depth in 0..parts.len() {
                let key = parts[..=depth].join("/");
                let at = match by_path.get(&key) {
                    Some(at) => *at,
                    None => {
                        nodes.push(HNode {
                            label: parts[depth].to_string(),
                            own: 0.0,
                            color: None,
                            children: Vec::new(),
                        });
                        let at = nodes.len() - 1;
                        by_path.insert(key, at);
                        match up {
                            Some(u) => nodes[u].children.push(at),
                            None => roots.push(at),
                        }
                        at
                    }
                };
                up = Some(at);
            }
            if let Some(leaf) = up {
                nodes[leaf].own += r.get(size).and_then(number).unwrap_or(0.0).max(0.0);
                if let Some(l) = text(r, label) {
                    nodes[leaf].label = l;
                }
                nodes[leaf].color = color.and_then(|c| r.get(c)).cloned();
            }
        }
    } else {
        let id = id?;
        let mut by_id: std::collections::HashMap<String, usize> = Default::default();
        let mut ups = Vec::new();
        for r in &run.result.rows {
            let Some(key) = text(r, Some(id)) else {
                continue;
            };
            nodes.push(HNode {
                label: text(r, label).unwrap_or_else(|| key.clone()),
                own: r.get(size).and_then(number).unwrap_or(0.0).max(0.0),
                color: color.and_then(|c| r.get(c)).cloned(),
                children: Vec::new(),
            });
            by_id.insert(key, nodes.len() - 1);
            ups.push(text(r, parent));
        }
        for (at, up) in ups.into_iter().enumerate() {
            match up.and_then(|u| by_id.get(&u).copied()).filter(|u| *u != at) {
                Some(u) if !reaches(&nodes, at, u) => nodes[u].children.push(at),
                _ => roots.push(at),
            }
        }
    }
    Some((nodes, roots))
}

/// Whether `to` is `from` or under it: adding `from` under `to` would loop.
fn reaches(nodes: &[HNode], from: usize, to: usize) -> bool {
    from == to || nodes[from].children.iter().any(|c| reaches(nodes, *c, to))
}

/// A node's size: the larger of its own and its children's sum.
fn hnode_size(nodes: &[HNode], at: usize) -> f64 {
    let kids: f64 = nodes[at]
        .children
        .iter()
        .map(|c| hnode_size(nodes, *c))
        .sum();
    nodes[at].own.max(kids)
}

/// A treemap or flame graph: each node, largest first under its parent,
/// with its size and share of the whole and a leaf's colour value; at most
/// `MAX_ROWS` lines, ten children a node.
fn hierarchy(run: &VizRun) -> String {
    let Some((nodes, roots)) = hierarchy_nodes(run) else {
        return table(run);
    };
    let color = run.config.hierarchy.as_ref().and_then(|h| h.color.clone());
    let total: f64 = roots.iter().map(|r| hnode_size(&nodes, *r)).sum();
    let mut lines = Vec::new();
    // Up to `budget` lines for the nodes `at` and what is under them:
    // each node shown takes a line, the rest is shared among their
    // subtrees (the larger first), and what doesn't fit is counted.
    #[allow(clippy::too_many_arguments)]
    fn walk(
        nodes: &[HNode],
        mut at: Vec<usize>,
        depth: usize,
        budget: usize,
        total: f64,
        color: &Option<String>,
        lines: &mut Vec<String>,
    ) {
        at.retain(|n| hnode_size(nodes, *n) > 0.0);
        at.sort_by(|a, b| {
            hnode_size(nodes, *b)
                .partial_cmp(&hnode_size(nodes, *a))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        if budget == 0 || at.is_empty() {
            return;
        }
        let fits = at.len().min(10).min(budget);
        // A "more" line takes one of the shown lines when some don't fit.
        let shown = if at.len() > fits {
            fits.saturating_sub(1).max(1)
        } else {
            fits
        };
        let more = at.len() - shown;
        let mut rest = budget - shown - usize::from(more > 0 && budget > shown);
        for (i, n) in at.iter().take(shown).enumerate() {
            let node = &nodes[*n];
            let size = hnode_size(nodes, *n);
            let share = if total > 0.0 {
                size / total * 100.0
            } else {
                0.0
            };
            let mut line = format!(
                "{}- {} — {} ({:.0}%)",
                "  ".repeat(depth),
                node.label,
                fmt_number(size),
                share
            );
            if let (Some(name), Some(v), true) = (color, &node.color, node.children.is_empty()) {
                line.push_str(&format!(", {name} {}", cell(v)));
            }
            lines.push(line);
            // This node's share of what is left, rounded up for the larger.
            let left = shown - i;
            let mine = rest.div_ceil(left);
            let before = lines.len();
            walk(
                nodes,
                node.children.clone(),
                depth + 1,
                mine,
                total,
                color,
                lines,
            );
            rest -= lines.len() - before;
        }
        if more > 0 && budget > shown {
            lines.push(format!("{}- ({more} more)", "  ".repeat(depth)));
        }
    }
    walk(&nodes, roots, 0, MAX_ROWS, total, &color, &mut lines);
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::spec::{VizChart, VizConfig};
    use oxplow_db::SqlQueryResult;

    /// A small value keeps its digits; only float noise goes.
    #[test]
    fn a_small_number_keeps_its_digits_and_float_noise_goes() {
        assert_eq!(fmt_number(0.0042), "0.0042");
        assert_eq!(fmt_number(0.1 + 0.2), "0.3");
        assert_eq!(fmt_number(2.5), "2.5");
        assert_eq!(fmt_number(12000.0), "12000");
        assert_eq!(fmt_number(-0.000_000_000_000_1), "0");
    }

    /// A markdown viz reads as its `text` column, not its first.
    #[test]
    fn a_markdown_viz_reads_as_its_text_column() {
        let mut r = run(
            Viz::Markdown,
            None,
            &["slug", "body"],
            vec![vec![t("a"), t("# Hello")]],
        );
        r.config.markdown = Some(crate::pages::spec::VizMarkdown {
            text: Some("body".into()),
            base: None,
        });
        let out = render(&r, &Resolved::default());
        assert!(out.contains("# Hello") && !out.contains("\na\n"), "{out}");
    }

    /// Spans read as their lanes, each span under its parent with its
    /// start and how long it took; one with no end is a moment, and rows
    /// with no start are counted, not dropped silently.
    #[test]
    fn spans_read_as_lanes_of_nested_spans_with_durations() {
        let mut r = run(
            Viz::Spans,
            None,
            &["id", "up", "lane", "s", "e", "l"],
            vec![
                vec![
                    t("t1"),
                    SqlCell::Null(()),
                    t("agent"),
                    t("2026-11-01T10:00:00Z"),
                    t("2026-11-01T10:02:30Z"),
                    t("turn 1"),
                ],
                vec![
                    t("c1"),
                    t("t1"),
                    t("agent"),
                    t("2026-11-01T10:00:05Z"),
                    t("2026-11-01T10:00:07Z"),
                    t("Read"),
                ],
                vec![
                    t("x1"),
                    SqlCell::Null(()),
                    t("tests"),
                    t("2026-11-01T10:01:00Z"),
                    SqlCell::Null(()),
                    t("cargo test"),
                ],
                vec![
                    t("z"),
                    SqlCell::Null(()),
                    t("agent"),
                    SqlCell::Null(()),
                    SqlCell::Null(()),
                    t("lost"),
                ],
            ],
        );
        r.config.spans = Some(crate::pages::spec::VizSpans {
            id: Some("id".into()),
            parent: Some("up".into()),
            lane: Some("lane".into()),
            start: Some("s".into()),
            end: Some("e".into()),
            label: Some("l".into()),
            ..Default::default()
        });
        let out = render(&r, &Resolved::default());
        let expected = "**agent**\n- turn 1 — 2026-11-01T10:00:00Z, 2m 30s\n  - Read — 2026-11-01T10:00:05Z, 2s\n**tests**\n- cargo test — at 2026-11-01T10:01:00Z\n\n1 row has no start and isn't drawn.";
        assert_eq!(out, expected);
    }

    fn spans_run(rows: Vec<Vec<SqlCell>>) -> VizRun {
        let mut r = run(Viz::Spans, None, &["id", "up", "lane", "s", "e", "l"], rows);
        r.config.spans = Some(crate::pages::spec::VizSpans {
            id: Some("id".into()),
            parent: Some("up".into()),
            lane: Some("lane".into()),
            start: Some("s".into()),
            end: Some("e".into()),
            label: Some("l".into()),
            ..Default::default()
        });
        r
    }

    /// SQLite's own time (no zone) is UTC, as the desktop reads it; an end
    /// before the start is a moment; spans in a parent cycle still show.
    #[test]
    fn spans_read_sqlite_times_moments_and_cycles() {
        let null = || SqlCell::Null(());
        let r = spans_run(vec![
            vec![
                t("a"),
                null(),
                t("x"),
                t("2026-11-01 10:00:00"),
                t("2026-11-01 10:00:03"),
                t("plain"),
            ],
            vec![
                t("b"),
                null(),
                t("x"),
                t("2026-11-01T10:00:05Z"),
                t("2026-11-01T10:00:01Z"),
                t("backwards"),
            ],
            vec![
                t("c"),
                t("d"),
                t("x"),
                t("2026-11-01T10:00:06Z"),
                null(),
                t("loop one"),
            ],
            vec![
                t("d"),
                t("c"),
                t("x"),
                t("2026-11-01T10:00:07Z"),
                null(),
                t("loop two"),
            ],
        ]);
        let out = render(&r, &Resolved::default());
        assert!(out.contains("- plain — 2026-11-01 10:00:00, 3s"), "{out}");
        assert!(
            out.contains("- backwards — at 2026-11-01T10:00:05Z"),
            "{out}"
        );
        assert!(
            out.contains("loop one") && out.contains("loop two"),
            "{out}"
        );
    }

    /// Over the line budget each lane keeps a share: a late lane is never
    /// crowded out, and a lane cut short says how many it left out.
    #[test]
    fn spans_text_gives_each_lane_a_share() {
        let mut rows = vec![vec![
            t("t"),
            SqlCell::Null(()),
            t("agent"),
            t("2026-11-01T10:00:00Z"),
            t("2026-11-01T11:00:00Z"),
            t("turn"),
        ]];
        for i in 0..80 {
            rows.push(vec![
                t(&format!("c{i}")),
                t("t"),
                t("agent"),
                t(&format!("2026-11-01T10:{:02}:00Z", i % 60)),
                SqlCell::Null(()),
                t(&format!("call {i}")),
            ]);
        }
        rows.push(vec![
            t("x"),
            SqlCell::Null(()),
            t("tests"),
            t("2026-11-01T10:59:00Z"),
            t("2026-11-01T10:59:30Z"),
            t("cargo test"),
        ]);
        let out = render(&spans_run(rows), &Resolved::default());
        assert!(out.contains("**tests**\n- cargo test"), "{out}");
        assert!(out.contains("- turn"), "{out}");
        assert!(out.contains("more in this lane"), "{out}");
    }

    fn run(viz: Viz, chart: Option<VizChart>, columns: &[&str], rows: Vec<Vec<SqlCell>>) -> VizRun {
        VizRun {
            config: VizConfig {
                id: "t/l".into(),
                extension: "t".into(),
                slug: "l".into(),
                title: "VizConfig".into(),
                viz,
                params: Vec::new(),
                columns: Vec::new(),
                empty: None,
                hide_header: false,
                fold: false,
                chart,
                tree: None,
                timeline: None,
                spans: None,
                hierarchy: None,
                walkthrough: None,
                pager: None,
                graph: None,
                matrix: None,
                steps: None,
                sections: None,
                hunks: None,
                code: None,
                media: None,
                diff: None,
                editor: None,
                embed: None,
                terminal: None,
                markdown: None,
                settings: None,
                form: None,
                custom: None,
                group: None,
                emphasis: None,
                reveal: None,
                single_line: false,
                chartable: false,
                depth: None,
                edge: None,
                fills: false,
                sizing: None,
                actions: Vec::new(),
                origin: Default::default(),
                lead: None,
                lead_format: None,
            },
            params: BTreeMap::new(),
            result: SqlQueryResult {
                columns: columns.iter().map(|c| c.to_string()).collect(),
                rows,
                truncated: false,
                reads: oxplow_db::Reads::default(),
                freshness: Vec::new(),
                generation: None,
                coverage: Vec::new(),
                notes: Vec::new(),
            },
        }
    }

    fn t(s: &str) -> SqlCell {
        SqlCell::Text(s.into())
    }

    fn chart(x: &str, y: &str, series: Option<&str>) -> Option<VizChart> {
        Some(VizChart {
            x: Some(x.into()),
            y: Some(y.into()),
            series: series.map(str::to_string),
            ..VizChart::default()
        })
    }

    /// What a loader says its rows leave out reads under them, a line each.
    #[test]
    fn a_result_note_reads_under_the_rows() {
        let mut r = run(Viz::Table, None, &["n"], vec![vec![SqlCell::Int(1)]]);
        r.result.notes = vec!["big.rs is over 2 MiB: not searched".into()];
        assert_eq!(
            render(&r, &Resolved::default()),
            "| n |\n| --- |\n| 1 |\n\n(big.rs is over 2 MiB: not searched)"
        );
    }

    /// A bar chart reads as its labels and values, with the total.
    #[test]
    fn a_bar_viz_is_a_series_table_with_its_total() {
        let r = run(
            Viz::Bar,
            chart("day", "n", None),
            &["day", "n"],
            vec![
                vec![t("mon"), SqlCell::Int(3)],
                vec![t("tue"), SqlCell::Int(4)],
            ],
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "| day | n |\n| --- | --- |\n| mon | 3 |\n| tue | 4 |\nTotal: 7"
        );
    }

    /// Lines pivot to one column per series, each with its total.
    #[test]
    fn a_line_viz_has_a_column_per_series() {
        let r = run(
            Viz::Line,
            chart("day", "n", Some("who")),
            &["day", "n", "who"],
            vec![
                vec![t("2026-09-02"), SqlCell::Int(1), t("a")],
                vec![t("2026-09-01"), SqlCell::Int(2), t("a")],
                vec![t("2026-09-01"), SqlCell::Real(0.5), t("b")],
            ],
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "| day | a | b |\n| --- | --- | --- |\n| 2026-09-01 | 2 | 0.5 |\n| 2026-09-02 | 1 |  |\nTotals: a 3, b 0.5"
        );
    }

    fn hierarchy_run(
        viz: Viz,
        h: crate::pages::spec::VizHierarchy,
        columns: &[&str],
        rows: Vec<Vec<SqlCell>>,
    ) -> VizRun {
        let mut r = run(viz, None, columns, rows);
        r.config.hierarchy = Some(h);
        r
    }

    /// A treemap over paths reads as its folders, largest first, each
    /// with its size and share of the whole, its colour value beside it.
    #[test]
    fn a_treemap_over_paths_is_a_tree_of_sizes_and_shares() {
        let r = hierarchy_run(
            Viz::Treemap,
            crate::pages::spec::VizHierarchy {
                path: Some("path".into()),
                size: Some("lines".into()),
                color: Some("churn".into()),
                ..Default::default()
            },
            &["path", "lines", "churn"],
            vec![
                vec![t("docs/x.md"), SqlCell::Int(5), SqlCell::Int(1)],
                vec![t("src/a.rs"), SqlCell::Int(30), SqlCell::Int(9)],
                vec![t("src/b.rs"), SqlCell::Int(10), SqlCell::Int(0)],
                vec![t("src/c.rs"), SqlCell::Int(0), SqlCell::Int(0)],
            ],
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "- src — 40 (89%)\n  - a.rs — 30 (67%), churn 9\n  - b.rs — 10 (22%), churn 0\n- docs — 5 (11%)\n  - x.md — 5 (11%), churn 1"
        );
    }

    /// A graph reads as each node's edges out, the busiest first, with an
    /// approximate edge marked and the label beside it.
    #[test]
    fn a_graph_reads_as_each_nodes_edges_out() {
        let mut r = run(
            Viz::Graph,
            None,
            &["s", "t", "l", "c"],
            vec![
                vec![t("app"), t("db"), t("3 uses"), t("exact")],
                vec![t("app"), t("domain"), SqlCell::Null(()), t("exact")],
                vec![t("db"), t("domain"), SqlCell::Null(()), t("name")],
            ],
        );
        r.config.graph = Some(crate::pages::spec::VizGraph {
            source: Some("s".into()),
            target: Some("t".into()),
            label: Some("l".into()),
            certainty: Some("c".into()),
            ..Default::default()
        });
        assert_eq!(
            render(&r, &Resolved::default()),
            "- **app** → db (3 uses), domain\n- **db** → domain (approximate)\n\n3 nodes, 3 edges."
        );
    }

    fn matrix_run(rows: Vec<Vec<SqlCell>>, label: bool) -> VizRun {
        let mut r = run(Viz::Matrix, None, &["r", "c", "v", "l"], rows);
        r.config.matrix = Some(crate::pages::spec::VizMatrix {
            row: Some("r".into()),
            column: Some("c".into()),
            value: Some("v".into()),
            label: label.then(|| "l".into()),
            square: false,
        });
        r
    }

    fn square_run(rows: Vec<Vec<SqlCell>>) -> VizRun {
        let mut r = matrix_run(rows, false);
        r.config.matrix.as_mut().unwrap().square = true;
        r
    }

    /// A square matrix has the same keys on both axes, in first-seen order
    /// over both (a key only a column has is a row too), and says so.
    #[test]
    fn a_square_matrix_shares_its_axes() {
        let n = || SqlCell::Null(());
        let r = square_run(vec![
            vec![t("app"), t("db"), SqlCell::Int(3), n()],
            vec![t("db"), t("db"), SqlCell::Int(1), n()],
        ]);
        assert_eq!(
            render(&r, &Resolved::default()),
            "- **app** → db: 3\n- **db** → db: 1\n\n2 rows × 2 columns (the same keys on both axes)."
        );
    }

    /// Past 40 keys the limit counts the union, by each key's total as a
    /// row and as a column; the text says what was left out.
    #[test]
    fn a_square_matrix_limits_the_union_of_its_keys() {
        let n = || SqlCell::Null(());
        // 41 keys: k1..k40 each point at k41 with weight i; k1 has the least.
        let rows = (1..=40)
            .map(|i| vec![t(&format!("k{i}")), t("k41"), SqlCell::Int(i), n()])
            .collect();
        let out = render(&square_run(rows), &Resolved::default());
        assert!(!out.contains("**k1**"), "{out}");
        assert!(out.contains("- **k41** →"), "{out}");
        assert!(
            out.contains("40 rows × 40 columns (the same keys on both axes)."),
            "{out}"
        );
        assert!(
            out.contains(
                "Left out (the 40 keys with the largest totals are drawn on both axes): 1 key."
            ),
            "{out}"
        );
    }

    /// A matrix reads as one line per row: its filled cells in column
    /// order. A repeated (row, column) adds up; a key that is a row and a
    /// column is ordered by the one first-seen sequence of both axes.
    #[test]
    fn a_matrix_reads_as_each_rows_cells() {
        let r = matrix_run(
            vec![
                vec![t("app"), t("db"), SqlCell::Int(3), SqlCell::Null(())],
                vec![t("app"), t("domain"), SqlCell::Int(1), SqlCell::Null(())],
                vec![t("db"), t("domain"), SqlCell::Int(2), SqlCell::Null(())],
                vec![t("app"), t("db"), SqlCell::Int(4), SqlCell::Null(())],
            ],
            false,
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "- **app** → db: 7, domain: 1\n- **db** → domain: 2\n\n2 rows × 2 columns."
        );
    }

    /// A text value reads as itself; a label replaces the value.
    #[test]
    fn a_matrix_cell_reads_as_its_label_or_its_text() {
        let text = matrix_run(
            vec![vec![t("t1"), t("run1"), t("pass"), SqlCell::Null(())]],
            false,
        );
        assert_eq!(
            render(&text, &Resolved::default()),
            "- **t1** → run1: pass\n\n1 row × 1 column."
        );
        let labelled = matrix_run(
            vec![vec![t("a"), t("b"), SqlCell::Int(7), t("7 calls")]],
            true,
        );
        assert_eq!(
            render(&labelled, &Resolved::default()),
            "- **a** → b: 7 calls\n\n1 row × 1 column."
        );
    }

    /// A NULL never overwrites a value; a cell with only NULLs is no cell;
    /// a number is a finite decimal (text trimmed): `nan`, `inf`, `0x10` are
    /// text; a float's sum reads rounded as the view reads it. The view
    /// (`matrix.ts`) follows the same rules.
    #[test]
    fn a_matrix_cell_ignores_nulls_and_reads_numbers_as_the_view_does() {
        let null = || SqlCell::Null(());
        let r = matrix_run(
            vec![
                vec![t("a"), t("x"), t("pass"), null()],
                vec![t("a"), t("x"), null(), null()],
                vec![t("a"), t("y"), null(), null()],
                vec![t("b"), t("x"), t(" 2.5 "), null()],
                vec![t("b"), t("x"), t("1e1"), null()],
                vec![t("c"), t("x"), t("nan"), null()],
                vec![t("d"), t("x"), t("inf"), null()],
                vec![t("e"), t("x"), t("0x10"), null()],
                vec![t("f"), t("x"), SqlCell::Real(0.1), null()],
                vec![t("f"), t("x"), SqlCell::Real(0.2), null()],
            ],
            false,
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "- **a** → x: pass\n- **b** → x: 12.5\n- **c** → x: nan\n- **d** → x: inf\n- **e** → x: 0x10\n- **f** → x: 0.3\n\n6 rows × 2 columns."
        );
    }

    /// Past 40 rows or 40 columns the ones with the largest totals stay,
    /// in first-seen order, and the text says what was left out and tells
    /// the author to aggregate in SQL.
    #[test]
    fn a_matrix_keeps_its_largest_rows_and_columns_and_says_what_it_left_out() {
        let rows = (1..=41)
            .map(|i| {
                vec![
                    t(&format!("r{i}")),
                    t("c"),
                    SqlCell::Int(i),
                    SqlCell::Null(()),
                ]
            })
            .collect();
        let out = render(&matrix_run(rows, false), &Resolved::default());
        assert!(out.contains("- **r2** → c: 2"), "{out}");
        assert!(!out.contains("**r1**"), "{out}");
        assert!(out.contains("- **r41** → c: 41"), "{out}");
        assert!(
            out.ends_with(
                "40 rows × 1 column.\nLeft out (the 40 rows and 40 columns with the largest totals are drawn): 1 row. Aggregate in SQL (GROUP BY) to fit."
            ),
            "{out}"
        );
    }

    /// A walkthrough reads as its steps in order: each one's title, where
    /// it points now and whether that changed since it was written, and its
    /// text.
    #[test]
    fn a_walkthrough_reads_as_its_steps_with_their_anchors() {
        let null = || SqlCell::Null(());
        let mut r = run(
            Viz::Walkthrough,
            None,
            &[
                "t",
                "b",
                "anchor_path",
                "anchor_from",
                "anchor_to",
                "anchor_state",
            ],
            vec![
                vec![
                    t("Enter the bus"),
                    t("It starts here."),
                    t("src/bus.rs"),
                    SqlCell::Int(10),
                    SqlCell::Int(20),
                    t("current"),
                ],
                vec![
                    t("Validate"),
                    t("Then it checks."),
                    t("src/bus.rs"),
                    SqlCell::Int(30),
                    SqlCell::Int(42),
                    t("changed"),
                ],
                vec![t("Gone"), null(), null(), null(), null(), t("missing")],
                vec![t("Plain"), t("No anchor."), null(), null(), null(), null()],
            ],
        );
        r.config.walkthrough = Some(crate::pages::spec::VizWalkthrough {
            title: Some("t".into()),
            body: Some("b".into()),
            ..Default::default()
        });
        assert_eq!(
            render(&r, &Resolved::default()),
            "1. **Enter the bus** — src/bus.rs:10-20\n   It starts here.\n2. **Validate** — src/bus.rs:30-42 (changed since it was written)\n   Then it checks.\n3. **Gone** — (its code isn't in this stream)\n4. **Plain**\n   No anchor."
        );
    }

    /// A pager reads as which page of how many; one page reads as nothing.
    #[test]
    fn a_pager_reads_as_its_page_of_how_many() {
        let mut r = run(Viz::Pager, None, &["n"], vec![vec![SqlCell::Int(45)]]);
        r.config.pager = Some(crate::pages::spec::VizPager {
            param: "at".into(),
            total: Some("n".into()),
        });
        r.config.params = vec![crate::pages::spec::PageParam {
            name: "at".into(),
            kind: Some(crate::pages::spec::ParamType::Page),
            ..Default::default()
        }];
        r.params.insert("at".into(), t("2"));
        assert_eq!(
            render(&r, &Resolved::default()),
            "Page 2 of 3 (45 rows); `at` sets the page."
        );
        r.result.rows = vec![vec![SqlCell::Int(7)]];
        assert_eq!(render(&r, &Resolved::default()), "");
    }

    /// Over the line budget every top-level node still shows: the budget
    /// is shared down the tree, and what doesn't fit is counted.
    #[test]
    fn a_big_hierarchy_shares_its_lines_and_counts_what_it_left_out() {
        let mut rows = Vec::new();
        for i in 0..200 {
            rows.push(vec![
                t(&format!("crates/c{}/src/f{i}.rs", i % 4)),
                SqlCell::Int(100 + i),
            ]);
        }
        rows.push(vec![t("apps/a.ts"), SqlCell::Int(5)]);
        let r = hierarchy_run(
            Viz::Treemap,
            crate::pages::spec::VizHierarchy {
                path: Some("p".into()),
                size: Some("n".into()),
                ..Default::default()
            },
            &["p", "n"],
            rows,
        );
        let out = render(&r, &Resolved::default());
        assert!(out.contains("- apps — 5"), "{out}");
        assert!(out.contains("more)"), "{out}");
        assert!(out.lines().count() <= MAX_ROWS, "{}", out.lines().count());
    }

    /// A flame graph over ids reads the same way; a parent is the larger of
    /// its own size and its children's sum.
    #[test]
    fn a_flame_over_ids_takes_the_larger_of_own_and_children() {
        let r = hierarchy_run(
            Viz::Flame,
            crate::pages::spec::VizHierarchy {
                id: Some("id".into()),
                parent: Some("up".into()),
                label: Some("l".into()),
                size: Some("ms".into()),
                ..Default::default()
            },
            &["id", "up", "l", "ms"],
            vec![
                vec![t("t"), SqlCell::Null(()), t("turn"), SqlCell::Int(100)],
                vec![t("a"), t("t"), t("Read"), SqlCell::Int(30)],
                vec![t("b"), t("t"), t("Edit"), SqlCell::Int(20)],
                vec![t("u"), SqlCell::Null(()), t("turn 2"), SqlCell::Null(())],
                vec![t("c"), t("u"), t("Bash"), SqlCell::Int(50)],
            ],
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "- turn — 100 (67%)\n  - Read — 30 (20%)\n  - Edit — 20 (13%)\n- turn 2 — 50 (33%)\n  - Bash — 50 (33%)"
        );
    }

    /// A table stops at MAX_ROWS and says how many more; an empty result
    /// says the viz's `empty` text.
    #[test]
    fn a_table_is_capped_and_an_empty_one_says_so() {
        let rows = (0..60).map(|i| vec![SqlCell::Int(i)]).collect();
        let text = render(&run(Viz::Table, None, &["n"], rows), &Resolved::default());
        assert!(text.ends_with("(10 more rows)\n"), "{text}");
        assert!(text.contains("| 49 |") && !text.contains("| 50 |"));
        let mut empty = run(Viz::Table, None, &["n"], Vec::new());
        assert_eq!(render(&empty, &Resolved::default()), "No rows.");
        empty.config.empty = Some("Nothing waiting.".into());
        assert_eq!(render(&empty, &Resolved::default()), "Nothing waiting.");
    }

    fn with<F: FnOnce(&mut VizConfig)>(mut r: VizRun, f: F) -> VizRun {
        f(&mut r.config);
        r
    }

    /// A grouped list reads as a section per group, in the order
    /// each first appears, without the group, emphasis or depth columns.
    #[test]
    fn a_grouped_list_is_a_section_per_group() {
        let rows = vec![
            vec![t("Ready"), t("a"), SqlCell::Int(0)],
            vec![t("Done"), t("b"), SqlCell::Int(1)],
            vec![t("Ready"), t("c"), SqlCell::Int(0)],
        ];
        let r = with(run(Viz::List, None, &["bucket", "title", "d"], rows), |l| {
            l.group = Some(crate::pages::spec::VizGroup {
                by: "bucket".into(),
                link: None,
                values: Vec::new(),
                labels: Default::default(),
                compact: Default::default(),
                grown: Default::default(),
            });
            l.depth = Some("d".into());
        });
        assert_eq!(
            render(&r, &Resolved::default()),
            "### Ready\n\n| title |\n| --- |\n| a |\n| c |\n\n### Done\n\n| title |\n| --- |\n| b |\n"
        );
    }

    /// A board reads as its columns in `values` order, an empty one as
    /// none, then the rest as each first appears.
    #[test]
    fn a_board_reads_as_its_columns_in_order() {
        let rows = vec![vec![t("done"), t("a")], vec![t("later"), t("b")]];
        let r = with(run(Viz::Board, None, &["state", "title"], rows), |l| {
            l.group = Some(crate::pages::spec::VizGroup {
                by: "state".into(),
                link: None,
                values: vec!["todo".into(), "done".into()],
                labels: Default::default(),
                compact: Default::default(),
                grown: Default::default(),
            });
        });
        assert_eq!(
            render(&r, &Resolved::default()),
            "### todo\n\n(none)\n\n### done\n\n| title |\n| --- |\n| a |\n\n### later\n\n| title |\n| --- |\n| b |\n"
        );
    }

    /// A tree's `value` and `count` read beside the label, a long value by
    /// its first line, as the app draws them.
    #[test]
    fn a_tree_reads_its_values_and_counts() {
        let r = with(
            run(
                Viz::Tree,
                None,
                &["id", "parent", "name", "value", "count"],
                vec![
                    vec![
                        t("a"),
                        SqlCell::Null(()),
                        t("params"),
                        SqlCell::Null(()),
                        SqlCell::Int(2),
                    ],
                    vec![t("b"), t("a"), t("title"), t("Hello"), SqlCell::Null(())],
                    vec![
                        t("c"),
                        t("a"),
                        t("sql"),
                        t("SELECT 1\nFROM t"),
                        SqlCell::Null(()),
                    ],
                ],
            ),
            |l| {
                l.tree = Some(serde_json::from_value(serde_json::json!({
                    "id": "id", "parent": "parent", "label": "name", "value": "value", "count": "count"
                })).unwrap());
            },
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "- params (2)\n  - title: Hello\n  - sql: SELECT 1 …"
        );
    }

    /// A tree over paths reads as its folders, made from the paths, each
    /// name with its status letters; a chain of lone folders reads as one.
    #[test]
    fn a_path_tree_reads_as_folders_with_their_marks() {
        let r = with(
            run(
                Viz::Tree,
                None,
                &["path", "status"],
                vec![
                    vec![t("src/ui/a.rs"), t("modified")],
                    vec![t("src/new.rs"), t("added")],
                    vec![t(".agents/skills/x/.oxplow"), t("untracked")],
                    vec![t("README.md"), SqlCell::Null(())],
                ],
            ),
            |l| {
                l.tree = Some(crate::pages::spec::VizTree {
                    path: Some("path".into()),
                    status: Some("status".into()),
                    ..Default::default()
                })
            },
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "- .agents/skills/x/ U\n  - .oxplow U\n- src/ AM\n  - ui/ M\n    - a.rs M\n  - new.rs A\n- README.md"
        );
    }

    /// A lazy tree over paths is one level: each row's name from its path,
    /// a branch marked, its own status letter.
    #[test]
    fn a_lazy_path_tree_reads_one_level_by_name() {
        let mut r = with(
            run(
                Viz::Tree,
                None,
                &["path", "status", "is_dir"],
                vec![
                    vec![t("src/ui"), SqlCell::Null(()), SqlCell::Int(1)],
                    vec![t("src/a.rs"), t("modified"), SqlCell::Int(0)],
                ],
            ),
            |l| {
                l.tree = Some(crate::pages::spec::VizTree {
                    path: Some("path".into()),
                    status: Some("status".into()),
                    lazy: Some("folder".into()),
                    branch: Some("is_dir".into()),
                    ..Default::default()
                })
            },
        );
        r.params.insert("folder".into(), t("src"));
        assert_eq!(
            render(&r, &Resolved::default()),
            "- ▸ ui\n- a.rs M\n\nA ▸ row opens with `folder=<id>`: run the viz with it to read that level (this run: `folder=src`)."
        );
    }

    /// A tree nests each row under the row its parent names.
    #[test]
    fn a_tree_nests_rows_under_their_parents() {
        let r = with(
            run(
                Viz::Tree,
                None,
                &["id", "parent", "name"],
                vec![
                    vec![t("b"), t("a"), t("child")],
                    vec![t("a"), SqlCell::Null(()), t("root")],
                    vec![t("c"), t("b"), t("grandchild")],
                    vec![t("d"), t("gone"), t("orphan")],
                ],
            ),
            |l| {
                l.tree = Some(crate::pages::spec::VizTree {
                    id: Some("id".into()),
                    parent: Some("parent".into()),
                    label: Some("name".into()),
                    ..Default::default()
                })
            },
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "- root\n  - child\n    - grandchild\n- orphan"
        );
    }

    /// A lazy tree's run is one level: its branches (rows that open) are
    /// marked, and the agent is told how to read one.
    #[test]
    fn a_lazy_tree_reads_as_one_level_with_its_opening_hint() {
        let mut r = with(
            run(
                Viz::Tree,
                None,
                &["id", "parent", "name", "is_dir"],
                vec![
                    vec![t("src"), t(""), t("src"), SqlCell::Int(1)],
                    vec![t("a.rs"), t(""), t("a.rs"), SqlCell::Int(0)],
                ],
            ),
            |l| {
                l.tree = Some(crate::pages::spec::VizTree {
                    id: Some("id".into()),
                    parent: Some("parent".into()),
                    label: Some("name".into()),
                    lazy: Some("folder".into()),
                    branch: Some("is_dir".into()),
                    ..Default::default()
                })
            },
        );
        r.params.insert("folder".into(), t(""));
        assert_eq!(
            render(&r, &Resolved::default()),
            "- ▸ src\n- a.rs\n\nA ▸ row opens with `folder=<id>`: run the viz with it to read that level (this run: `folder=`)."
        );
    }

    /// A timeline lists its rows oldest first, with their refs.
    #[test]
    fn a_timeline_is_in_time_order() {
        let r = with(
            run(
                Viz::Timeline,
                None,
                &["at", "what", "uri"],
                vec![
                    vec![
                        t("2026-09-30T10:00"),
                        t("shipped"),
                        t("oxplow:oxplow/commit?sha=abc"),
                    ],
                    vec![t("2026-09-29T09:00"), t("started"), SqlCell::Null(())],
                ],
            ),
            |l| {
                l.timeline = Some(crate::pages::spec::VizTimeline {
                    at: Some("at".into()),
                    label: Some("what".into()),
                    uri_column: Some("uri".into()),
                })
            },
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "- 2026-09-29T09:00 — started\n- 2026-09-30T10:00 — shipped (oxplow:oxplow/commit?sha=abc)"
        );
    }

    /// A detail is its first row as label/value lines.
    #[test]
    fn a_detail_is_its_first_row() {
        let r = run(
            Viz::Detail,
            None,
            &["title", "state"],
            vec![vec![t("Fix it"), t("done")], vec![t("ignored"), t("x")]],
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "**title**: Fix it\n**state**: done"
        );
    }

    /// A table with `columns:` says which loader columns it leaves out, so
    /// an agent that edits one column does not lose the rest unseen.
    #[test]
    fn a_table_says_which_loader_columns_it_does_not_show() {
        let col = |key: &str| crate::pages::spec::PageColumn {
            key: key.into(),
            label: None,
            link: None,
            unit: None,
            icon: None,
            tone: None,
            badges: None,
            width: None,
            format: None,
            highlight: None,
            select: None,
            expand: None,
            when: None,
            parents: None,
        };
        let all = run(
            Viz::Table,
            None,
            &["title", "state", "owner"],
            vec![vec![t("a"), t("done"), t("me")]],
        );
        // No `columns:`: every column shows, nothing to say.
        assert!(!render(&all, &Resolved::default()).contains("not shown"));
        let some = with(all, |c| c.columns = vec![col("title")]);
        let out = render(&some, &Resolved::default());
        assert!(out.ends_with("(not shown: state, owner)"), "{out}");
        // The row-styling column is left out on purpose: not reported.
        let styled = with(some, |c| {
            c.columns = vec![col("title"), col("owner")];
            c.emphasis = Some("state".into());
        });
        assert!(!render(&styled, &Resolved::default()).contains("not shown"));
    }

    /// A fact whose column has a `when` is left out while that column of
    /// the row is falsy: a merge's second parent on a commit that isn't one.
    #[test]
    fn a_detail_leaves_out_a_fact_whose_when_column_is_falsy() {
        let col = |key: &str, when: Option<&str>| crate::pages::spec::PageColumn {
            key: key.into(),
            label: None,
            link: None,
            unit: None,
            icon: None,
            tone: None,
            badges: None,
            width: None,
            format: None,
            highlight: None,
            select: None,
            expand: None,
            when: when.map(str::to_string),
            parents: None,
        };
        let one = with(
            run(
                Viz::Detail,
                None,
                &["parent", "merged"],
                vec![vec![t("abc"), SqlCell::Null(())]],
            ),
            |l| l.columns = vec![col("parent", None), col("merged", Some("merged"))],
        );
        assert_eq!(render(&one, &Resolved::default()), "**parent**: abc");
        let merge = with(
            run(
                Viz::Detail,
                None,
                &["parent", "merged"],
                vec![vec![t("abc"), t("def")]],
            ),
            |l| l.columns = vec![col("parent", None), col("merged", Some("merged"))],
        );
        assert_eq!(
            render(&merge, &Resolved::default()),
            "**parent**: abc\n**merged**: def"
        );
    }

    /// Sections read as the person sees them: a heading per row (its link
    /// after it), its facts as label/value lines, then its markdown body;
    /// the role columns are not facts.
    #[test]
    fn sections_are_a_heading_per_row_with_facts_and_body() {
        let r = with(
            run(
                Viz::Sections,
                None,
                &["id", "name", "uri", "kind", "note"],
                vec![
                    vec![
                        t("a"),
                        t("Alpha"),
                        t("oxplow:x/a"),
                        t("ships"),
                        t("Says **hi**."),
                    ],
                    vec![
                        t("b"),
                        t("Beta"),
                        SqlCell::Null(()),
                        t("local"),
                        SqlCell::Null(()),
                    ],
                ],
            ),
            |l| {
                l.sections = Some(crate::pages::spec::VizSections {
                    title: Some("name".into()),
                    id: Some("id".into()),
                    link: Some("uri".into()),
                    body: Some("note".into()),
                    ..Default::default()
                });
                l.columns = vec![crate::pages::spec::PageColumn {
                    key: "kind".into(),
                    label: Some("Kind".into()),
                    link: None,
                    unit: None,
                    icon: None,
                    tone: None,
                    badges: None,
                    width: None,
                    format: None,
                    highlight: None,
                    select: None,
                    expand: None,
                    when: None,
                    parents: None,
                }];
            },
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "### Alpha (oxplow:x/a)\n**Kind**: ships\n\nSays **hi**.\n\n### Beta\n**Kind**: local"
        );
    }

    /// A grouped `sections` viz reads a heading per group (its link after
    /// it), the rows' headings one level deeper, groups in the order each
    /// first appears; a row with no group is a heading at the groups' level.
    #[test]
    fn grouped_sections_nest_their_rows_under_the_group_heading() {
        let r = with(
            run(
                Viz::Sections,
                None,
                &["name", "ext", "ext_uri", "kind"],
                vec![
                    vec![t("P1"), t("Alpha"), t("oxplow:x/alpha"), t("a")],
                    vec![t("Q1"), t("Beta"), SqlCell::Null(()), t("b")],
                    vec![t("P2"), t("Alpha"), t("oxplow:x/alpha"), t("c")],
                    vec![t("Loose"), SqlCell::Null(()), SqlCell::Null(()), t("d")],
                ],
            ),
            |l| {
                l.sections = Some(crate::pages::spec::VizSections {
                    title: Some("name".into()),
                    group: Some("ext".into()),
                    group_link: Some("ext_uri".into()),
                    ..Default::default()
                });
                l.columns = vec![crate::pages::spec::PageColumn {
                    key: "kind".into(),
                    label: Some("Kind".into()),
                    link: None,
                    unit: None,
                    icon: None,
                    tone: None,
                    badges: None,
                    width: None,
                    format: None,
                    highlight: None,
                    select: None,
                    expand: None,
                    when: None,
                    parents: None,
                }];
            },
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "### Alpha (oxplow:x/alpha)\n\n#### P1\n**Kind**: a\n\n#### P2\n**Kind**: c\n\n### Beta\n\n#### Q1\n**Kind**: b\n\n### Loose\n**Kind**: d"
        );
    }

    /// An `items` column reads as its items joined by " · ", a hint in
    /// parentheses; a value that is not a list of items reads as it is.
    #[test]
    fn an_items_column_reads_as_its_items_with_hints() {
        let items = r#"["plain",{"text":"sql.read","hint":"may run its own SQL"},{"text":"to","uri":"oxplow:x/y"}]"#;
        let r = with(
            run(
                Viz::Detail,
                None,
                &["perms", "other"],
                vec![vec![t(items), t("[1]")]],
            ),
            |l| {
                let col = |key: &str, format| crate::pages::spec::PageColumn {
                    key: key.into(),
                    label: None,
                    link: None,
                    unit: None,
                    icon: None,
                    tone: None,
                    badges: None,
                    width: None,
                    format,
                    highlight: None,
                    select: None,
                    expand: None,
                    when: None,
                    parents: None,
                };
                l.columns = vec![
                    col("perms", Some(crate::pages::spec::ColumnFormat::Items)),
                    col("other", None),
                ];
            },
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "**perms**: plain · sql.read (may run its own SQL) · to\n**other**: [1]"
        );
    }

    /// A `snippet` column reads as its text, the « » that mark its matches
    /// left out.
    #[test]
    fn a_snippet_column_reads_without_its_marks() {
        let r = with(
            run(
                Viz::Detail,
                None,
                &["s"],
                vec![vec![t("…the «widget» is «built»")]],
            ),
            |l| {
                l.columns = vec![crate::pages::spec::PageColumn {
                    key: "s".into(),
                    format: Some(crate::pages::spec::ColumnFormat::Snippet),
                    ..serde_json::from_value(serde_json::json!({ "key": "s" })).unwrap()
                }];
            },
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "**s**: …the widget is built"
        );
    }

    /// A `lanes` column is how the rows look, not what they say: an agent
    /// reads the table without it.
    #[test]
    fn a_lanes_column_is_left_out_of_the_text() {
        let r = with(
            run(
                Viz::Table,
                None,
                &["sha", "parents", "subject"],
                vec![vec![t("abc1234"), t("[]"), t("First work")]],
            ),
            |l| {
                let col =
                    |key: &str, format, parents: Option<&str>| crate::pages::spec::PageColumn {
                        key: key.into(),
                        label: None,
                        link: None,
                        unit: None,
                        icon: None,
                        tone: None,
                        badges: None,
                        width: None,
                        format,
                        highlight: None,
                        select: None,
                        expand: None,
                        when: None,
                        parents: parents.map(str::to_string),
                    };
                l.columns = vec![
                    col(
                        "sha",
                        Some(crate::pages::spec::ColumnFormat::Lanes),
                        Some("parents"),
                    ),
                    col("subject", None, None),
                ];
            },
        );
        let text = render(&r, &Resolved::default());
        assert!(text.contains("First work"), "{text}");
        assert!(!text.contains("abc1234"), "{text}");
    }

    /// A column's `badges` are pills beside its text in the app; an agent
    /// reads them as a column of their own, after it, as marks read.
    #[test]
    fn a_columns_badges_read_as_a_column_after_it() {
        let r = with(
            run(
                Viz::Table,
                None,
                &["subject", "refs", "author"],
                vec![vec![t("First work"), t(r#"["main","v1.0"]"#), t("Ann")]],
            ),
            |l| {
                let col = |key: &str, badges: Option<&str>| crate::pages::spec::PageColumn {
                    key: key.into(),
                    label: None,
                    link: None,
                    unit: None,
                    icon: None,
                    tone: None,
                    badges: badges.map(str::to_string),
                    width: None,
                    format: None,
                    highlight: None,
                    select: None,
                    expand: None,
                    when: None,
                    parents: None,
                };
                l.columns = vec![col("subject", Some("refs")), col("author", None)];
            },
        );
        let text = render(&r, &Resolved::default());
        assert!(text.contains("subject | refs | author"), "{text}");
        assert!(text.contains("First work | main v1.0 | Ann"), "{text}");
    }

    /// A `marks` column reads as its marks joined by spaces, a hint in
    /// parentheses (`1A (added) 2M`); its tones are only how it looks.
    #[test]
    fn a_marks_column_reads_as_its_marks() {
        let marks = r#"[{"text":"1A","tone":"success","hint":"added"},{"text":"2M","tone":"warning"},{"text":"+3","gap":true}]"#;
        let r = with(
            run(Viz::Detail, None, &["changes"], vec![vec![t(marks)]]),
            |l| {
                l.columns = vec![crate::pages::spec::PageColumn {
                    key: "changes".into(),
                    label: None,
                    link: None,
                    unit: None,
                    icon: None,
                    tone: None,
                    badges: None,
                    width: None,
                    format: Some(crate::pages::spec::ColumnFormat::Marks),
                    highlight: None,
                    select: None,
                    expand: None,
                    when: None,
                    parents: None,
                }];
            },
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "**changes**: 1A (added) 2M · +3"
        );
    }

    /// A `source` column (who caused it: an agent's thread, the person, an
    /// extension) reads as its kind and label; a value that is not one
    /// reads as it is.
    #[test]
    fn a_source_column_reads_as_who() {
        let agent = r#"{"kind":"agent","label":"Main Controller","uri":"oxplow:oxplow/page?page=thread-tasks&thread=thr1"}"#;
        let r = with(
            run(
                Viz::Detail,
                None,
                &["by", "ext", "you", "other"],
                vec![vec![
                    t(agent),
                    t(r#"{"kind":"extension","label":"oxplow-bundled"}"#),
                    t(r#"{"kind":"you","label":"You"}"#),
                    t("plain"),
                ]],
            ),
            |l| {
                let col = |key: &str| crate::pages::spec::PageColumn {
                    key: key.into(),
                    label: None,
                    link: None,
                    unit: None,
                    icon: None,
                    tone: None,
                    badges: None,
                    width: None,
                    format: Some(crate::pages::spec::ColumnFormat::Source),
                    highlight: None,
                    select: None,
                    expand: None,
                    when: None,
                    parents: None,
                };
                l.columns = vec![col("by"), col("ext"), col("you"), col("other")];
            },
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "**by**: agent in Main Controller\n**ext**: extension oxplow-bundled\n**you**: You\n**other**: plain"
        );
    }

    /// Steps are a numbered checklist marked by status.
    #[test]
    fn steps_are_a_checklist() {
        let r = with(
            run(
                Viz::Steps,
                None,
                &["step", "status"],
                vec![
                    vec![t("plan"), t("done")],
                    vec![t("build"), t("active")],
                    vec![t("test"), t("failed")],
                    vec![t("ship"), SqlCell::Null(())],
                ],
            ),
            |l| {
                l.steps = Some(crate::pages::spec::VizSteps {
                    label: Some("step".into()),
                    status: Some("status".into()),
                })
            },
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "1. [x] plan\n2. [>] build\n3. [!] test\n4. [ ] ship"
        );
    }

    /// Hunks are each row's file and revisions, then its diff; files past
    /// the resolved ones are counted.
    #[test]
    fn hunks_show_each_files_diff() {
        let r = with(
            run(
                Viz::Hunks,
                None,
                &["path", "a", "b"],
                vec![
                    vec![t("x.rs"), t("git:abc"), t("working")],
                    vec![t("y.rs"), t("git:abc"), t("working")],
                ],
            ),
            |l| {
                l.hunks = Some(crate::pages::spec::VizHunks {
                    path: Some("path".into()),
                    from: Some("a".into()),
                    to: Some("b".into()),
                })
            },
        );
        let resolved = Resolved {
            diffs: vec!["-old\n+new\n".into()],
            ..Resolved::default()
        };
        assert_eq!(
            render(&r, &resolved),
            "#### x.rs (git:abc → working)\n\n```diff\n-old\n+new\n```\n\n(1 more files)"
        );
    }

    /// A hunks viz resolves each row's diff from the workspace.
    #[tokio::test]
    async fn hunks_resolve_from_the_workspace() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        std::fs::write(root.join("h.txt"), "one\n").unwrap();
        let sha = crate::test_fixtures::commit_all(&root, "h");
        std::fs::write(root.join("h.txt"), "two\n").unwrap();
        let r = with(
            run(
                Viz::Hunks,
                None,
                &["path", "a", "b"],
                vec![vec![t("h.txt"), t(&format!("git:{sha}")), t("working")]],
            ),
            |l| {
                l.hunks = Some(crate::pages::spec::VizHunks {
                    path: Some("path".into()),
                    from: Some("a".into()),
                    to: Some("b".into()),
                })
            },
        );
        let text = text_of(&fx.svc, &root, &r).await.unwrap();
        assert!(text.contains("-one") && text.contains("+two"), "{text}");
    }

    /// Code is each row's file, revision and marked lines, then its text
    /// in a fence named for its extension; files past the resolved ones
    /// are counted.
    #[test]
    fn code_shows_each_files_lines() {
        let r = with(
            run(
                Viz::Code,
                None,
                &["path", "rev", "lines"],
                vec![
                    vec![t("src/x.rs"), t("git:abc"), t("8-3")],
                    vec![t("y.rs"), t("working"), SqlCell::Null(())],
                ],
            ),
            |l| {
                l.code = Some(crate::pages::spec::VizCode {
                    path: Some("path".into()),
                    filesystem: None,
                    revision: Some("rev".into()),
                    lines: Some("lines".into()),
                    sync: false,
                })
            },
        );
        let resolved = Resolved {
            files: vec!["fn x() {}\n".into()],
            ..Resolved::default()
        };
        assert_eq!(
            render(&r, &resolved),
            "#### src/x.rs@git:abc:3-8\n\n```rs\nfn x() {}\n```\n\n(1 more files)"
        );
        assert_eq!(parse_lines("12"), Some((12, 12)));
        assert_eq!(parse_lines(" 40-12 "), Some((12, 40)));
        assert_eq!(parse_lines("0-3"), None);
        assert_eq!(parse_lines("x"), None);
    }

    /// Media is each row's file and revision, said as what it is: text
    /// can't show an image or a PDF, so the line says where it is.
    #[test]
    fn media_says_what_each_file_is() {
        let r = with(
            run(
                Viz::Media,
                None,
                &["path", "fs", "rev"],
                vec![
                    vec![t("img/logo.png"), SqlCell::Null(()), t("working")],
                    vec![t("docs/spec.pdf"), t("oxplow:temp"), SqlCell::Null(())],
                ],
            ),
            |l| {
                l.media = Some(crate::pages::spec::VizMedia {
                    path: Some("path".into()),
                    filesystem: Some("fs".into()),
                    revision: Some("rev".into()),
                })
            },
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "- img/logo.png@working — an image, shown in the app\n- docs/spec.pdf on oxplow:temp — a PDF, shown in the app"
        );
    }

    /// A diff is the first row's file and revisions, then its diff.
    #[test]
    fn a_diff_shows_the_first_rows_diff() {
        let r = with(
            run(
                Viz::Diff,
                None,
                &["path", "a", "b"],
                vec![
                    vec![t("x.rs"), t("git:abc"), t("working")],
                    vec![t("y.rs"), t("git:abc"), t("working")],
                ],
            ),
            |l| {
                l.diff = Some(crate::pages::spec::VizDiff {
                    path: Some("path".into()),
                    from: Some("a".into()),
                    to: Some("b".into()),
                    lines: None,
                    base: None,
                })
            },
        );
        let resolved = Resolved {
            diffs: vec!["-old\n+new\n".into()],
            ..Resolved::default()
        };
        assert_eq!(
            render(&r, &resolved),
            "#### x.rs (git:abc → working)\n\n```diff\n-old\n+new\n```"
        );
    }

    /// A code viz reads each row's file at its revision, cut to its
    /// lines; a diff viz diffs its first row's file.
    #[tokio::test]
    async fn code_and_diff_resolve_from_the_workspace() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        std::fs::write(root.join("c.txt"), "one\ntwo\nthree\n").unwrap();
        let sha = crate::test_fixtures::commit_all(&root, "c");
        std::fs::write(root.join("c.txt"), "uno\n").unwrap();
        let code = with(
            run(
                Viz::Code,
                None,
                &["path", "rev", "lines"],
                vec![
                    vec![t("c.txt"), t(&format!("git:{sha}")), t("2-3")],
                    vec![t("gone.txt"), t("working"), SqlCell::Null(())],
                ],
            ),
            |l| {
                l.code = Some(crate::pages::spec::VizCode {
                    path: Some("path".into()),
                    filesystem: None,
                    revision: Some("rev".into()),
                    lines: Some("lines".into()),
                    sync: false,
                })
            },
        );
        let text = text_of(&fx.svc, &root, &code).await.unwrap();
        assert!(text.contains("```txt\ntwo\nthree\n```"), "{text}");
        assert!(text.contains("(not there at working)"), "{text}");
        let diff = with(
            run(
                Viz::Diff,
                None,
                &["path", "a", "b"],
                vec![vec![t("c.txt"), t(&format!("git:{sha}")), t("working")]],
            ),
            |l| {
                l.diff = Some(crate::pages::spec::VizDiff {
                    path: Some("path".into()),
                    from: Some("a".into()),
                    to: Some("b".into()),
                    lines: None,
                    base: None,
                })
            },
        );
        let text = text_of(&fx.svc, &root, &diff).await.unwrap();
        assert!(text.contains("-one") && text.contains("+uno"), "{text}");
    }

    /// An editor viz reads its first row's file as the working tree has
    /// it, and says the person's unsaved edits aren't in it.
    #[tokio::test]
    async fn an_editor_reads_the_working_file() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        std::fs::write(root.join("e.txt"), "saved text\n").unwrap();
        let editor = with(
            run(Viz::Editor, None, &["path"], vec![vec![t("e.txt")]]),
            |l| {
                l.editor = Some(crate::pages::spec::VizEditor {
                    path: Some("path".into()),
                    filesystem: None,
                    lines: None,
                    blame: None,
                })
            },
        );
        let text = text_of(&fx.svc, &root, &editor).await.unwrap();
        assert!(
            text.contains("#### e.txt, being edited (as saved; unsaved edits aren't here)\n\n```txt\nsaved text\n```"),
            "{text}"
        );
    }

    /// A terminal viz names its terminals and never their output.
    #[test]
    fn terminals_read_as_their_names() {
        let r = with(
            run(
                Viz::Terminal,
                None,
                &["uri", "title"],
                vec![
                    vec![t("oxplow:oxplow/terminal?id=trm1"), t("Build")],
                    vec![t("oxplow:oxplow/agent_session?id=ses2"), t("Claude")],
                ],
            ),
            |l| {
                l.terminal = Some(crate::pages::spec::VizTerminal {
                    of: Some("uri".into()),
                    title: Some("title".into()),
                    conversation: None,
                    thread: None,
                })
            },
        );
        assert_eq!(
            render(&r, &Resolved::default()),
            "- Terminal Build (oxplow:oxplow/terminal?id=trm1)\n- Agent session Claude (oxplow:oxplow/agent_session?id=ses2): its output isn't readable here; read its transcript."
        );
    }

    /// An embed viz reads as a link to its page.
    #[tokio::test]
    async fn an_embed_reads_as_a_link() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        let embed = with(
            run(
                Viz::Embed,
                None,
                &["url"],
                vec![vec![t("https://example.com/a")]],
            ),
            |l| {
                l.embed = Some(crate::pages::spec::VizEmbed {
                    url: Some("url".into()),
                })
            },
        );
        let text = text_of(&fx.svc, &root, &embed).await.unwrap();
        assert!(
            text.contains("[https://example.com/a](https://example.com/a)"),
            "{text}"
        );
    }

    /// An approvals viz reads the pending proposals itself: an agent
    /// sees what waits (and that it can't decide), narrowed by the
    /// viz's `thread` param; with none waiting it says so.
    #[tokio::test(flavor = "multi_thread")]
    async fn approvals_list_the_pending_proposals() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        let approvals = |params: &[(&str, SqlCell)]| {
            let mut r = run(Viz::Approvals, None, &["n"], vec![vec![SqlCell::Int(1)]]);
            for (k, v) in params {
                r.params.insert(k.to_string(), v.clone());
            }
            r
        };
        let none = text_of(&fx.svc, &root, &approvals(&[])).await.unwrap();
        assert_eq!(none, "No proposals wait for a decision.");

        // An effect's run that asks waits for a person.
        let effect = oxplow_domain::Actor::Effect {
            effect: "acme/notify".into(),
            thread_id: Some(fx.thread),
            stream_id: None,
        };
        let err = fx
            .svc
            .commands
            .run(
                &effect,
                "oxplow.lsp.install_server",
                serde_json::json!({ "package": "rust-analyzer" }),
                false,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, oxplow_domain::CommandError::Proposed { .. }),
            "{err:?}"
        );
        let all = text_of(&fx.svc, &root, &approvals(&[])).await.unwrap();
        assert!(
            all.contains("waiting for a person's decision")
                && all.contains("oxplow:oxplow/proposal?id="),
            "{all}"
        );
        let other = text_of(
            &fx.svc,
            &root,
            &approvals(&[("thread", t("oxplow:oxplow/thread?id=thr999"))]),
        )
        .await
        .unwrap();
        assert_eq!(other, "No proposals wait for a decision.");
    }
}
