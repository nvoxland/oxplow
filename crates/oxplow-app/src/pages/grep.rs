//! A `grep` loader's rows: the lines of the files a glob keeps that a
//! pattern matches, read from the stream's latest snapshot — the tree
//! collectors and anchors read, which a fixture fills with
//! `observe: { snapshot }`. Only the kept files are read.

use oxplow_db::{SqlCell, SqlQueryResult};
use oxplow_domain::vcs::Revision;
use oxplow_domain::StreamId;

use crate::Services;

/// The dataset a grep reads: a capture that changed a path its glob keeps
/// runs it again.
pub(crate) const GREP_READS: &str = "v_snapshot_file";

/// The largest file a grep reads: a bigger one is left out of the search.
pub(crate) const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// The files named in a note before it says how many more.
const NOTED_FILES: usize = 5;

/// A line per file left out for its size (the first [`NOTED_FILES`]), then
/// one counting the rest.
fn skipped_notes(skipped: &[String]) -> Vec<String> {
    let mib = MAX_FILE_BYTES / (1024 * 1024);
    let mut notes: Vec<String> = skipped
        .iter()
        .take(NOTED_FILES)
        .map(|p| format!("{p} is over {mib} MiB: not searched"))
        .collect();
    if skipped.len() > NOTED_FILES {
        notes.push(format!(
            "{} more files over {mib} MiB: not searched",
            skipped.len() - NOTED_FILES
        ));
    }
    notes
}

/// The checkout root and id of `stream`'s latest snapshot (the primary
/// stream's when none); `None` before the first capture. What a loader
/// that reads repo files reads from.
pub(crate) async fn latest_snapshot(
    svc: &Services,
    stream: Option<i64>,
) -> Result<Option<(std::path::PathBuf, i64)>, String> {
    let (root, stream_id) = match stream {
        Some(s) => (
            crate::change_analysis::stream_root(&svc.worktrees, s).await,
            StreamId::new(s),
        ),
        None => {
            let primary = svc
                .streams
                .ensure_primary()
                .await
                .map_err(|e| e.to_string())?;
            (
                crate::collector_runner::primary_root(&svc.worktrees).await,
                primary.id,
            )
        }
    };
    let snapshot = svc
        .snapshot_store
        .latest_snapshot_id_for_stream(stream_id)
        .await
        .map_err(|e| e.to_string())?;
    Ok(snapshot.map(|s| (root, s)))
}

/// The rows of `pattern` over the files `glob` keeps in `stream`'s latest
/// snapshot (the primary stream's when none): `path`, `line`, `text` and
/// each of `captures`, at most `max`, `truncated` when more matched. The
/// files are read one at a time, in path order, and no file after the one
/// holding the first hit past `max` is read; a file over [`MAX_FILE_BYTES`]
/// is not searched.
pub(crate) async fn grep_rows(
    svc: &Services,
    stream: Option<i64>,
    glob: &str,
    pattern: &str,
    max: u32,
    captures: &[String],
) -> Result<SqlQueryResult, String> {
    let mut columns: Vec<String> = vec!["path".into(), "line".into(), "text".into()];
    columns.extend(captures.iter().cloned());
    let mut out = SqlQueryResult {
        columns,
        rows: Vec::new(),
        truncated: false,
        reads: oxplow_db::Reads::default(),
        freshness: Vec::new(),
        generation: None,
        coverage: Vec::new(),
        notes: Vec::new(),
    };
    out.reads.datasets = vec![GREP_READS.to_string()];
    // Read at the paths the glob keeps (one added later included): a
    // capture that changed other files leaves the run alone.
    out.reads.keyed = vec![oxplow_db::KeyedRead {
        dataset: GREP_READS.to_string(),
        column: "path".to_string(),
        keys: Vec::new(),
        globs: vec![glob.to_string()],
    }];
    let keep = super::schema::grep_matcher(glob)?;
    let re = regex::Regex::new(pattern).map_err(|e| e.to_string())?;
    let Some((root, snapshot)) = latest_snapshot(svc, stream).await? else {
        // Nothing captured yet: no lines, and the first capture runs it again.
        return Ok(out);
    };
    // One file at a time in path order, until the search has `max` hits and
    // one more: no file after that is read.
    let mut search = oxplow_script::grep::Searcher::new(&re, max as usize);
    let skipped = svc
        .trees
        .walk_text(
            &root,
            &Revision::Snapshot(snapshot),
            super::schema::glob_prefix(glob),
            |p| keep.is_match(p),
            MAX_FILE_BYTES,
            |path, text| search.file(path, text),
        )
        .await
        .map_err(|e| e.to_string())?;
    if !skipped.is_empty() {
        tracing::warn!(
            skipped = skipped.len(),
            first = %skipped[0],
            "grep loader: files over {MAX_FILE_BYTES} bytes are not searched"
        );
        out.notes = skipped_notes(&skipped);
    }
    let found = search.finish();
    out.truncated = found.truncated;
    out.rows = found
        .hits
        .into_iter()
        .map(|hit| {
            let mut row = vec![
                SqlCell::Text(hit.path),
                SqlCell::Int(hit.line as i64),
                SqlCell::Text(hit.text),
            ];
            row.extend(
                hit.captures
                    .into_iter()
                    .map(|(_, v)| v.map(SqlCell::Text).unwrap_or(SqlCell::Null(()))),
            );
            row
        })
        .collect();
    Ok(out)
}
