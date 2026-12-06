//! A loader's `anchors: <column>`: each row's anchor (a symbol URI, or a
//! file URI with `#lines=`, either pinned with `rev=`) resolved in the
//! reader's stream, so a page that explains code shows the code as it is
//! in that worktree and says when it changed since it was written. The
//! row gains `anchor_path`, `anchor_from`, `anchor_to` (the lines now, or
//! NULL when it is gone) and `anchor_state` (`current`, `changed`,
//! `missing`, `unpinned`, `pin_gone`, or `invalid` for a row whose anchor
//! isn't one; `symbol_resolve::anchor`). The run reads `v_snapshot_file`
//! at the paths its anchors name (a keyed read), so an open page runs
//! again when a capture changes one of those files, not any other.

use oxplow_db::{SqlCell, SqlQueryResult};
use oxplow_domain::StreamId;

use crate::Services;

/// The columns an anchored loader gains, in order.
pub const ANCHOR_COLUMNS: [&str; 4] = ["anchor_path", "anchor_from", "anchor_to", "anchor_state"];

/// What an anchored run reads, at the paths its anchors name.
pub const ANCHOR_DATASET: &str = "v_snapshot_file";

/// The worktree path an anchor URI names.
fn anchor_path(uri: &str) -> Option<String> {
    oxplow_domain::uri::OxplowUri::parse(uri.trim())
        .ok()?
        .param("path")
        .map(str::to_string)
}

/// Resolve `column`'s anchor on each row of `result`, in `stream`'s
/// worktree (the primary checkout for none). A row with no anchor gains
/// NULLs; one that isn't an anchor is refused with the row's text.
pub(crate) async fn resolve_anchors(
    svc: &Services,
    stream: Option<i64>,
    result: &mut SqlQueryResult,
    column: &str,
) -> Result<(), String> {
    let Some(at) = result.columns.iter().position(|c| c == column) else {
        return Err(format!(
            "`anchors: {column}` names a column the loader doesn't return"
        ));
    };
    if let Some(taken) = ANCHOR_COLUMNS
        .iter()
        .find(|c| result.columns.iter().any(|k| k == *c))
    {
        return Err(format!(
            "`anchors: {column}` adds `{taken}`, which the loader already returns: rename it"
        ));
    }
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
    let mut reads = crate::symbol_resolve::AnchorReads::default();
    // The paths the anchors name; `whole` once one names none we can read.
    let mut paths = std::collections::BTreeSet::new();
    let mut whole = false;
    for row in result.rows.iter_mut() {
        if let Some(SqlCell::Text(uri)) = row.get(at).filter(|c| !matches!(c, SqlCell::Null(_))) {
            match anchor_path(uri) {
                Some(path) => {
                    paths.insert(path);
                }
                None if uri.trim().is_empty() => {}
                None => whole = true,
            }
        }
        let cells = match row.get(at) {
            Some(SqlCell::Text(uri)) if !uri.trim().is_empty() => {
                match crate::symbol_resolve::anchor(svc, stream_id, &root, uri, &mut reads).await {
                    Ok(a) => [
                        a.path.map(SqlCell::Text).unwrap_or(SqlCell::Null(())),
                        a.from
                            .map(|n| SqlCell::Int(n.into()))
                            .unwrap_or(SqlCell::Null(())),
                        a.to.map(|n| SqlCell::Int(n.into()))
                            .unwrap_or(SqlCell::Null(())),
                        SqlCell::Text(a.state.as_str().to_string()),
                    ],
                    // One bad anchor marks its row, not the page.
                    Err(_) => [
                        SqlCell::Null(()),
                        SqlCell::Null(()),
                        SqlCell::Null(()),
                        SqlCell::Text("invalid".to_string()),
                    ],
                }
            }
            _ => [const { SqlCell::Null(()) }; 4],
        };
        row.extend(cells);
    }
    // A capture of the worktree is when its code may have changed, so the
    // run reads the captured files, only at the paths its anchors name: a
    // capture that changed other files leaves it alone.
    // A loader whose own SQL already reads the captured files whole stays
    // whole: a read of the dataset that names no keys re-runs on any change.
    let read_whole = result.reads.datasets.iter().any(|d| d == ANCHOR_DATASET)
        && !result
            .reads
            .keyed
            .iter()
            .any(|k| k.dataset == ANCHOR_DATASET);
    if !result.reads.datasets.iter().any(|d| d == ANCHOR_DATASET) {
        result.reads.datasets.push(ANCHOR_DATASET.to_string());
        result.reads.datasets.sort();
    }
    if !whole && !read_whole {
        result.reads.keyed.push(oxplow_db::KeyedRead {
            dataset: ANCHOR_DATASET.to_string(),
            column: "path".to_string(),
            keys: paths.into_iter().collect(),
            globs: Vec::new(),
        });
    }
    result
        .columns
        .extend(ANCHOR_COLUMNS.iter().map(|c| c.to_string()));
    Ok(())
}
