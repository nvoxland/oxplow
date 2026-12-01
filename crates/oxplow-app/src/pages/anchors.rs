//! A loader's `anchors: <column>`: each row's anchor (a symbol URI, or a
//! file URI with `#lines=`, either pinned with `rev=`) resolved in the
//! reader's stream, so a page that explains code shows the code as it is
//! in that worktree and says when it changed since it was written. The
//! row gains `anchor_path`, `anchor_from`, `anchor_to` (the lines now, or
//! NULL when it is gone) and `anchor_state` (`current`, `changed`,
//! `missing`, `unpinned`, `pin_gone`, or `invalid` for a row whose anchor
//! isn't one; `symbol_resolve::anchor`). The run reads `v_snapshot` and
//! `v_symbol`, so an open page runs again when the worktree is next
//! captured.

use oxplow_db::{SqlCell, SqlQueryResult};
use oxplow_domain::StreamId;

use crate::Services;

/// The columns an anchored loader gains, in order.
pub const ANCHOR_COLUMNS: [&str; 4] = ["anchor_path", "anchor_from", "anchor_to", "anchor_state"];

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
    for row in result.rows.iter_mut() {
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
    // A capture of the worktree is when its code may have changed.
    for dataset in ["v_snapshot", "v_symbol"] {
        if !result.reads.datasets.iter().any(|d| d == dataset) {
            result.reads.datasets.push(dataset.to_string());
        }
    }
    result
        .columns
        .extend(ANCHOR_COLUMNS.iter().map(|c| c.to_string()));
    Ok(())
}
