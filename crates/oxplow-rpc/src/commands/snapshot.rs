//! Cores for the `snapshot` command module. Populated by the
//! oxplow-tauri-ipc -> oxplow-rpc migration; see crate docs.

use oxplow_domain::{ByteSize, FileSnapshotId, SnapshotId};
use std::path::Path;

use oxplow_app::Services;
use oxplow_db::{FileSnapshot, SnapshotStats};
use oxplow_domain::StreamId;
use oxplow_fs_watch::WorkspaceFilter;

use crate::error::IpcError;

/// The project's filter as it is now. Used by the snapshot-list IPCs so that
/// paths now out (marked generated since) are stripped from the returned
/// list, even if they were captured before. The capture pipeline already
/// filters going forward with the same filter; this is the read-side
/// complement.
fn current_filter(svc: &Services) -> WorkspaceFilter {
    WorkspaceFilter::for_project(&svc.layout.project_dir, &svc.build_output)
}

/// The stream's snapshot operation log, newest first: every take — a new
/// snapshot or one that found the tree unchanged — with its trigger,
/// anchors, timing and budget (P2.11).
pub async fn list_snapshot_ops(
    svc: &Services,
    stream_id: StreamId,
    limit: Option<u32>,
) -> Result<Vec<oxplow_db::SnapshotOp>, IpcError> {
    Ok(svc
        .snapshot_store
        .list_ops(stream_id, limit.map_or(200, |n| n as usize))
        .await?)
}

/// Created/modified/deleted counts for a snapshot. Powers the Local
/// History dashboard's per-snapshot stats column.
pub async fn get_snapshot_stats(
    svc: &Services,
    snapshot_id: SnapshotId,
) -> Result<SnapshotStats, IpcError> {
    Ok(svc
        .snapshot_store
        .stats_for_snapshot(snapshot_id.value())
        .await?)
}

/// Total on-disk size of every blob in the content-addressed store.
/// Used by the Local History dashboard's Storage card.
pub async fn get_blob_storage_bytes(svc: &Services) -> Result<ByteSize, IpcError> {
    let blobs = svc.blobs.clone();
    let total = tokio::task::spawn_blocking(move || blobs.total_bytes())
        .await
        .map_err(|e| IpcError::internal(e.to_string()))?
        .map_err(|e| IpcError::internal(e.to_string()))?;
    Ok(ByteSize::new(total))
}

/// Every `file_snapshot` row captured under a single parent
/// snapshot id (i.e. one batch of `request_snapshot()`).
pub async fn list_files_for_snapshot(
    svc: &Services,
    snapshot_id: SnapshotId,
) -> Result<Vec<FileSnapshot>, IpcError> {
    let filter = current_filter(svc);
    let rows = svc
        .snapshot_store
        .list_files_for_snapshot(snapshot_id.value())
        .await?;
    Ok(rows
        .into_iter()
        .filter(|r| !filter.ignore(Path::new(&r.path), false))
        .collect())
}

/// One captured file row by its `file_snapshot` id.
pub async fn get_file_snapshot(
    svc: &Services,
    file_snapshot_id: FileSnapshotId,
) -> Result<Option<FileSnapshot>, IpcError> {
    Ok(svc.snapshot_store.get(file_snapshot_id.value()).await?)
}
