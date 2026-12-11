//! A `grep` loader's rows: the matches of a pattern in the files a glob
//! keeps, line by line or (`multiline`) over each whole file, read from the
//! stream's latest snapshot — the tree collectors and anchors read, which a
//! fixture fills with `observe: { snapshot }`. Only the kept files are read.
//! Each row names the narrowest definition (`v_symbol`) its first line is in.

use oxplow_db::{SqlCell, SqlQueryResult};
use oxplow_domain::vcs::Revision;
use oxplow_domain::StreamId;

use crate::Services;

/// The dataset a grep reads: a capture that changed a path its glob keeps
/// runs it again.
pub(crate) const GREP_READS: &str = "v_snapshot_file";

/// The dataset that names each row's symbol: a parse that changed a path
/// the glob keeps runs it again.
const SYMBOL_READS: &str = "v_symbol";

/// The columns every row has, before the pattern's named groups.
pub(crate) const GREP_COLUMNS: [&str; 6] =
    ["path", "line", "end_line", "text", "symbol", "symbol_name"];

/// A grep loader's pattern as it runs: in a multiline search `^` and `$`
/// match at each line's ends.
pub(crate) fn grep_regex(pattern: &str, multiline: bool) -> Result<regex::Regex, regex::Error> {
    regex::RegexBuilder::new(pattern)
        .multi_line(multiline)
        .build()
}

/// What a grep loader searches for.
pub(crate) struct GrepSpec<'a> {
    pub glob: &'a str,
    pub pattern: &'a str,
    pub max: u32,
    pub multiline: bool,
    pub captures: &'a [String],
}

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
/// stream's when none) and the stream's id; `None` before the first capture. What a loader
/// that reads repo files reads from.
pub(crate) async fn latest_snapshot(
    svc: &Services,
    stream: Option<i64>,
) -> Result<Option<(std::path::PathBuf, StreamId, i64)>, String> {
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
    Ok(snapshot.map(|s| (root, stream_id, s)))
}

/// The rows of `spec`'s pattern over the files its glob keeps in `stream`'s
/// latest snapshot (the primary stream's when none): [`GREP_COLUMNS`] and
/// each of its captures, at most `max`, `truncated` when more matched. The
/// files are read one at a time, in path order, and no file after the one
/// holding the first hit past `max` is read; a file over [`MAX_FILE_BYTES`]
/// is not searched.
/// What a grep over `glob` reads: the files at the paths the glob keeps (one
/// added later included), so a capture or parse that changed other files
/// leaves the run alone. A failed grep keeps them too: the next capture may
/// fix it.
pub(crate) fn glob_reads(glob: &str) -> oxplow_db::Reads {
    oxplow_db::Reads {
        datasets: vec![GREP_READS.to_string(), SYMBOL_READS.to_string()],
        keyed: [GREP_READS, SYMBOL_READS]
            .into_iter()
            .map(|dataset| oxplow_db::KeyedRead {
                dataset: dataset.to_string(),
                column: "path".to_string(),
                keys: Vec::new(),
                globs: vec![glob.to_string()],
            })
            .collect(),
        ..Default::default()
    }
}

pub(crate) async fn grep_rows(
    svc: &Services,
    stream: Option<i64>,
    spec: GrepSpec<'_>,
) -> Result<SqlQueryResult, String> {
    let GrepSpec {
        glob,
        pattern,
        max,
        multiline,
        captures,
    } = spec;
    let mut columns: Vec<String> = GREP_COLUMNS.iter().map(|c| c.to_string()).collect();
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
    out.reads = glob_reads(glob);
    let keep = super::schema::grep_matcher(glob)?;
    let re = grep_regex(pattern, multiline).map_err(|e| e.to_string())?;
    let Some((root, stream_id, snapshot)) = latest_snapshot(svc, stream).await? else {
        // Nothing captured yet: no lines, and the first capture runs it again.
        return Ok(out);
    };
    // One file at a time in path order, until the search has `max` hits and
    // one more: no file after that is read.
    let mut search = if multiline {
        oxplow_script::grep::Searcher::multiline(&re, max as usize)
    } else {
        oxplow_script::grep::Searcher::new(&re, max as usize)
    };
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
    let symbols = symbols_around(svc, stream_id, &found.hits).await?;
    out.rows = found
        .hits
        .into_iter()
        .map(|hit| {
            let (symbol, symbol_name) = match symbols.get(&(hit.path.clone(), hit.line as i64)) {
                Some((uri, name)) => (SqlCell::Text(uri.clone()), SqlCell::Text(name.clone())),
                None => (SqlCell::Null(()), SqlCell::Null(())),
            };
            let mut row = vec![
                SqlCell::Text(hit.path),
                SqlCell::Int(hit.line as i64),
                SqlCell::Int(hit.end_line as i64),
                SqlCell::Text(hit.text),
                symbol,
                symbol_name,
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

/// The narrowest definition each hit's first line is in, by path and line:
/// its URI and name.
async fn symbols_around(
    svc: &Services,
    stream: StreamId,
    hits: &[oxplow_script::grep::Hit],
) -> Result<std::collections::HashMap<(String, i64), (String, String)>, String> {
    let mut found = std::collections::HashMap::new();
    let mut at: Vec<(&str, usize)> = hits.iter().map(|h| (h.path.as_str(), h.line)).collect();
    at.dedup();
    let layer = crate::sql_gateway::SqlGateway::new(svc.db.clone());
    // A row a hit at most, so as many hits at once as a query gives rows.
    let cap = oxplow_db::semantic_layer::MAX_ROW_LIMIT;
    for at in at.chunks(cap) {
        let at = serde_json::to_string(at).map_err(|e| e.to_string())?;
        let read = layer
            .query_sql(
                "WITH hit AS (SELECT value ->> 0 AS path, value ->> 1 AS line FROM json_each(?2)) \
                 SELECT path, line, uri, name FROM ( \
                   SELECT hit.path, hit.line, s.uri, s.name, row_number() OVER ( \
                            PARTITION BY hit.path, hit.line \
                            ORDER BY s.end_line - s.start_line, s.start_line DESC) AS n \
                     FROM hit CROSS JOIN v_symbol s \
                    WHERE s.stream_id = ?1 AND s.path = hit.path \
                      AND hit.line BETWEEN s.start_line AND s.end_line) \
                  WHERE n = 1",
                vec![SqlCell::Int(stream.value()), SqlCell::Text(at)],
                Some(cap),
            )
            .await
            .map_err(|e| e.to_string())?;
        for row in read.rows {
            let [SqlCell::Text(path), SqlCell::Int(line), SqlCell::Text(uri), SqlCell::Text(name)] =
                <[SqlCell; 4]>::try_from(row).map_err(|r| format!("a v_symbol row: {r:?}"))?
            else {
                continue;
            };
            found.insert((path, line), (uri, name));
        }
    }
    Ok(found)
}
