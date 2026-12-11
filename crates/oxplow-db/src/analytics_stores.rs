//! Analytics-flavored stores: page_visit, usage_event, code_quality_*,
//! file_snapshot. They all share the same shape — append-mostly, with
//! recent-window queries — so they live together rather than each
//! getting its own file.

use async_trait::async_trait;
use oxplow_domain::vcs::Revision;
use oxplow_domain::vocabulary::{Vocabulary, VocabularyHandle};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use specta::Type;

use oxplow_domain::{
    diff_trees, DeviceId, DomainError, FileChange, PageVisitId, StreamId, ThreadId, Timestamp,
    UsageEventId,
};

use crate::database::Database;
use crate::database::{string_to_ts, ts_to_string};
use crate::event_log_store::append_tx;
use crate::page_ref_projections::finding_edges;
use crate::snapshot_tree::{identities, manifest_hash, ContentHasher, SnapshotTree, TreeEntry};
use oxplow_domain::events::schema::{
    SnapshotTaken, SnapshotTakenV3, StreamHeadTreeChanged, StreamHeadTreeChangedV1, VcsHeadMoved,
    VcsHeadMovedV3,
};
use oxplow_domain::events::{Anchors, Envelope};
use oxplow_domain::snapshot::SnapshotTrigger;
use oxplow_domain::uri::build::{commit_uri, snapshot_uri, stream_uri};

// ---------------- Page visits ----------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct PageVisit {
    pub id: String,
    pub page_kind: String,
    pub page_id: String,
    /// Human-readable label captured at activation time — the same
    /// string the tab strip displays. NULL when none was captured (the
    /// renderer falls back to page_id).
    pub label: Option<String>,
    pub visited_at: Timestamp,
    #[specta(type = Option<oxplow_domain::JsNumber>)]
    pub duration_ms: Option<i64>,
    pub thread_id: Option<String>,
}

#[derive(Clone)]
pub struct SqlitePageVisitStore {
    db: Database,
}

impl SqlitePageVisitStore {
    pub fn new(db: Database) -> Self {
        Self { db }
    }
}

#[async_trait]
pub trait PageVisitStore: Send + Sync {
    /// A visit starts when its page is shown; its length is unknown until
    /// it ends (`finish`), so `duration_ms` starts NULL. `device` is the
    /// device it was opened on (none: a visit no device owns).
    async fn record(
        &self,
        page_kind: &str,
        page_id: &str,
        label: Option<&str>,
        thread_id: Option<&str>,
        device: Option<&DeviceId>,
    ) -> Result<PageVisit, DomainError>;
    /// The visit (`pv12`) ended after `duration_ms` of being shown.
    async fn finish(&self, id: &str, duration_ms: i64) -> Result<(), DomainError>;
    /// Recent visits, optionally scoped to one thread. `None` returns
    /// every visit across threads (the global view). With a `device`, the
    /// visits made on it and the ones no device owns (from before devices);
    /// with none, every device's.
    async fn list_recent(
        &self,
        limit: usize,
        thread_id: Option<&str>,
        device: Option<&DeviceId>,
    ) -> Result<Vec<PageVisit>, DomainError>;
    /// Top visited (kind, id) tuples by visit count, optionally scoped to
    /// one thread, and to a `device` as `list_recent` is.
    async fn list_top(
        &self,
        limit: usize,
        thread_id: Option<&str>,
        device: Option<&DeviceId>,
    ) -> Result<Vec<(String, String, i64)>, DomainError>;
    async fn forget_page(&self, page_kind: &str, page_id: &str) -> Result<(), DomainError>;
    /// Distinct (page_kind, page_id) tuples ordered by most recent visit
    /// — drives the "frequent" rail.
    async fn list_frequent(
        &self,
        limit: usize,
        device: Option<&DeviceId>,
    ) -> Result<Vec<PageVisit>, DomainError>;
}

#[async_trait]
impl PageVisitStore for SqlitePageVisitStore {
    async fn record(
        &self,
        page_kind: &str,
        page_id: &str,
        label: Option<&str>,
        thread_id: Option<&str>,
        device: Option<&DeviceId>,
    ) -> Result<PageVisit, DomainError> {
        let device = device.map(|d| d.as_str().to_string());
        let page_kind = page_kind.to_string();
        let page_id = page_id.to_string();
        let label = label.map(|s| s.to_string());
        let thread_id = thread_id.map(|s| s.to_string());
        self.db
            .call(move |conn| {
                let now = Timestamp::now();
                // thread_id arrives as a prefixed string ("thr3"); the
                // column is INTEGER, so store the raw rowid.
                let thread_id_val: Option<i64> = thread_id
                    .as_deref()
                    .and_then(ThreadId::try_from_str)
                    .map(|t| t.value());
                conn.execute(
                    "INSERT INTO page_visit (page_kind, page_id, label, visited_at, thread_id, device_id)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        page_kind,
                        page_id,
                        label,
                        ts_to_string(now),
                        thread_id_val,
                        device
                    ],
                )?;
                let id = PageVisitId::new(conn.last_insert_rowid()).to_string();
                Ok(PageVisit {
                    id,
                    page_kind,
                    page_id,
                    label,
                    visited_at: now,
                    duration_ms: None,
                    thread_id,
                })
            })
            .await
    }

    async fn finish(&self, id: &str, duration_ms: i64) -> Result<(), DomainError> {
        let id = PageVisitId::try_from_str(id)
            .ok_or_else(|| DomainError::Invalid(format!("`{id}` is not a page visit id")))?;
        self.db
            .call(move |conn| {
                conn.execute(
                    "UPDATE page_visit SET duration_ms = ?2 WHERE id = ?1",
                    params![id.value(), duration_ms],
                )?;
                Ok(())
            })
            .await
    }

    async fn list_recent(
        &self,
        limit: usize,
        thread_id: Option<&str>,
        device: Option<&DeviceId>,
    ) -> Result<Vec<PageVisit>, DomainError> {
        let thread_id = thread_id.map(|s| s.to_string());
        let device = device.map(|d| d.as_str().to_string());
        self.db
            .call(move |conn| {
                let mut stmt = if thread_id.is_some() {
                    conn.prepare(
                        "SELECT id, page_kind, page_id, label, visited_at, duration_ms, thread_id
                         FROM page_visit
                         WHERE thread_id = ?2
                           AND (?3 IS NULL OR device_id IS NULL OR device_id = ?3)
                         ORDER BY visited_at DESC LIMIT ?1",
                    )?
                } else {
                    conn.prepare(
                        "SELECT id, page_kind, page_id, label, visited_at, duration_ms, thread_id
                         FROM page_visit
                         WHERE (?2 IS NULL OR device_id IS NULL OR device_id = ?2)
                         ORDER BY visited_at DESC LIMIT ?1",
                    )?
                };
                let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<PageVisit> {
                    let id = PageVisitId::new(row.get::<_, i64>(0)?).to_string();
                    let page_kind: String = row.get(1)?;
                    let page_id: String = row.get(2)?;
                    let label: Option<String> = row.get(3)?;
                    let visited_at: String = row.get(4)?;
                    let duration_ms: Option<i64> = row.get(5)?;
                    let thread_id = row
                        .get::<_, Option<i64>>(6)?
                        .map(|t| ThreadId::new(t).to_string());
                    let map_err = |e: DomainError| {
                        rusqlite::Error::FromSqlConversionFailure(
                            0,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    };
                    Ok(PageVisit {
                        id,
                        page_kind,
                        page_id,
                        label,
                        visited_at: string_to_ts(&visited_at).map_err(map_err)?,
                        duration_ms,
                        thread_id,
                    })
                };
                if let Some(tid) = thread_id
                    .as_deref()
                    .and_then(ThreadId::try_from_str)
                    .map(|t| t.value())
                {
                    let rows: rusqlite::Result<Vec<_>> = stmt
                        .query_map(params![limit as i64, tid, device], map_row)?
                        .collect();
                    rows
                } else {
                    let rows: rusqlite::Result<Vec<_>> = stmt
                        .query_map(params![limit as i64, device], map_row)?
                        .collect();
                    rows
                }
            })
            .await
    }

    async fn list_top(
        &self,
        limit: usize,
        thread_id: Option<&str>,
        device: Option<&DeviceId>,
    ) -> Result<Vec<(String, String, i64)>, DomainError> {
        let thread_id = thread_id.map(|s| s.to_string());
        let device = device.map(|d| d.as_str().to_string());
        self.db
            .call(move |conn| {
                let map_row = |row: &rusqlite::Row<'_>| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                };
                if let Some(tid) = thread_id
                    .as_deref()
                    .and_then(ThreadId::try_from_str)
                    .map(|t| t.value())
                {
                    let mut stmt = conn.prepare(
                        "SELECT page_kind, page_id, COUNT(*) AS visits
                         FROM page_visit
                         WHERE thread_id = ?2
                           AND (?3 IS NULL OR device_id IS NULL OR device_id = ?3)
                         GROUP BY page_kind, page_id
                         ORDER BY visits DESC
                         LIMIT ?1",
                    )?;
                    let rows: rusqlite::Result<Vec<_>> = stmt
                        .query_map(params![limit as i64, tid, device], map_row)?
                        .collect();
                    rows
                } else {
                    let mut stmt = conn.prepare(
                        "SELECT page_kind, page_id, COUNT(*) AS visits
                         FROM page_visit
                         WHERE (?2 IS NULL OR device_id IS NULL OR device_id = ?2)
                         GROUP BY page_kind, page_id
                         ORDER BY visits DESC
                         LIMIT ?1",
                    )?;
                    let rows: rusqlite::Result<Vec<_>> = stmt
                        .query_map(params![limit as i64, device], map_row)?
                        .collect();
                    rows
                }
            })
            .await
    }

    async fn forget_page(&self, page_kind: &str, page_id: &str) -> Result<(), DomainError> {
        let page_kind = page_kind.to_string();
        let page_id = page_id.to_string();
        self.db
            .call(move |conn| {
                conn.execute(
                    "DELETE FROM page_visit WHERE page_kind = ?1 AND page_id = ?2",
                    params![page_kind, page_id],
                )?;
                Ok(())
            })
            .await
    }

    async fn list_frequent(
        &self,
        limit: usize,
        device: Option<&DeviceId>,
    ) -> Result<Vec<PageVisit>, DomainError> {
        let device = device.map(|d| d.as_str().to_string());
        self.db
            .call(move |conn| {
                // Most-recent visit per page, ordered by visit count desc.
                let mut stmt = conn.prepare(
                    "SELECT id, page_kind, page_id, label, visited_at, duration_ms, thread_id
                     FROM page_visit pv
                     WHERE (?2 IS NULL OR device_id IS NULL OR device_id = ?2)
                       AND id = (
                         SELECT id FROM page_visit pv2
                         WHERE pv2.page_kind = pv.page_kind AND pv2.page_id = pv.page_id
                           AND (?2 IS NULL OR pv2.device_id IS NULL OR pv2.device_id = ?2)
                         ORDER BY visited_at DESC LIMIT 1
                     )
                     ORDER BY (
                         SELECT COUNT(*) FROM page_visit pv3
                         WHERE pv3.page_kind = pv.page_kind AND pv3.page_id = pv.page_id
                           AND (?2 IS NULL OR pv3.device_id IS NULL OR pv3.device_id = ?2)
                     ) DESC
                     LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![limit as i64, device], |row| {
                    let id = PageVisitId::new(row.get::<_, i64>(0)?).to_string();
                    let page_kind: String = row.get(1)?;
                    let page_id: String = row.get(2)?;
                    let label: Option<String> = row.get(3)?;
                    let visited_at: String = row.get(4)?;
                    let duration_ms: Option<i64> = row.get(5)?;
                    let thread_id = row
                        .get::<_, Option<i64>>(6)?
                        .map(|t| ThreadId::new(t).to_string());
                    let map_err = |e: DomainError| {
                        rusqlite::Error::FromSqlConversionFailure(
                            0,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    };
                    Ok(PageVisit {
                        id,
                        page_kind,
                        page_id,
                        label,
                        visited_at: string_to_ts(&visited_at).map_err(map_err)?,
                        duration_ms,
                        thread_id,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }
}

// ---------------- Usage events ----------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct UsageEvent {
    pub id: String,
    pub kind: String,
    pub payload_json: String,
    pub occurred_at: Timestamp,
}

#[derive(Clone)]
pub struct SqliteUsageStore {
    db: Database,
}

impl SqliteUsageStore {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    pub async fn record(
        &self,
        kind: &str,
        payload: serde_json::Value,
    ) -> Result<UsageEvent, DomainError> {
        let kind = kind.to_string();
        let payload_json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
        self.db
            .call(move |conn| {
                let now = Timestamp::now();
                conn.execute(
                    "INSERT INTO usage_event (kind, payload_json, occurred_at)
                     VALUES (?1, ?2, ?3)",
                    params![kind, payload_json, ts_to_string(now)],
                )?;
                let id = UsageEventId::new(conn.last_insert_rowid()).to_string();
                Ok(UsageEvent {
                    id,
                    kind,
                    payload_json,
                    occurred_at: now,
                })
            })
            .await
    }

    pub async fn list_recent(&self, limit: usize) -> Result<Vec<UsageEvent>, DomainError> {
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, kind, payload_json, occurred_at FROM usage_event
                     ORDER BY occurred_at DESC LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![limit as i64], |row| {
                    let id = UsageEventId::new(row.get::<_, i64>(0)?).to_string();
                    let kind: String = row.get(1)?;
                    let payload_json: String = row.get(2)?;
                    let occurred_at: String = row.get(3)?;
                    let map_err = |e: DomainError| {
                        rusqlite::Error::FromSqlConversionFailure(
                            0,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    };
                    Ok(UsageEvent {
                        id,
                        kind,
                        payload_json,
                        occurred_at: string_to_ts(&occurred_at).map_err(map_err)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }
}

// ---------------- Code quality ----------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum CodeQualityScanStatus {
    Pending,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct CodeQualityScan {
    pub id: i64,
    pub tool: String,
    pub scope: String,
    pub status: CodeQualityScanStatus,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
    pub error: Option<String>,
    /// The revision the scan read (`working`, `snap:<id>`,
    /// `git:<rev>`; `oxplow_domain::vcs::Revision`).
    pub revision: String,
    /// File filter applied: `"all"` or `"explicit:<sha-of-paths>"`.
    pub file_filter: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct CodeQualityFinding {
    pub id: i64,
    pub scan_id: i64,
    pub path: String,
    pub start_line: i32,
    pub end_line: i32,
    pub kind: String,
    pub metric_value: f64,
    pub extra_json: Option<String>,
}

/// `SELECT id, scan_id, path, start_line, end_line, kind, metric_value,
/// extra_json`.
fn row_to_finding(row: &rusqlite::Row<'_>) -> rusqlite::Result<CodeQualityFinding> {
    Ok(CodeQualityFinding {
        id: row.get(0)?,
        scan_id: row.get(1)?,
        path: row.get(2)?,
        start_line: row.get(3)?,
        end_line: row.get(4)?,
        kind: row.get(5)?,
        metric_value: row.get(6)?,
        extra_json: row.get(7)?,
    })
}

fn row_to_scan(row: &rusqlite::Row<'_>) -> rusqlite::Result<CodeQualityScan> {
    let id: i64 = row.get(0)?;
    let tool: String = row.get(1)?;
    let scope: String = row.get(2)?;
    let status: String = row.get(3)?;
    let started_at: String = row.get(4)?;
    let ended_at: Option<String> = row.get(5)?;
    let error: Option<String> = row.get(6)?;
    let revision: String = row.get(7)?;
    let file_filter: String = row.get(8)?;
    let status = match status.as_str() {
        "pending" => CodeQualityScanStatus::Pending,
        "running" => CodeQualityScanStatus::Running,
        "done" => CodeQualityScanStatus::Done,
        _ => CodeQualityScanStatus::Failed,
    };
    let map_err = |e: DomainError| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    };
    Ok(CodeQualityScan {
        id,
        tool,
        scope,
        status,
        started_at: string_to_ts(&started_at).map_err(map_err)?,
        ended_at: ended_at
            .map(|s| string_to_ts(&s))
            .transpose()
            .map_err(map_err)?,
        error,
        revision,
        file_filter,
    })
}

/// The finished scans scan `?1` replaces: same tool and scope, older.
const SUPERSEDED_SCANS: &str = "SELECT o.id FROM code_quality_scan o
     JOIN code_quality_scan n ON n.id = ?1
     WHERE o.tool = n.tool AND o.scope = n.scope AND o.id < n.id
       AND o.status <> 'running'";

/// The file edges of the findings of the scans `?1` replaces, looked up
/// by each finding's URI (the key). No `source_resource` term: the
/// planner took it for an index walk over every finding edge
/// (hundreds of thousands, one scan per change is kept), seconds inside
/// the write transaction.
const SUPERSEDED_FINDING_EDGES_DELETE: &str = "DELETE FROM page_ref WHERE source_uri IN (
       SELECT uri('oxplow/finding', 'id', f.id) FROM code_quality_finding f
        WHERE f.scan_id IN (SELECT o.id FROM code_quality_scan o
                JOIN code_quality_scan n ON n.id = ?1
               WHERE o.tool = n.tool AND o.scope = n.scope AND o.id < n.id
                 AND o.status <> 'running'))";

/// What makes a finding of one scan the same as one of the next: all it
/// says.
#[derive(PartialEq, Eq, Hash)]
struct FindingKey {
    path: String,
    lines: (i32, i32),
    kind: String,
    metric_bits: u64,
    extra_json: Option<String>,
}

impl FindingKey {
    fn of(f: &CodeQualityFinding) -> Self {
        Self {
            path: f.path.clone(),
            lines: (f.start_line, f.end_line),
            kind: f.kind.clone(),
            metric_bits: f.metric_value.to_bits(),
            extra_json: f.extra_json.clone(),
        }
    }
}

/// The ids of the findings of the scans `scan_id` replaces, by what they say.
fn findings_of_superseded_tx(
    tx: &rusqlite::Transaction<'_>,
    scan_id: i64,
) -> Result<std::collections::HashMap<FindingKey, Vec<i64>>, DomainError> {
    let sql = crate::database::map_sql_err;
    let mut stmt = tx
        .prepare_cached(&format!(
            "SELECT id, scan_id, path, start_line, end_line, kind, metric_value, extra_json
               FROM code_quality_finding WHERE scan_id IN ({SUPERSEDED_SCANS})"
        ))
        .map_err(sql)?;
    let rows = stmt
        .query_map(params![scan_id], row_to_finding)
        .map_err(sql)?;
    let mut by_key = std::collections::HashMap::<_, Vec<i64>>::new();
    for row in rows {
        let f = row.map_err(sql)?;
        by_key.entry(FindingKey::of(&f)).or_default().push(f.id);
    }
    Ok(by_key)
}

#[derive(Clone)]
pub struct SqliteCodeQualityStore {
    db: Database,
}

impl SqliteCodeQualityStore {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    /// Start a scan of `revision` (`oxplow_domain::vcs::Revision`'s
    /// string) with `file_filter` (`all` / `explicit:<hash>`), so its
    /// results never pass for another version's.
    pub async fn create_scan(
        &self,
        tool: &str,
        scope: &str,
        revision: &str,
        file_filter: &str,
    ) -> Result<i64, DomainError> {
        let tool = tool.to_string();
        let scope = scope.to_string();
        let revision = revision.to_string();
        let filter = file_filter.to_string();
        self.db
            .call(move |conn| {
                let now = Timestamp::now();
                conn.execute(
                    "INSERT INTO code_quality_scan
                       (tool, scope, status, started_at, revision, file_filter)
                     VALUES (?1, ?2, 'pending', ?3, ?4, ?5)",
                    params![tool, scope, ts_to_string(now), revision, filter],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .await
    }

    pub async fn finish_scan(
        &self,
        id: i64,
        status: CodeQualityScanStatus,
        error: Option<String>,
    ) -> Result<(), DomainError> {
        let status_str = match status {
            CodeQualityScanStatus::Pending => "pending",
            CodeQualityScanStatus::Running => "running",
            CodeQualityScanStatus::Done => "done",
            CodeQualityScanStatus::Failed => "failed",
        };
        self.db
            .call(move |conn| {
                let now = Timestamp::now();
                conn.execute(
                    "UPDATE code_quality_scan SET status = ?2, ended_at = ?3, error = ?4 WHERE id = ?1",
                    params![id, status_str, ts_to_string(now), error],
                )?;
                Ok(())
            })
            .await
    }

    /// Finish scan `scan_id` as done with its `findings`, in one write
    /// transaction (so one commit, one `DatasetsChanged`): each finding, its
    /// file edge in `page_ref`, the scan's status — and the older finished
    /// scans of the same tool and scope it replaces, with their findings
    /// and edges. A finding an older scan already has moves to this one with
    /// its id and edge, so a rescan writes what changed. Readers only ever want a scope's latest scan; a running
    /// one is left alone.
    pub async fn finish_scan_with_findings(
        &self,
        scan_id: i64,
        findings: Vec<CodeQualityFinding>,
    ) -> Result<(), DomainError> {
        self.db
            .transaction(move |tx| {
                let sql = crate::database::map_sql_err;
                let mut kept = findings_of_superseded_tx(tx, scan_id)?;
                for f in &findings {
                    if let Some(id) = kept.get_mut(&FindingKey::of(f)).and_then(Vec::pop) {
                        tx.prepare_cached(
                            "UPDATE code_quality_finding SET scan_id = ?2 WHERE id = ?1",
                        )
                        .and_then(|mut stmt| stmt.execute(params![id, scan_id]))
                        .map_err(sql)?;
                        continue;
                    }
                    tx.prepare_cached(
                        "INSERT INTO code_quality_finding
                           (scan_id, path, start_line, end_line, kind, metric_value, extra_json)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    )
                    .and_then(|mut stmt| {
                        stmt.execute(params![
                            scan_id,
                            f.path,
                            f.start_line,
                            f.end_line,
                            f.kind,
                            f.metric_value,
                            f.extra_json,
                        ])
                    })
                    .map_err(sql)?;
                    let id = tx.last_insert_rowid().to_string();
                    // A new row's id has no edges to replace.
                    crate::page_ref_store::insert_new_sources_tx(tx, &finding_edges(&id, &f.path))?;
                }
                tx.execute(
                    "UPDATE code_quality_scan SET status = 'done', ended_at = ?2, error = NULL
                     WHERE id = ?1",
                    params![scan_id, ts_to_string(Timestamp::now())],
                )
                .map_err(sql)?;
                // The scans this one replaces. Their findings cascade; their
                // edges don't.
                tx.execute(SUPERSEDED_FINDING_EDGES_DELETE, params![scan_id])
                    .map_err(sql)?;
                tx.execute(
                    &format!("DELETE FROM code_quality_scan WHERE id IN ({SUPERSEDED_SCANS})"),
                    params![scan_id],
                )
                .map_err(sql)?;
                Ok(())
            })
            .await
    }

    /// All findings across every scan as `(rowid, path)`. Used by
    /// the page-ref backfill — each finding row owns one
    /// `(finding:<rowid>) -> (file:<path>)` edge.
    pub async fn list_all_findings_for_backfill(&self) -> Result<Vec<(i64, String)>, DomainError> {
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare("SELECT id, path FROM code_quality_finding")?;
                let rows =
                    stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// Restate the file edges of `rows` (`(rowid, path)` as
    /// [`list_all_findings_for_backfill`](Self::list_all_findings_for_backfill)
    /// listed them), one write transaction. A finding that is gone by now
    /// (a newer scan replaced its scan between the listing and this write)
    /// gets no edge: the list may be stale, the table is not.
    pub async fn restate_finding_edges(&self, rows: Vec<(i64, String)>) -> Result<(), DomainError> {
        self.db
            .transaction(move |tx| {
                for (id, path) in &rows {
                    let present = tx
                        .query_row(
                            "SELECT 1 FROM code_quality_finding WHERE id = ?1 AND path = ?2",
                            params![id, path],
                            |_| Ok(()),
                        )
                        .optional()
                        .map_err(crate::database::map_sql_err)?
                        .is_some();
                    if !present {
                        continue;
                    }
                    let id_text = id.to_string();
                    let edges = finding_edges(&id_text, path);
                    let slice = crate::page_ref_store::SourceSlice {
                        source: oxplow_domain::uri::build::finding_uri(&id_text),
                        ref_types: None,
                        edges,
                    };
                    if crate::page_ref_store::slice_is_stored_tx(tx, &slice)? {
                        continue;
                    }
                    crate::page_ref_store::replace_source_tx(
                        tx,
                        &slice.source,
                        slice.edges.clone(),
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn list_scans(&self, limit: usize) -> Result<Vec<CodeQualityScan>, DomainError> {
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, tool, scope, status, started_at, ended_at, error,
                            revision, file_filter
                     FROM code_quality_scan ORDER BY started_at DESC LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![limit as i64], row_to_scan)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    pub async fn list_findings(
        &self,
        scan_id: i64,
    ) -> Result<Vec<CodeQualityFinding>, DomainError> {
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, scan_id, path, start_line, end_line, kind, metric_value, extra_json
                     FROM code_quality_finding WHERE scan_id = ?1 ORDER BY id ASC",
                )?;
                let rows = stmt.query_map(params![scan_id], row_to_finding)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// Fetch a single finding by its integer id — the canonical
    /// `oxplow:oxplow/finding?id=<id>` ref. Used by the typed ref-resolver to hydrate a
    /// finding into a label (kind) + location for agent context.
    pub async fn get_finding(&self, id: i64) -> Result<Option<CodeQualityFinding>, DomainError> {
        self.db
            .call(move |conn| {
                conn.query_row(
                    "SELECT id, scan_id, path, start_line, end_line, kind, metric_value, extra_json
                     FROM code_quality_finding WHERE id = ?1",
                    params![id],
                    row_to_finding,
                )
                .optional()
            })
            .await
    }
}

// ---------------- File snapshots ----------------

/// Where a captured file's bytes live — the explicit `file_snapshot.storage`
/// discriminator. Replaces the old implicit `(blob_hash NULL?,
/// oversize?)` 2-bit encoding. The `blob_hash` column means different
/// things per variant:
/// - [`Oxplow`](SnapshotStorage::Oxplow): `blob_hash` is an xxh3-128, bytes
///   in `<state>/snapshots/objects/`.
/// - [`Git`](SnapshotStorage::Git): `blob_hash` is a **git blob OID**, bytes
///   recovered on demand from the git object db (`git cat-file` / libgit2
///   `find_blob`). The capture path never copied them — a clean checkout
///   reuses git's own storage.
/// - [`Oversize`](SnapshotStorage::Oversize): `blob_hash` is NULL; the file
///   was too big to hash, only `size_bytes` + `mtime_ms` are tracked.
/// - [`Deleted`](SnapshotStorage::Deleted): `blob_hash` is NULL; a tombstone
///   row marking the path gone as of this snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum SnapshotStorage {
    Oxplow,
    Git,
    Oversize,
    Deleted,
}

impl SnapshotStorage {
    /// The TEXT value persisted in `file_snapshot.storage`.
    pub fn as_db_str(self) -> &'static str {
        match self {
            SnapshotStorage::Oxplow => "oxplow",
            SnapshotStorage::Git => "git",
            SnapshotStorage::Oversize => "oversize",
            SnapshotStorage::Deleted => "deleted",
        }
    }

    /// Parse the persisted TEXT value. Unknown values fall back to
    /// `Oxplow` (the historical default) so a forward-incompatible row
    /// never panics a read.
    pub fn from_db_str(s: &str) -> SnapshotStorage {
        match s {
            "git" => SnapshotStorage::Git,
            "oversize" => SnapshotStorage::Oversize,
            "deleted" => SnapshotStorage::Deleted,
            _ => SnapshotStorage::Oxplow,
        }
    }

    /// True when `blob_hash` addresses real bytes (oxplow blob store or
    /// git odb) — i.e. the content can be read back.
    pub fn has_bytes(self) -> bool {
        matches!(self, SnapshotStorage::Oxplow | SnapshotStorage::Git)
    }

    /// True for the oversize metadata-only class.
    pub fn is_oversize(self) -> bool {
        matches!(self, SnapshotStorage::Oversize)
    }

    /// True for a deletion tombstone (path absent as of this snapshot).
    pub fn is_deleted(self) -> bool {
        matches!(self, SnapshotStorage::Deleted)
    }
}

/// A readable handle to a captured file's bytes: the storage class plus
/// the `blob_hash` that addresses the content under it. Only produced
/// for rows whose storage [`has_bytes`](SnapshotStorage::has_bytes)
/// (oxplow / git). The read seam (`oxplow_app`) switches on `storage`
/// to fetch from the blob store or the git odb.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotContentRef {
    pub storage: SnapshotStorage,
    pub hash: String,
}

fn row_to_snapshot(row: &rusqlite::Row<'_>) -> rusqlite::Result<FileSnapshot> {
    let id: i64 = row.get(0)?;
    let stream_id: i64 = row.get(1)?;
    let path: String = row.get(2)?;
    let blob_hash: Option<String> = row.get(3)?;
    let size_bytes: i64 = row.get(4)?;
    let captured_at: String = row.get(5)?;
    let storage: String = row.get(6)?;
    let snapshot_id: Option<i64> = row.get(7)?;
    let mtime_ms: Option<i64> = row.get(8)?;
    let content_hash: Option<String> = row.get(9)?;
    let map_err = |e: DomainError| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    };
    Ok(FileSnapshot {
        id,
        stream_id: StreamId::new(stream_id),
        path,
        blob_hash,
        size_bytes,
        captured_at: string_to_ts(&captured_at).map_err(map_err)?,
        storage: SnapshotStorage::from_db_str(&storage),
        snapshot_id,
        mtime_ms,
        content_hash,
    })
}

/// Aggregate created/modified/deleted counts for the file rows
/// captured under one snapshot. Derived by comparing each child
/// row's `blob_hash` to the most-recent prior row for the same
/// `(stream_id, path)`. Powers the Local History dashboard's
/// per-snapshot stats column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type, Default)]
pub struct SnapshotStats {
    #[specta(type = oxplow_domain::JsNumber)]
    pub created: i64,
    #[specta(type = oxplow_domain::JsNumber)]
    pub modified: i64,
    #[specta(type = oxplow_domain::JsNumber)]
    pub deleted: i64,
    #[specta(type = oxplow_domain::JsNumber)]
    pub total: i64,
}

/// `snapshot` row — one per `request_snapshot()` call that had
/// dirty files. Groups the `file_snapshot` rows captured in that
/// batch. See [[crates/oxplow-db/migrations/V1__baseline.sql]].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct Snapshot {
    #[specta(type = oxplow_domain::JsNumber)]
    pub id: i64,
    pub stream_id: StreamId,
    pub created_at: Timestamp,
    #[specta(type = oxplow_domain::JsNumber)]
    pub file_count: i64,
    /// The VCS revision this snapshot's tree equals (`git:<sha>`).
    /// Populated only when the workspace was clean at the head at
    /// capture time; `None` when it was dirty or isn't under version
    /// control. Not unique — several snapshots can share one revision
    /// when local history captures files the VCS doesn't track.
    #[specta(type = Option<String>)]
    pub revision: Option<Revision>,
    /// The branch the workspace was on when this snapshot was captured
    /// (e.g. `main`). `None` for a detached head or a
    /// directory not under version control.
    pub branch: Option<String>,
    /// Whole-tree identity: the xxh3-128 of the sorted manifest of
    /// the reconstructed tree ([`crate::snapshot_tree::manifest_hash`]).
    /// Two snapshots with equal `tree_hash` hold the same files. `None`
    /// on a snapshot taken without a reconstructed tree.
    pub tree_hash: Option<String>,
    /// What the take that CREATED this snapshot recorded (its first
    /// `snapshot_op`, P2.11): the snapshot it grew from — the "previous"
    /// a single-snapshot diff starts at — why it was taken, and whether
    /// it ran over its budget. `parent_snapshot_id` is `None` for a stream's
    /// first snapshot.
    #[specta(type = Option<oxplow_domain::JsNumber>)]
    pub parent_snapshot_id: Option<i64>,
    pub trigger: SnapshotTrigger,
    pub over_budget: bool,
}

/// Most-recent stat (hash + size + mtime) for a single path. The
/// startup sweep uses this to short-circuit the read+hash pass when
/// `(size_bytes, mtime_ms)` match the file on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct LatestStat {
    pub blob_hash: Option<String>,
    pub size_bytes: i64,
    pub mtime_ms: Option<i64>,
    pub storage: SnapshotStorage,
    /// The row's content identity when known : always for `oxplow`,
    /// lazily for `git`, never for `oversize`/`deleted`.
    pub content_hash: Option<String>,
}

/// Give the log's unhashed git rows of each object in the JSON map `?1`
/// (oid to content hash) its hash, seeking `file_snapshot_unhashed_git`
/// (V106): the rows still to hash, not the whole log.
const SET_GIT_CONTENT_HASH: &str =
    "WITH m(oid, hash) AS MATERIALIZED (SELECT key, value FROM json_each(?1))
     UPDATE file_snapshot SET content_hash = m.hash
       FROM m
      WHERE file_snapshot.storage = 'git'
        AND file_snapshot.content_hash IS NULL
        AND file_snapshot.blob_hash = m.oid";

/// The rows of a stream's (`?1`) tree whose snapshot part may yield to
/// their HEAD part ([`yield_to_head_tx`]).
const YIELDING: &str = "stream_id = ?1 AND file_snapshot_id IS NOT NULL AND head_oid IS NOT NULL";

/// Drop the snapshot part of each row of `stream`'s tree that has a HEAD
/// part and matches `also` (more SQL over `recorded_file`; `?3` is `path`):
/// the tree falls back to HEAD's file. The log keeps the path's rows, each
/// marked as no longer counting after snapshot `mark` (`yielded_after`), so a
/// tree at an earlier snapshot still reads them and a later one reads HEAD's
/// file ([`SqliteSnapshotStore::set_head_tree`]).
fn yield_to_head_tx(
    tx: &rusqlite::Transaction<'_>,
    stream: StreamId,
    mark: i64,
    also: &str,
    path: Option<&str>,
) -> rusqlite::Result<()> {
    let mark_sql = format!(
        "UPDATE file_snapshot SET yielded_after = ?2
          WHERE stream_id = ?1 AND yielded_after IS NULL
            AND path IN (SELECT path FROM recorded_file WHERE {YIELDING} {also})"
    );
    let clear_sql = format!(
        "UPDATE recorded_file SET
            file_snapshot_id = NULL, snapshot_id = NULL, storage = NULL, blob_hash = NULL,
            content_hash = NULL, size_bytes = NULL, mtime_ms = NULL
          WHERE {YIELDING} {also}"
    );
    for sql in [mark_sql, clear_sql] {
        let mut st = tx.prepare_cached(&sql)?;
        // `?2` (the mark) only where the statement sets it; `?3` (the path)
        // only where `also` names it.
        let args: [&dyn rusqlite::ToSql; 3] = [&stream.value(), &mark, &path];
        let n = st.parameter_count();
        st.execute(&args[..n])?;
    }
    Ok(())
}

/// The newest snapshot id: a change made now counts for snapshots after it
/// (`head_file_log.after_snapshot`, `file_snapshot.yielded_after`).
fn newest_snapshot_tx(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<i64> {
    tx.query_row("SELECT coalesce(max(id), 0) FROM snapshot", [], |r| {
        r.get(0)
    })
}

/// Log a change of `stream`'s HEAD part (`head_file_log`, V107).
fn log_head_change_tx(
    tx: &rusqlite::Transaction<'_>,
    stream: StreamId,
    path: &str,
    object: Option<(&str, Option<&str>)>,
    mark: i64,
    now: &str,
) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "INSERT INTO head_file_log (stream_id, path, oid, content_hash, after_snapshot, recorded_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![
        stream.value(),
        path,
        object.map(|o| o.0),
        object.and_then(|o| o.1),
        mark,
        now
    ])?;
    Ok(())
}

/// A path of a stream's HEAD part and the git object HEAD has there with
/// its content hash (when known), or `None` for a path HEAD no longer has
/// ([`SqliteSnapshotStore::set_head_tree`]).
pub type HeadChange = (String, Option<(String, Option<String>)>);

/// Paths bound per statement by [`SqliteSnapshotStore::latest_stat_for_paths`]
/// (SQLite's variable limit is 999 in old builds, 32766 in new).
const LATEST_STAT_BIND_CHUNK: usize = 500;

/// Each path's file in one stream (`?1`), read from `recorded_file` so the
/// cost follows the paths asked for, not the history: the log's latest row
/// of the path, else the object its HEAD has there (a worktree stream
/// records only what changed in it). Seeks the primary key.
const LATEST_STAT_SELECT: &str = "SELECT s.path,
            CASE WHEN s.file_snapshot_id IS NOT NULL THEN s.blob_hash ELSE s.head_oid END,
            coalesce(s.size_bytes, 0), s.mtime_ms,
            CASE WHEN s.file_snapshot_id IS NOT NULL THEN s.storage ELSE 'git' END,
            CASE WHEN s.file_snapshot_id IS NOT NULL THEN s.content_hash ELSE s.head_content_hash END
     FROM recorded_file s WHERE s.stream_id = ?1";

/// `?1` the stream, `?2..` the `n` paths.
fn latest_stat_for_paths_sql(n: usize) -> String {
    let marks = (0..n)
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(",");
    format!("{LATEST_STAT_SELECT} AND s.path IN ({marks})")
}

/// `?1` the stream, `?2` the first path, `?3` the first path past the range.
fn latest_stat_under_sql() -> String {
    format!("{LATEST_STAT_SELECT} AND s.path >= ?2 AND s.path < ?3")
}

/// A [`LatestStat`] row, as the lookups above select it.
fn latest_stat_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, LatestStat)> {
    let path: String = row.get(0)?;
    let storage = SnapshotStorage::from_db_str(&row.get::<_, String>(4)?);
    let blob_hash: Option<String> = row.get(1)?;
    let content_hash: Option<String> = row.get::<_, Option<String>>(5)?.or_else(|| {
        (storage == SnapshotStorage::Oxplow)
            .then(|| blob_hash.clone())
            .flatten()
    });
    Ok((
        path,
        LatestStat {
            blob_hash,
            size_bytes: row.get(2)?,
            mtime_ms: row.get(3)?,
            storage,
            content_hash,
        },
    ))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct FileSnapshot {
    #[specta(type = oxplow_domain::JsNumber)]
    pub id: i64,
    pub stream_id: StreamId,
    pub path: String,
    /// The storage ADDRESS: xxh3-128 (storage = oxplow) or git blob OID
    /// (storage = git); NULL for oversize / deleted rows. Compare
    /// [`Self::content_hash`], not this.
    pub blob_hash: Option<String>,
    #[specta(type = oxplow_domain::JsNumber)]
    pub size_bytes: i64,
    pub captured_at: Timestamp,
    /// Where the bytes live — see [`SnapshotStorage`]. Replaces the old
    /// `oversize: bool` field; deletion tombstones are
    /// `SnapshotStorage::Deleted`.
    pub storage: SnapshotStorage,
    /// `snapshot.id` this row was captured under, or `None` for a row not
    /// captured under a snapshot.
    #[specta(type = Option<oxplow_domain::JsNumber>)]
    pub snapshot_id: Option<i64>,
    /// File mtime in unix milliseconds at capture time. NULL for
    /// oversize and tombstone rows. The startup sweep
    /// uses `(size_bytes, mtime_ms)` as a fast equality check: if
    /// both match the current stat, the file is presumed unchanged
    /// and the bytes aren't re-read or re-hashed.
    #[specta(type = Option<oxplow_domain::JsNumber>)]
    pub mtime_ms: Option<i64>,
    /// The content identity: xxh3-128 of the bytes, whatever the
    /// storage class. `blob_hash` is only the address. [`capture_batch`]
    /// fills it from `blob_hash` for `oxplow` rows; `git` rows get it
    /// lazily ([`SqliteSnapshotStore::with_content_hasher`]).
    ///
    /// [`capture_batch`]: SqliteSnapshotStore::capture_batch
    pub content_hash: Option<String>,
}

/// One commit-stamped snapshot row — a point where a stream's worktree WAS
/// exactly a commit. The metric-ancestry resolver anchors dirty captures to
/// these.
#[derive(Debug, Clone, PartialEq)]
pub struct StampedSnapshot {
    /// The snapshot row id — captures reference it (`capture.snapshot_id`),
    /// and a capture's OWN snapshot being stamped is the primary anchor (the
    /// re-stamp flow leaves `created_at` BEFORE the captures that ran on it).
    pub id: i64,
    pub stream_id: i64,
    pub branch: Option<String>,
    /// The revision's id in its VCS (a commit sha) — the value part of
    /// `snapshot.revision`.
    pub commit: String,
    pub created_at: Timestamp,
}

/// A stream's (`?1`) tree at snapshot `?2`, as `file_snapshot` rows
/// ([`row_to_snapshot`]'s columns): each path's latest log row up to it that
/// still counted (not yielded to HEAD before it: `yielded_after`), else, in a
/// worktree whose log holds only what it changed, HEAD's file then
/// (`head_file_log`; a HEAD file reads as a `git` row with no id, snapshot or
/// size). A tombstone, or HEAD having no file there, drops the path.
/// Every log row that counts outranks every HEAD row. `/*one f*/` and
/// `/*one h*/` mark where [`tree_entry_at_conn`] narrows it to one path.
const TREE_AT: &str = "SELECT id, stream_id, path, blob_hash, size_bytes, captured_at, storage,
             snapshot_id, mtime_ms, content_hash
        FROM (
          SELECT c.*, ROW_NUMBER() OVER (
                   PARTITION BY c.path ORDER BY c.src DESC, c.ord DESC, c.seq DESC
                 ) AS rn
            FROM (
              SELECT f.id, f.stream_id, f.path, f.blob_hash, f.size_bytes, f.captured_at,
                     f.storage, f.snapshot_id, f.mtime_ms, f.content_hash,
                     1 AS src, f.snapshot_id AS ord, f.id AS seq
                FROM file_snapshot f
               WHERE f.stream_id = ?1 AND f.snapshot_id IS NOT NULL AND f.snapshot_id <= ?2
                 AND (f.yielded_after IS NULL OR f.yielded_after >= ?2)
                 /*one f*/
              UNION ALL
              SELECT 0, h.stream_id, h.path, h.oid, 0, h.recorded_at,
                     CASE WHEN h.oid IS NULL THEN 'deleted' ELSE 'git' END,
                     NULL, NULL, h.content_hash,
                     0, h.after_snapshot, h.id
                FROM head_file_log h
               WHERE h.stream_id = ?1 AND h.after_snapshot < ?2
                 /*one h*/
            ) c
        ) WHERE rn = 1 AND storage <> 'deleted'";

/// What HEAD changed in a stream's (`?1`) tree for snapshot `?3` since
/// `?2`: each path whose HEAD entry changed with `after_snapshot` in
/// `[?2, ?3)`, at its latest such entry, as a `git` row (a `deleted` one when
/// HEAD no longer has the file), unless a row of the stream's own log still
/// counts for it at `?3` (the tree reads that, which HEAD didn't change).
/// With `?2` the stream's previous snapshot, what changed at `?3` besides
/// its own rows ([`SqliteSnapshotStore::list_delta_files`]; the metric
/// fold's delta arm spells the same).
const HEAD_DELTA: &str = "SELECT 0, ?1, h.path, h.oid, 0, h.recorded_at,
             CASE WHEN h.oid IS NULL THEN 'deleted' ELSE 'git' END,
             NULL, NULL, h.content_hash
        FROM (
          SELECT h.*, ROW_NUMBER() OVER (
                   PARTITION BY h.path ORDER BY h.after_snapshot DESC, h.id DESC
                 ) AS rn
            FROM head_file_log h
           WHERE h.stream_id = ?1 AND h.after_snapshot >= ?2 AND h.after_snapshot < ?3
        ) h
       WHERE h.rn = 1
         AND NOT EXISTS (SELECT 1 FROM file_snapshot f
                          WHERE f.stream_id = ?1 AND f.path = h.path
                            AND f.snapshot_id IS NOT NULL AND f.snapshot_id <= ?3
                            AND (f.yielded_after IS NULL OR f.yielded_after >= ?3))";

/// The stream's (`?1`) snapshot before `?2`, or 0.
const PREVIOUS_SNAPSHOT: &str =
    "(SELECT coalesce(max(id), 0) FROM snapshot WHERE stream_id = ?1 AND id < ?2)";

/// [`HEAD_DELTA`] for `stream` at `to` since `since`.
fn head_delta_conn(
    conn: &rusqlite::Connection,
    stream: i64,
    since: i64,
    to: i64,
) -> rusqlite::Result<Vec<FileSnapshot>> {
    let mut stmt = conn.prepare_cached(HEAD_DELTA)?;
    let rows = stmt.query_map(params![stream, since, to], row_to_snapshot)?;
    rows.collect()
}

/// [`TREE_AT`] for one path (`?3`): what it reads as at the snapshot.
fn tree_entry_at_conn(
    conn: &rusqlite::Connection,
    snapshot_id: i64,
    path: &str,
) -> rusqlite::Result<Option<FileSnapshot>> {
    let Some(stream_id) = stream_of_snapshot(conn, snapshot_id)? else {
        return Ok(None);
    };
    let sql = TREE_AT
        .replace("/*one f*/", "AND f.path = ?3")
        .replace("/*one h*/", "AND h.path = ?3");
    conn.prepare_cached(&sql)?
        .query_row(params![stream_id, snapshot_id, path], row_to_snapshot)
        .optional()
}

/// `snapshot_id`'s stream, or `None` when there is no such snapshot.
fn stream_of_snapshot(
    conn: &rusqlite::Connection,
    snapshot_id: i64,
) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT stream_id FROM snapshot WHERE id = ?1",
        params![snapshot_id],
        |r| r.get(0),
    )
    .optional()
}

/// [`SqliteSnapshotStore::list_tree_files_at`] on a connection.
fn tree_files_at_conn(
    conn: &rusqlite::Connection,
    snapshot_id: i64,
) -> rusqlite::Result<Vec<FileSnapshot>> {
    let Some(stream_id) = stream_of_snapshot(conn, snapshot_id)? else {
        return Ok(Vec::new());
    };
    stream_files_at_conn(conn, stream_id, snapshot_id)
}

/// [`TREE_AT`] for `stream` at snapshot id `at`, which may be one not made
/// yet.
fn stream_files_at_conn(
    conn: &rusqlite::Connection,
    stream: i64,
    at: i64,
) -> rusqlite::Result<Vec<FileSnapshot>> {
    let mut stmt = conn.prepare_cached(&format!("{TREE_AT} ORDER BY path"))?;
    let rows = stmt.query_map(params![stream, at], row_to_snapshot)?;
    rows.collect()
}

/// [`TREE_AT`] for the paths starting with `prefix` (`?3 <= path < ?4`), in
/// path order. The range is on `path` in the log and in HEAD's rows alike,
/// so a prefix reads only those rows, not the stream's whole tree.
fn tree_files_under_conn(
    conn: &rusqlite::Connection,
    snapshot_id: i64,
    prefix: &str,
) -> rusqlite::Result<Vec<FileSnapshot>> {
    let Some(stream_id) = stream_of_snapshot(conn, snapshot_id)? else {
        return Ok(Vec::new());
    };
    // Every UTF-8 string that starts with `prefix` sorts below `prefix` and
    // the largest scalar value.
    let end = format!("{prefix}\u{10FFFF}");
    let sql = TREE_AT
        .replace("/*one f*/", "AND f.path >= ?3 AND f.path < ?4")
        .replace("/*one h*/", "AND h.path >= ?3 AND h.path < ?4");
    let mut stmt = conn.prepare_cached(&format!("{sql} ORDER BY path"))?;
    let rows = stmt.query_map(
        params![stream_id, snapshot_id, prefix, end],
        row_to_snapshot,
    )?;
    rows.collect()
}

fn tree_of(files: Vec<FileSnapshot>) -> SnapshotTree {
    files
        .into_iter()
        .map(|f| {
            (
                f.path,
                TreeEntry {
                    address: f.blob_hash,
                    storage: f.storage,
                    size_bytes: f.size_bytes,
                    mtime_ms: f.mtime_ms,
                    content_hash: f.content_hash,
                },
            )
        })
        .collect()
}

/// [`SqliteSnapshotStore::tree_at`] on a connection (also used inside
/// transactions that need the tree).
pub(crate) fn tree_at_conn(
    conn: &rusqlite::Connection,
    snapshot_id: i64,
) -> rusqlite::Result<SnapshotTree> {
    Ok(tree_of(tree_files_at_conn(conn, snapshot_id)?))
}

/// Insert `file_snapshot` rows, returning their ids in order. An `oxplow`
/// row's address IS its content hash, so `content_hash` is filled from
/// `blob_hash` when the caller didn't set it.
fn insert_rows_tx(
    conn: &rusqlite::Connection,
    rows: &[FileSnapshot],
) -> rusqlite::Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "INSERT INTO file_snapshot
           (stream_id, path, blob_hash, size_bytes, captured_at, storage,
            snapshot_id, mtime_ms, content_hash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?;
    let mut ids = Vec::with_capacity(rows.len());
    for snap in rows {
        let content_hash = snap.content_hash.clone().or_else(|| {
            (snap.storage == SnapshotStorage::Oxplow)
                .then(|| snap.blob_hash.clone())
                .flatten()
        });
        stmt.execute(params![
            snap.stream_id.value(),
            snap.path,
            snap.blob_hash,
            snap.size_bytes,
            ts_to_string(snap.captured_at),
            snap.storage.as_db_str(),
            snap.snapshot_id,
            snap.mtime_ms,
            content_hash,
        ])?;
        ids.push(conn.last_insert_rowid());
    }
    Ok(ids)
}

/// The snapshot the stream's worktree is at: the latest op's snapshot.
pub(crate) fn current_snapshot_tx(
    conn: &rusqlite::Connection,
    stream_id: StreamId,
) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT snapshot_id FROM snapshot_op WHERE stream_id = ?1 ORDER BY seq DESC LIMIT 1",
        params![stream_id.value()],
        |r| r.get(0),
    )
    .optional()
}

/// A stored revision column (`NULL` → `None`).
fn revision_col(row: &rusqlite::Row<'_>, i: usize) -> rusqlite::Result<Option<Revision>> {
    row.get::<_, Option<String>>(i)?
        .map(|s| {
            s.parse().map_err(|e: String| {
                rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, e.into())
            })
        })
        .transpose()
}

/// Point a snapshot at VCS revision `revision` and flip every file ref
/// pinned to it to that exact version, a removed row's waiting ones too.
fn stamp_revision_tx(
    conn: &rusqlite::Connection,
    snapshot_id: i64,
    revision: &Revision,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE snapshot SET revision = ?1 WHERE id = ?2",
        params![revision.to_string(), snapshot_id],
    )?;
    if let Revision::Vcs { rev, .. } = revision {
        for table in ["page_ref", "page_ref_removed"] {
            conn.execute(
                &format!(
                    "UPDATE {table} SET closest_vcs_rev = ?1, vcs_rev_exact = 1
                      WHERE local_snapshot_id = ?2"
                ),
                params![rev, snapshot_id],
            )?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_op_tx(
    conn: &rusqlite::Connection,
    stream_id: StreamId,
    snapshot_id: i64,
    parent: Option<i64>,
    trigger: SnapshotTrigger,
    anchors: (Option<ThreadId>, Option<i64>),
    elapsed_ms: u64,
    budget_ms: Option<u64>,
    file_count: u32,
    kept: (Option<&str>, bool, Option<&str>),
) -> rusqlite::Result<i64> {
    let over = budget_ms.is_some_and(|b| elapsed_ms > b);
    conn.execute(
        "INSERT INTO snapshot_op
           (stream_id, snapshot_id, parent_snapshot_id, trigger, thread_id, turn_id,
            at, elapsed_ms, budget_ms, over_budget, file_count, provider, contents, handle)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            stream_id.value(),
            snapshot_id,
            parent,
            trigger.as_db_str(),
            anchors.0.map(|t| t.value()),
            anchors.1,
            ts_to_string(Timestamp::now()),
            elapsed_ms as i64,
            budget_ms.map(|b| b as i64),
            over as i64,
            file_count as i64,
            kept.0,
            kept.1 as i64,
            kept.2,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// The tree a take's rows go over, read before the write lock is taken: the
/// stream's files as its next snapshot would have them with no rows of its
/// own (HEAD's moves since the last one included). Reading it under the lock
/// was 140 ms of the write on a 2.7k-file tree with 46k snapshot rows.
#[derive(Clone)]
struct ReadAhead {
    /// The stream's snapshot when it was read.
    parent: Option<i64>,
    head: HeadMark,
    tree: SnapshotTree,
}

/// Where a stream's HEAD part stood: the newest entry of `head_file_log`, and
/// the stream's last [`SqliteSnapshotStore::set_head_tree`] (one may only
/// yield rows to HEAD, and log no entry).
type HeadMark = (i64, Option<(String, String)>);

fn head_mark_conn(conn: &rusqlite::Connection, stream: StreamId) -> rusqlite::Result<HeadMark> {
    let newest = conn.query_row("SELECT coalesce(max(id), 0) FROM head_file_log", [], |r| {
        r.get(0)
    })?;
    let set = conn
        .query_row(
            "SELECT commit_oid, updated_at FROM recorded_file_head WHERE stream_id = ?1",
            [stream.value()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok((newest, set))
}

/// Whether `stream`'s HEAD part changed since its snapshot `since` (a
/// worktree's tree holds HEAD's files).
fn head_moved_since(
    conn: &rusqlite::Connection,
    stream: StreamId,
    since: i64,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM head_file_log
                         WHERE stream_id = ?1 AND after_snapshot >= ?2)
             OR EXISTS (SELECT 1 FROM file_snapshot
                         WHERE stream_id = ?1 AND yielded_after >= ?2)",
        params![stream.value(), since],
        |r| r.get(0),
    )
}

/// What `take` lays its rows over, or `None` when it has none and HEAD
/// didn't move since a snapshot: it makes none, and needs no tree.
fn read_ahead_conn(
    conn: &rusqlite::Connection,
    take: &TakeRecord,
) -> rusqlite::Result<Option<ReadAhead>> {
    let stream = take.stream_id;
    let parent = current_snapshot_tx(conn, stream)?;
    if take.rows.is_empty() {
        let moved = parent.map(|p| head_moved_since(conn, stream, p));
        if !moved.transpose()?.unwrap_or(false) {
            return Ok(None);
        }
    }
    Ok(Some(ReadAhead {
        parent,
        head: head_mark_conn(conn, stream)?,
        // Past every entry there is, as its snapshot's own id will be. The
        // newest snapshot's id says less: entries carry the ids of ones that
        // are gone, which are never used again.
        tree: tree_of(stream_files_at_conn(conn, stream.value(), i64::MAX)?),
    }))
}

/// The tree `rows` make over `parent`'s: each row replaces its path's entry,
/// a deleted one removes it. What [`tree_at_conn`] reads back once the rows
/// are stored under a newer snapshot.
fn overlay(mut tree: SnapshotTree, rows: &[FileSnapshot]) -> SnapshotTree {
    for r in rows {
        if r.storage == SnapshotStorage::Deleted {
            tree.remove(&r.path);
            continue;
        }
        // As `insert_rows_tx` stores it.
        let content_hash = r.content_hash.clone().or_else(|| {
            (r.storage == SnapshotStorage::Oxplow)
                .then(|| r.blob_hash.clone())
                .flatten()
        });
        tree.insert(
            r.path.clone(),
            TreeEntry {
                address: r.blob_hash.clone(),
                storage: r.storage,
                size_bytes: r.size_bytes,
                mtime_ms: r.mtime_ms,
                content_hash,
            },
        );
    }
    tree
}

/// The take's rows under snapshot `sid`.
fn rows_of(take: &TakeRecord, sid: i64) -> Vec<FileSnapshot> {
    take.rows
        .iter()
        .cloned()
        .map(|mut r| {
            r.snapshot_id = Some(sid);
            r
        })
        .collect()
}

fn insert_snapshot_tx(tx: &rusqlite::Connection, take: &TakeRecord) -> rusqlite::Result<i64> {
    tx.execute(
        "INSERT INTO snapshot (stream_id, created_at, branch, revision)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            take.stream_id.value(),
            ts_to_string(Timestamp::now()),
            take.branch,
            take.revision.as_ref().map(Revision::to_string),
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

/// Insert `rows` (already under their snapshot) with their change times and
/// git object ids.
fn store_rows_tx(
    tx: &rusqlite::Connection,
    take: &TakeRecord,
    rows: &[FileSnapshot],
) -> rusqlite::Result<()> {
    // By row id: a lookup by (snapshot, path) walks every row of the snapshot,
    // which for a first take of a big project is every file.
    let ids = insert_rows_tx(tx, rows)?;
    for (row, id) in rows.iter().zip(ids) {
        if let Some((first, last)) = take.changed_at.get(&row.path) {
            tx.execute(
                "UPDATE file_snapshot SET first_changed_at = ?2, last_changed_at = ?3
                  WHERE rowid = ?1",
                params![id, ts_to_string(*first), ts_to_string(*last)],
            )?;
        }
        let oid = match row.storage {
            SnapshotStorage::Git => row.blob_hash.as_ref(),
            _ => take.git_oids.get(&row.path),
        };
        if let Some(oid) = oid {
            tx.execute(
                "UPDATE file_snapshot SET git_oid = ?2 WHERE rowid = ?1",
                params![id, oid],
            )?;
        }
    }
    Ok(())
}

/// Rows one transaction stores, past which a take stores in batches: the
/// write slot is free between them for whoever else is waiting.
const TAKE_BATCH_ROWS: usize = 2_000;

fn record_take_tx(
    tx: &rusqlite::Connection,
    vocabulary: &Vocabulary,
    take: &TakeRecord,
    read_ahead: Option<ReadAhead>,
    stored: Option<i64>,
) -> Result<Option<TakeOutcome>, DomainError> {
    use crate::database::map_sql_err;
    let parent = current_snapshot_tx(tx, take.stream_id).map_err(map_sql_err)?;
    // A take with no rows is a new snapshot only when HEAD moved since the
    // last one: the tree changed though the worktree didn't.
    let head_moved = match parent {
        Some(p) => head_moved_since(tx, take.stream_id, p).map_err(map_sql_err)?,
        None => false,
    };
    let (snapshot_id, unchanged, file_count) = if take.rows.is_empty() && !head_moved {
        match parent {
            None => return Ok(None),
            Some(p) => (p, true, 0u32),
        }
    } else {
        // A take too big for one transaction stored its snapshot and rows
        // already (`record_take`); this one finishes it.
        let sid = match stored {
            Some(sid) => sid,
            None => {
                let sid = insert_snapshot_tx(tx, take).map_err(map_sql_err)?;
                let rows = rows_of(take, sid);
                store_rows_tx(tx, take, &rows).map_err(map_sql_err)?;
                sid
            }
        };
        let rows = rows_of(take, sid);
        // The tree read before the lock holds when no take landed since and
        // HEAD didn't move after it; otherwise it is read here.
        let head = head_mark_conn(tx, take.stream_id).map_err(map_sql_err)?;
        let tree = match read_ahead {
            Some(read) if read.parent == parent && read.head == head => overlay(read.tree, &rows),
            _ => tree_at_conn(tx, sid).map_err(map_sql_err)?,
        };
        let hash = manifest_hash(&tree);
        let parent_hash: Option<String> = match parent {
            Some(p) => tx
                .query_row(
                    "SELECT tree_hash FROM snapshot WHERE id = ?1",
                    params![p],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?
                .flatten(),
            None => None,
        };
        match parent {
            // Same files as the parent (e.g. a change and its revert
            // landing in one take): no new snapshot. Its rows go with it.
            // Not after HEAD moved: the same tree is then the worktree's rows
            // keeping its files over a new HEAD (`git reset --soft`), which
            // later trees need.
            Some(p) if parent_hash.as_deref() == Some(hash.as_str()) && !head_moved => {
                tx.execute("DELETE FROM snapshot WHERE id = ?1", params![sid])
                    .map_err(map_sql_err)?;
                (p, true, 0)
            }
            _ => {
                tx.execute(
                    "UPDATE snapshot SET tree_hash = ?2 WHERE id = ?1",
                    params![sid, hash],
                )
                .map_err(map_sql_err)?;
                // Its files: its own rows and what HEAD changed since.
                let from_head = if head_moved {
                    head_delta_conn(tx, take.stream_id.value(), parent.unwrap_or(0), sid)
                        .map_err(map_sql_err)?
                        .len()
                } else {
                    0
                };
                (sid, false, (rows.len() + from_head) as u32)
            }
        }
    };
    // An operation is a take that captured files. A request that found
    // nothing answers the current snapshot and logs none; a provider's mark
    // is the exception, since its handle names the state it marked.
    let op_seq = if unchanged && take.handle.is_none() {
        None
    } else {
        Some(
            insert_op_tx(
                tx,
                take.stream_id,
                snapshot_id,
                parent,
                take.trigger,
                (take.thread_id, take.turn_id),
                take.elapsed_ms,
                take.budget_ms,
                file_count,
                (
                    take.provider.as_deref(),
                    take.contents,
                    take.handle.as_deref(),
                ),
            )
            .map_err(map_sql_err)?,
        )
    };
    let over_budget = take.budget_ms.is_some_and(|b| take.elapsed_ms > b);
    // Whoever asked for a take waits on its event (a turn's checkpoint).
    // A request nobody is anchored to that found nothing is not a fact
    // about the worktree.
    let waited_on = take.thread_id.is_some() || take.turn_id.is_some();
    if unchanged && op_seq.is_none() && !waited_on {
        return Ok(Some(TakeOutcome {
            op_seq,
            snapshot_id,
            parent_snapshot_id: parent,
            unchanged,
            file_count,
            over_budget,
        }));
    }
    let stream = stream_uri(take.stream_id);
    let env = Envelope::typed::<SnapshotTaken>(
        take.source.clone(),
        &SnapshotTakenV3 {
            stream: take.stream_id.to_string(),
            snapshot: snapshot_id,
            parent,
            trigger: take.trigger,
            unchanged,
            file_count,
            elapsed_ms: take.elapsed_ms,
            budget_ms: take.budget_ms,
            over_budget,
        },
    )
    .with_anchors(Anchors {
        stream_id: Some(take.stream_id),
        thread_id: take.thread_id,
        turn_id: take.turn_id,
        snapshot_id: Some(snapshot_id),
        ..Anchors::default()
    })
    .with_subject([stream, snapshot_uri(snapshot_id)]);
    append_tx(tx, vocabulary, &env)?;
    Ok(Some(TakeOutcome {
        op_seq,
        snapshot_id,
        parent_snapshot_id: parent,
        unchanged,
        file_count,
        over_budget,
    }))
}

fn record_head_moved_tx(
    tx: &rusqlite::Connection,
    stream_id: StreamId,
    expected: i64,
    revision: &Revision,
) -> Result<Option<TakeOutcome>, DomainError> {
    use crate::database::map_sql_err;
    let sid = expected;
    if current_snapshot_tx(tx, stream_id).map_err(map_sql_err)? != Some(sid) {
        return Ok(None);
    }
    let from: Option<String> = tx
        .query_row(
            "SELECT revision FROM snapshot WHERE id = ?1",
            params![sid],
            |r| r.get(0),
        )
        .map_err(map_sql_err)?;
    if from.as_deref() == Some(revision.to_string().as_str()) {
        return Ok(None);
    }
    stamp_revision_tx(tx, sid, revision).map_err(map_sql_err)?;
    let op_seq = insert_op_tx(
        tx,
        stream_id,
        sid,
        Some(sid),
        SnapshotTrigger::HeadMoved,
        (None, None),
        0,
        None,
        0,
        (None, true, None),
    )
    .map_err(map_sql_err)?;
    Ok(Some(TakeOutcome {
        op_seq: Some(op_seq),
        snapshot_id: sid,
        parent_snapshot_id: Some(sid),
        unchanged: true,
        file_count: 0,
        over_budget: false,
    }))
}

fn row_to_op(row: &rusqlite::Row<'_>) -> rusqlite::Result<SnapshotOp> {
    let conv = |e: DomainError| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    };
    let trigger: String = row.get(4)?;
    let at: String = row.get(7)?;
    Ok(SnapshotOp {
        seq: row.get(0)?,
        stream_id: StreamId::new(row.get(1)?),
        snapshot_id: row.get(2)?,
        parent_snapshot_id: row.get(3)?,
        trigger: SnapshotTrigger::from_db_str(&trigger).ok_or_else(|| {
            conv(DomainError::Invalid(format!(
                "unknown snapshot trigger `{trigger}`"
            )))
        })?,
        thread_id: row.get::<_, Option<i64>>(5)?.map(ThreadId::new),
        turn_id: row.get(6)?,
        at: string_to_ts(&at).map_err(conv)?,
        elapsed_ms: row.get(8)?,
        budget_ms: row.get(9)?,
        over_budget: row.get::<_, i64>(10)? != 0,
        file_count: row.get(11)?,
        provider: row.get(12)?,
        contents: row.get::<_, i64>(13)? != 0,
        handle: row.get(14)?,
    })
}

/// One snapshot take, as [`SqliteSnapshotStore::record_take`] writes it.
#[derive(Debug, Clone)]
pub struct TakeRecord {
    pub stream_id: StreamId,
    /// The file rows the take captured (`snapshot_id` is filled in).
    /// Empty when nothing changed.
    pub rows: Vec<FileSnapshot>,
    pub trigger: SnapshotTrigger,
    pub thread_id: Option<ThreadId>,
    /// `agent_turn.id`, when the take belongs to a turn.
    pub turn_id: Option<i64>,
    /// The branch the workspace was on (recorded clean or dirty).
    pub branch: Option<String>,
    /// The head revision when the workspace was clean at the take.
    pub revision: Option<Revision>,
    pub elapsed_ms: u64,
    pub budget_ms: Option<u64>,
    /// The envelope `source` of `snapshot.taken` (`system:snapshot_capture`).
    pub source: String,
    /// The snapshot implementation that took it (its id); `None` when the
    /// caller names none.
    pub provider: Option<String>,
    /// Whether the take kept file contents (blobs) for its rows; `false`
    /// for a hashes-only take, whose reads answer "no contents".
    pub contents: bool,
    /// A snapshot provider's own name for the state it marked ;
    /// `None` for core's capture pipeline.
    pub handle: Option<String>,
    /// When the watcher first and last heard each row's path change since
    /// the previous take, by path. A row absent from it (the startup sweep,
    /// a file with no watcher event) has no change time.
    pub changed_at: std::collections::HashMap<String, (Timestamp, Timestamp)>,
    /// The git blob id of the bytes each oxplow-stored row captured, by
    /// path, so a row is comparable with a commit's blob without reading
    /// bytes. A git-backed row's address is its own; a row absent from the
    /// map (hashes-only, deleted, oversize) has none.
    pub git_oids: std::collections::HashMap<String, String>,
}

/// What a take recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeOutcome {
    /// The `snapshot_op.seq` of this take; `None` for a request that found
    /// nothing, which logs no operation.
    pub op_seq: Option<i64>,
    /// The snapshot the worktree is at after the take.
    pub snapshot_id: i64,
    pub parent_snapshot_id: Option<i64>,
    /// No new snapshot: nothing changed (or the tree equals the parent's).
    pub unchanged: bool,
    pub file_count: u32,
    pub over_budget: bool,
}

/// One row of the operation log (`snapshot_op`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SnapshotOp {
    #[specta(type = oxplow_domain::JsNumber)]
    pub seq: i64,
    pub stream_id: StreamId,
    #[specta(type = oxplow_domain::JsNumber)]
    pub snapshot_id: i64,
    #[specta(type = Option<oxplow_domain::JsNumber>)]
    pub parent_snapshot_id: Option<i64>,
    pub trigger: SnapshotTrigger,
    pub thread_id: Option<ThreadId>,
    #[specta(type = Option<oxplow_domain::JsNumber>)]
    pub turn_id: Option<i64>,
    pub at: Timestamp,
    #[specta(type = oxplow_domain::JsNumber)]
    pub elapsed_ms: i64,
    #[specta(type = Option<oxplow_domain::JsNumber>)]
    pub budget_ms: Option<i64>,
    pub over_budget: bool,
    #[specta(type = oxplow_domain::JsNumber)]
    pub file_count: i64,
    /// What took it; `None` for a take by core's capture pipeline.
    pub provider: Option<String>,
    /// Whether the take kept file contents (`false`: hashes only).
    pub contents: bool,
    /// The provider's name for the state it marked; `None` for a take
    /// by core's capture pipeline.
    pub handle: Option<String>,
}

#[derive(Clone)]
pub struct SqliteSnapshotStore {
    db: Database,
    content_hasher: Option<ContentHasher>,
    /// Validates the `snapshot.taken` / `vcs.head.moved` envelopes.
    vocabulary: VocabularyHandle,
}

impl SqliteSnapshotStore {
    pub fn new(db: Database) -> Self {
        Self::with_vocabulary(db, VocabularyHandle::core())
    }

    pub fn with_vocabulary(db: Database, vocabulary: VocabularyHandle) -> Self {
        Self {
            db,
            content_hasher: None,
            vocabulary,
        }
    }

    /// Record one take — the only production write path for snapshots
    /// (P2.2). In ONE transaction: the new `snapshot` row (with
    /// its branch, clean-tree commit and `tree_hash`), its file rows, the
    /// `snapshot_op` row and the `snapshot.taken` event. When `rows` is
    /// empty, or the resulting tree equals the parent's (`tree_hash`), no
    /// snapshot is created: the op points at the parent and the event
    /// says `unchanged`. `Ok(None)` only when the stream has no snapshot
    /// at all yet and nothing to record.
    pub async fn record_take(&self, take: TakeRecord) -> Result<Option<TakeOutcome>, DomainError> {
        let vocabulary = self.vocabulary.clone();
        let take = std::sync::Arc::new(take);
        let read_ahead = {
            let take = take.clone();
            self.db
                .read(move |conn| {
                    read_ahead_conn(conn, &take).map_err(crate::database::map_sql_err)
                })
                .await?
        };
        if take.rows.len() <= TAKE_BATCH_ROWS {
            return self
                .db
                .transaction(move |tx| {
                    record_take_tx(tx, &vocabulary.current(), &take, read_ahead.clone(), None)
                })
                .await;
        }
        // A big take (the first one of a big project): the snapshot, then
        // its rows in batches, then the rest. Nothing reads the snapshot
        // before its op is written, which only the last transaction does.
        let sid = {
            let take = take.clone();
            self.db
                .transaction(move |tx| {
                    insert_snapshot_tx(tx, &take).map_err(crate::database::map_sql_err)
                })
                .await?
        };
        let stored = async {
            let rows = std::sync::Arc::new(rows_of(&take, sid));
            for start in (0..rows.len()).step_by(TAKE_BATCH_ROWS) {
                let (take, rows) = (take.clone(), rows.clone());
                let end = (start + TAKE_BATCH_ROWS).min(rows.len());
                self.db
                    .transaction(move |tx| {
                        store_rows_tx(tx, &take, &rows[start..end])
                            .map_err(crate::database::map_sql_err)
                    })
                    .await?;
            }
            let take = take.clone();
            self.db
                .transaction(move |tx| {
                    record_take_tx(
                        tx,
                        &vocabulary.current(),
                        &take,
                        read_ahead.clone(),
                        Some(sid),
                    )
                })
                .await
        }
        .await;
        if stored.is_err() {
            // Rows with no op would stand as stored history.
            let _ = self
                .db
                .transaction(move |tx| {
                    tx.execute(
                        "DELETE FROM file_snapshot WHERE snapshot_id = ?1",
                        params![sid],
                    )
                    .map_err(crate::database::map_sql_err)?;
                    tx.execute("DELETE FROM snapshot WHERE id = ?1", params![sid])
                        .map_err(crate::database::map_sql_err)?;
                    Ok(())
                })
                .await;
        }
        stored
    }

    /// HEAD moved while the worktree was clean: re-stamp `snapshot_id` —
    /// the snapshot the caller saw the clean tree at — with `sha` (and
    /// every exact-pin file ref on it) and record a `head_moved` op, in one
    /// transaction. `Ok(None)` when the stream's current snapshot is no
    /// longer `snapshot_id` (a take landed since: stamping it would claim a
    /// dirty tree is the commit), or it already points at `sha`. The move
    /// itself is [`Self::log_head_moved`]'s.
    pub async fn record_head_moved(
        &self,
        stream_id: StreamId,
        snapshot_id: i64,
        revision: Revision,
    ) -> Result<Option<TakeOutcome>, DomainError> {
        self.db
            .transaction(move |tx| record_head_moved_tx(tx, stream_id, snapshot_id, &revision))
            .await
    }

    /// Log `vcs.head.moved`: `stream_id`'s HEAD moved from `from` to `to`
    /// (commit shas), whether or not the tree was clean. `snapshot` is the
    /// snapshot [`Self::record_head_moved`] re-stamped with it, when it did.
    pub async fn log_head_moved(
        &self,
        stream_id: StreamId,
        from: Option<String>,
        to: Option<String>,
        snapshot: Option<i64>,
        source: String,
    ) -> Result<(), DomainError> {
        let vocabulary = self.vocabulary.clone();
        self.db
            .transaction(move |tx| {
                let stream = stream_uri(stream_id);
                let mut subject = vec![stream];
                if let Some(snapshot) = snapshot {
                    subject.push(snapshot_uri(snapshot));
                }
                if let Some(to) = &to {
                    subject.push(commit_uri(to));
                }
                let env = Envelope::typed::<VcsHeadMoved>(
                    source.clone(),
                    &VcsHeadMovedV3 {
                        stream: stream_id.to_string(),
                        snapshot,
                        from: from.clone(),
                        to: to.clone(),
                    },
                )
                .with_anchors(Anchors {
                    stream_id: Some(stream_id),
                    snapshot_id: snapshot,
                    ..Anchors::default()
                })
                .with_subject(subject);
                append_tx(tx, &vocabulary.current(), &env)?;
                Ok(())
            })
            .await
    }

    /// The stream's operation log, newest first.
    pub async fn list_ops(
        &self,
        stream_id: StreamId,
        limit: usize,
    ) -> Result<Vec<SnapshotOp>, DomainError> {
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT seq, stream_id, snapshot_id, parent_snapshot_id, trigger, thread_id,
                            turn_id, at, elapsed_ms, budget_ms, over_budget, file_count,
                            provider, contents, handle
                       FROM snapshot_op WHERE stream_id = ?1
                      ORDER BY seq DESC LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![stream_id.value(), limit as i64], row_to_op)?;
                rows.collect()
            })
            .await
    }

    /// The op that CREATED `snapshot_id` (its first op), which carries the
    /// snapshot's parent and trigger.
    pub async fn op_for_snapshot(
        &self,
        snapshot_id: i64,
    ) -> Result<Option<SnapshotOp>, DomainError> {
        self.db
            .call(move |conn| {
                conn.query_row(
                    "SELECT seq, stream_id, snapshot_id, parent_snapshot_id, trigger, thread_id,
                            turn_id, at, elapsed_ms, budget_ms, over_budget, file_count,
                            provider, contents, handle
                       FROM snapshot_op WHERE snapshot_id = ?1 ORDER BY seq ASC LIMIT 1",
                    params![snapshot_id],
                    row_to_op,
                )
                .optional()
            })
            .await
    }

    /// When the row that `path` reads as at `snapshot_id` was captured by a
    /// take that kept no file contents ("Track changes only"): that take's
    /// snapshot and the provider that took it (`None` for an op that names
    /// none). `None` when the row's take kept contents (or there is no row),
    /// so a missing blob there means the bytes expired.
    pub async fn contentless_take_for_path(
        &self,
        snapshot_id: i64,
        path: &str,
    ) -> Result<Option<(i64, Option<String>)>, DomainError> {
        let path = path.to_string();
        self.db
            .call(move |conn| {
                // HEAD's file (a worktree's) is git's, never a take's.
                let Some(row) = tree_entry_at_conn(conn, snapshot_id, &path)? else {
                    return Ok(None);
                };
                let Some(taken) = row.snapshot_id else {
                    return Ok(None);
                };
                conn.query_row(
                    "SELECT o.snapshot_id, o.provider FROM snapshot_op o
                      WHERE o.seq = (SELECT min(seq) FROM snapshot_op WHERE snapshot_id = ?1)
                        AND o.contents = 0",
                    params![taken],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
            })
            .await
    }

    /// Supply the lazy git-content hasher (the app wires one over the git
    /// odb). Without one, an un-hashed git entry compares by `git:<oid>`
    /// only — conservative: the same bytes on the other side read as
    /// changed, never the reverse.
    pub fn with_content_hasher(mut self, hasher: ContentHasher) -> Self {
        self.content_hasher = Some(hasher);
        self
    }

    pub async fn capture(&self, snap: FileSnapshot) -> Result<i64, DomainError> {
        Ok(self.capture_batch(vec![snap]).await?[0])
    }

    /// **Fixture seeding** (tests): insert N `file_snapshot` rows in one
    /// transaction, returning their ids. Production takes go through
    /// [`Self::record_take`], which also writes the snapshot row, its op
    /// and `snapshot.taken` — rows written here have no op.
    pub async fn capture_batch(&self, snaps: Vec<FileSnapshot>) -> Result<Vec<i64>, DomainError> {
        if snaps.is_empty() {
            return Ok(Vec::new());
        }
        self.db
            .transaction(move |tx| insert_rows_tx(tx, &snaps).map_err(crate::database::map_sql_err))
            .await
    }

    /// **Fixture seeding** (tests): insert a bare `snapshot` row. A
    /// production take uses [`Self::record_take`].
    pub async fn create_snapshot(&self, stream_id: StreamId) -> Result<i64, DomainError> {
        let now = ts_to_string(Timestamp::now());
        self.db
            .call(move |conn| {
                conn.execute(
                    "INSERT INTO snapshot (stream_id, created_at) VALUES (?1, ?2)",
                    params![stream_id.value(), now],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .await
    }

    /// The VCS revision a snapshot's tree equals, if recorded.
    pub async fn get_snapshot_revision(
        &self,
        snapshot_id: i64,
    ) -> Result<Option<Revision>, DomainError> {
        self.db
            .call(move |conn| {
                conn.query_row(
                    "SELECT revision FROM snapshot WHERE id = ?1",
                    params![snapshot_id],
                    |row| revision_col(row, 0),
                )
                .optional()
                .map(|opt| opt.flatten())
            })
            .await
    }

    /// **Fixture seeding** (tests): pin a snapshot to a revision (with
    /// the exact-pin cascade). Production stamps a new snapshot in
    /// [`Self::record_take`] and a head move in [`Self::record_head_moved`].
    pub async fn set_snapshot_revision(
        &self,
        snapshot_id: i64,
        revision: Revision,
    ) -> Result<(), DomainError> {
        self.db
            .transaction(move |tx| {
                stamp_revision_tx(tx, snapshot_id, &revision).map_err(crate::database::map_sql_err)
            })
            .await
    }

    /// **Fixture seeding** (tests): set a snapshot's branch. Production
    /// records it in [`Self::record_take`].
    pub async fn set_snapshot_branch(
        &self,
        snapshot_id: i64,
        branch: String,
    ) -> Result<(), DomainError> {
        self.db
            .call(move |conn| {
                conn.execute(
                    "UPDATE snapshot SET branch = ?1 WHERE id = ?2",
                    params![branch, snapshot_id],
                )?;
                Ok(())
            })
            .await
    }

    /// Most recent `snapshot.id` for the stream. Returns `None` when
    /// no snapshots exist yet for the stream.
    pub async fn latest_snapshot_id_for_stream(
        &self,
        stream_id: StreamId,
    ) -> Result<Option<i64>, DomainError> {
        self.db
            .call(move |conn| latest_snapshot_id_for_stream_tx(conn, stream_id))
            .await
    }

    /// Snapshot rows for a stream, newest first.
    pub async fn list_snapshots_for_stream(
        &self,
        stream_id: StreamId,
        limit: usize,
    ) -> Result<Vec<Snapshot>, DomainError> {
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT s.id, s.stream_id, s.created_at,
                            (SELECT COUNT(*) FROM file_snapshot f
                             WHERE f.snapshot_id = s.id) AS file_count,
                            s.revision, s.branch, s.tree_hash,
                            op.parent_snapshot_id, op.trigger, COALESCE(op.over_budget, 0)
                     FROM snapshot s
                     LEFT JOIN snapshot_op op ON op.seq = (
                         SELECT MIN(o.seq) FROM snapshot_op o WHERE o.snapshot_id = s.id)
                     WHERE s.stream_id = ?1
                     ORDER BY s.created_at DESC, s.id DESC LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![stream_id.value(), limit as i64], |row| {
                    let id: i64 = row.get(0)?;
                    let stream_id: i64 = row.get(1)?;
                    let created_at: String = row.get(2)?;
                    let file_count: i64 = row.get(3)?;
                    let revision = revision_col(row, 4)?;
                    let branch: Option<String> = row.get(5)?;
                    let tree_hash: Option<String> = row.get(6)?;
                    let parent_snapshot_id: Option<i64> = row.get(7)?;
                    let trigger: String = row.get(8)?;
                    let over_budget: i64 = row.get(9)?;
                    let map_err = |e: DomainError| {
                        rusqlite::Error::FromSqlConversionFailure(
                            0,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    };
                    let trigger = SnapshotTrigger::from_db_str(&trigger).ok_or_else(|| {
                        rusqlite::Error::FromSqlConversionFailure(
                            8,
                            rusqlite::types::Type::Text,
                            format!("unknown snapshot trigger `{trigger}`").into(),
                        )
                    })?;
                    Ok(Snapshot {
                        id,
                        stream_id: StreamId::new(stream_id),
                        created_at: string_to_ts(&created_at).map_err(map_err)?,
                        file_count,
                        revision,
                        branch,
                        tree_hash,
                        parent_snapshot_id,
                        trigger,
                        over_budget: over_budget != 0,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// Every commit-stamped snapshot, oldest first — the metric fold's ancestry
    /// anchor points. A stamped snapshot means "this snapshot IS
    /// exactly that commit's tree" (stamped by the capture layer on a clean
    /// worktree, or re-stamped by the git-refs listener when a commit lands on
    /// an unchanged worktree), so the first same-stream, same-branch stamp
    /// at-or-after a dirty capture names the commit that ABSORBED its work.
    /// One row per commit the stream actually made — small by construction.
    pub async fn commit_stamped_snapshots(&self) -> Result<Vec<StampedSnapshot>, DomainError> {
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, stream_id, branch, substr(revision, instr(revision, ':') + 1), created_at
                       FROM snapshot
                      WHERE revision IS NOT NULL
                      ORDER BY created_at ASC, id ASC",
                )?;
                let rows = stmt.query_map([], |row| {
                    let created_at: String = row.get(4)?;
                    let map_err = |e: DomainError| {
                        rusqlite::Error::FromSqlConversionFailure(
                            0,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    };
                    Ok(StampedSnapshot {
                        id: row.get(0)?,
                        stream_id: row.get(1)?,
                        branch: row.get(2)?,
                        commit: row.get(3)?,
                        created_at: string_to_ts(&created_at).map_err(map_err)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            // Belt-and-braces: writes are canonical, so the SQL ORDER BY is chronological — but
            // "oldest first" is load-bearing for the resolver's
            // first-stamp-at-or-after search, so the parsed-value sort stays
            // as insurance against any stray non-canonical value.
            .map(|mut rows| {
                rows.sort_by_key(|r| (r.created_at, r.id));
                rows
            })
    }

    /// Created / modified / deleted counts for the rows captured under one
    /// snapshot, as `v_snapshot_file`'s `kind` says (one classifier): each
    /// row against the path's prior row, or the HEAD file a worktree's
    /// first row replaced, by content identity. A row whose bytes equal
    /// what it replaced isn't counted (nor in `total`).
    pub async fn stats_for_snapshot(&self, snapshot_id: i64) -> Result<SnapshotStats, DomainError> {
        self.db
            .call(move |conn| {
                conn.query_row(
                    "SELECT
                       COALESCE(SUM(kind = 'deleted'), 0),
                       COALESCE(SUM(kind = 'added'), 0),
                       COALESCE(SUM(kind = 'modified'), 0),
                       COUNT(*)
                     FROM v_snapshot_file WHERE snapshot_id = ?1 AND kind IS NOT NULL",
                    params![snapshot_id],
                    |row| {
                        Ok(SnapshotStats {
                            deleted: row.get(0)?,
                            created: row.get(1)?,
                            modified: row.get(2)?,
                            total: row.get(3)?,
                        })
                    },
                )
            })
            .await
    }

    /// The whole tree at `snapshot_id` ([`TREE_AT`]): each path's latest
    /// log row up to it that still counted, else, in a worktree, HEAD's file
    /// then. Deletion tombstones drop the path. Entries keep storage/address apart from content identity
    /// ([`TreeEntry`]); to compare two trees, run
    /// [`Self::resolve_for_compare`] first (or use [`Self::diff_snapshots`]).
    pub async fn tree_at(&self, snapshot_id: i64) -> Result<SnapshotTree, DomainError> {
        self.db
            .call(move |conn| tree_at_conn(conn, snapshot_id))
            .await
    }

    /// [`Self::tree_at`]'s entries for the paths starting with `prefix`: the
    /// same entries, read from only the rows under it (`""` is the whole
    /// tree).
    pub async fn tree_at_prefix(
        &self,
        snapshot_id: i64,
        prefix: &str,
    ) -> Result<SnapshotTree, DomainError> {
        let prefix = prefix.to_string();
        self.db
            .call(move |conn| Ok(tree_of(tree_files_under_conn(conn, snapshot_id, &prefix)?)))
            .await
    }

    /// Make two trees comparable: hash (lazily, once, persisted) every
    /// un-hashed git entry that sits opposite an entry with a different
    /// identity — the only case where the OID-vs-xxh3 split could call
    /// equal bytes different. Paths equal by identity, or present on one
    /// side only, never need it, so a clean git baseline is not re-read.
    /// Without a hasher this is a no-op (conservative).
    pub async fn resolve_for_compare(
        &self,
        before: &mut SnapshotTree,
        after: &mut SnapshotTree,
    ) -> Result<(), DomainError> {
        let Some(hasher) = self.content_hasher.clone() else {
            return Ok(());
        };
        let mut oids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for (path, a) in after.iter() {
            let Some(b) = before.get(path) else { continue };
            if a.identity() == b.identity() {
                continue;
            }
            for e in [a, b] {
                if e.needs_content_hash() {
                    if let Some(oid) = &e.address {
                        oids.insert(oid.clone());
                    }
                }
            }
        }
        if oids.is_empty() {
            return Ok(());
        }
        let hashed: Vec<(String, String)> = tokio::task::spawn_blocking(move || {
            oids.into_iter()
                .filter_map(|oid| hasher(&oid).map(|h| (oid, h)))
                .collect()
        })
        .await
        .map_err(|e| DomainError::Storage(format!("content hash task: {e}")))?;
        if hashed.is_empty() {
            return Ok(());
        }
        let by_oid: std::collections::HashMap<String, String> = hashed.iter().cloned().collect();
        for tree in [&mut *before, &mut *after] {
            for e in tree.values_mut() {
                if e.needs_content_hash() {
                    if let Some(h) = e.address.as_ref().and_then(|oid| by_oid.get(oid)) {
                        e.content_hash = Some(h.clone());
                    }
                }
            }
        }
        self.set_git_content_hashes(hashed).await
    }

    /// The content hash of each git object in `oids`: from the object map
    /// (`git_blob_hash`, V99) when any stream or row had it hashed, else
    /// hashed now, once, and kept there and on every git row with that
    /// address ([`Self::set_git_content_hashes`]). An object the hasher
    /// can't read (gone after a history rewrite), or one not known without
    /// a hasher, is absent from the answer.
    pub async fn git_content_hashes(
        &self,
        oids: Vec<String>,
    ) -> Result<std::collections::HashMap<String, String>, DomainError> {
        if oids.is_empty() {
            return Ok(Default::default());
        }
        let asked = oids.clone();
        let mut known: std::collections::HashMap<String, String> = self
            .db
            .read(move |tx| {
                let mut st = tx
                    .prepare_cached("SELECT content_hash FROM git_blob_hash WHERE oid = ?1")
                    .map_err(crate::database::map_sql_err)?;
                let mut known = std::collections::HashMap::new();
                for oid in asked {
                    let hash: Option<String> = st
                        .query_row([&oid], |r| r.get(0))
                        .optional()
                        .map_err(crate::database::map_sql_err)?;
                    if let Some(hash) = hash {
                        known.insert(oid, hash);
                    }
                }
                Ok(known)
            })
            .await?;
        let missing: Vec<String> = oids
            .into_iter()
            .filter(|o| !known.contains_key(o))
            .collect();
        let Some(hasher) = self.content_hasher.clone() else {
            return Ok(known);
        };
        if missing.is_empty() {
            return Ok(known);
        }
        let hashed: Vec<(String, String)> = tokio::task::spawn_blocking(move || {
            missing
                .into_iter()
                .filter_map(|oid| hasher(&oid).map(|h| (oid, h)))
                .collect()
        })
        .await
        .map_err(|e| DomainError::Storage(format!("content hash task: {e}")))?;
        known.extend(hashed.iter().cloned());
        self.set_git_content_hashes(hashed).await?;
        Ok(known)
    }

    /// Persist content hashes for git-backed rows, by OID. An OID names
    /// its bytes forever, so every row with that address gets the hash.
    /// One statement for the whole set: `blob_hash` has no index, so a
    /// statement per OID would read the log once per OID.
    async fn set_git_content_hashes(
        &self,
        hashed: Vec<(String, String)>,
    ) -> Result<(), DomainError> {
        if hashed.is_empty() {
            return Ok(());
        }
        let by_oid: std::collections::HashMap<String, String> = hashed.into_iter().collect();
        let json = serde_json::to_string(&by_oid)
            .map_err(|e| DomainError::Storage(format!("content hashes: {e}")))?;
        self.db
            .transaction(move |tx| {
                // The map materialized, so SQLite indexes it: json_each has
                // no key lookup, and each unhashed git row would read it
                // whole.
                tx.execute(
                    "INSERT OR IGNORE INTO git_blob_hash (oid, content_hash)
                     SELECT key, value FROM json_each(?1)",
                    params![json],
                )
                .map_err(crate::database::map_sql_err)?;
                tx.execute(SET_GIT_CONTENT_HASH, params![json])
                    .map_err(crate::database::map_sql_err)?;
                // A HEAD part written before its object could be hashed.
                tx.execute(
                    "WITH m(oid, hash) AS MATERIALIZED (SELECT key, value FROM json_each(?1))
                     UPDATE recorded_file SET head_content_hash = m.hash
                       FROM m
                      WHERE recorded_file.head_content_hash IS NULL
                        AND recorded_file.head_oid = m.oid",
                    params![json],
                )
                .map_err(crate::database::map_sql_err)?;
                // ...and its history's entry (`head_file_log_unhashed`).
                tx.execute(
                    "WITH m(oid, hash) AS MATERIALIZED (SELECT key, value FROM json_each(?1))
                     UPDATE head_file_log SET content_hash = m.hash
                       FROM m
                      WHERE head_file_log.content_hash IS NULL
                        AND head_file_log.oid = m.oid",
                    params![json],
                )
                .map_err(crate::database::map_sql_err)?;
                Ok(())
            })
            .await
    }

    /// Content diff between two snapshots via the shared
    /// [`oxplow_domain::diff_trees`], comparing content identity (never a
    /// storage address). `from = None` ⇒ everything in `to` is added.
    pub async fn diff_snapshots(
        &self,
        from: Option<i64>,
        to: i64,
    ) -> Result<Vec<FileChange>, DomainError> {
        let mut before = match from {
            Some(f) => self.tree_at(f).await?,
            None => SnapshotTree::new(),
        };
        let mut after = self.tree_at(to).await?;
        self.resolve_for_compare(&mut before, &mut after).await?;
        Ok(diff_trees(&identities(&before), &identities(&after)))
    }

    /// `snapshot_id`'s `tree_hash`: two snapshots with the same one hold
    /// the same files. `None` when it has none recorded.
    pub async fn tree_hash(&self, snapshot_id: i64) -> Result<Option<String>, DomainError> {
        self.db
            .call(move |conn| {
                conn.query_row(
                    "SELECT tree_hash FROM snapshot WHERE id = ?1",
                    params![snapshot_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()
                .map(Option::flatten)
            })
            .await
    }

    /// Compute and store `snapshot.tree_hash` for `snapshot_id` from its
    /// reconstructed tree. Returns the hash.
    pub async fn set_tree_hash(&self, snapshot_id: i64) -> Result<String, DomainError> {
        self.db
            .call(move |conn| {
                let hash = manifest_hash(&tree_at_conn(conn, snapshot_id)?);
                conn.execute(
                    "UPDATE snapshot SET tree_hash = ?2 WHERE id = ?1",
                    params![snapshot_id, hash],
                )?;
                Ok(hash)
            })
            .await
    }

    pub async fn list_files_for_snapshot(
        &self,
        snapshot_id: i64,
    ) -> Result<Vec<FileSnapshot>, DomainError> {
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, stream_id, path, blob_hash, size_bytes, captured_at, storage,
                            snapshot_id, mtime_ms, content_hash
                     FROM file_snapshot WHERE snapshot_id = ?1 ORDER BY id ASC",
                )?;
                let rows = stmt.query_map(params![snapshot_id], row_to_snapshot)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// What changed at `snapshot_id`: its own rows, and in a worktree the
    /// files HEAD changed since the stream's previous snapshot ([`HEAD_DELTA`]),
    /// tombstones included — a metric's incremental scan.
    pub async fn list_delta_files(
        &self,
        snapshot_id: i64,
    ) -> Result<Vec<FileSnapshot>, DomainError> {
        self.db
            .call(move |conn| {
                let Some(stream) = stream_of_snapshot(conn, snapshot_id)? else {
                    return Ok(Vec::new());
                };
                let mut stmt = conn.prepare_cached(
                    "SELECT id, stream_id, path, blob_hash, size_bytes, captured_at, storage,
                            snapshot_id, mtime_ms, content_hash
                     FROM file_snapshot WHERE snapshot_id = ?1 ORDER BY id ASC",
                )?;
                let mut rows = stmt
                    .query_map(params![snapshot_id], row_to_snapshot)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let since: i64 = conn.query_row(
                    &format!("SELECT {PREVIOUS_SNAPSHOT}"),
                    params![stream, snapshot_id],
                    |r| r.get(0),
                )?;
                rows.extend(head_delta_conn(conn, stream, since, snapshot_id)?);
                Ok(rows)
            })
            .await
    }

    /// The files recorded since `after` (exclusive) up to `to`, each at its
    /// latest row in that span — what an incremental scan would have seen
    /// had it run on every snapshot between (a paced collector's deferred
    /// run) — and in a worktree what HEAD changed in that span
    /// ([`HEAD_DELTA`]). Deletions included, as a snapshot's own rows are.
    pub async fn list_span_files(
        &self,
        after: i64,
        to: i64,
    ) -> Result<Vec<FileSnapshot>, DomainError> {
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, stream_id, path, blob_hash, size_bytes, captured_at, storage,
                            snapshot_id, mtime_ms, content_hash
                     FROM (
                        SELECT f.id, f.stream_id, f.path, f.blob_hash, f.size_bytes, f.captured_at,
                               f.storage, f.snapshot_id, f.mtime_ms, f.content_hash,
                               ROW_NUMBER() OVER (
                                 PARTITION BY f.path ORDER BY f.snapshot_id DESC, f.id DESC
                               ) AS rn
                        FROM file_snapshot f
                        WHERE f.stream_id = (SELECT stream_id FROM snapshot WHERE id = ?2)
                          AND f.snapshot_id > ?1 AND f.snapshot_id <= ?2
                     ) WHERE rn = 1
                     ORDER BY id ASC",
                )?;
                let mut rows = stmt
                    .query_map(params![after, to], row_to_snapshot)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                if let Some(stream) = stream_of_snapshot(conn, to)? {
                    rows.extend(head_delta_conn(conn, stream, after, to)?);
                }
                Ok(rows)
            })
            .await
    }

    /// The whole tree at `snapshot_id` as rows ([`TREE_AT`]; the same tree as
    /// [`Self::tree_at`]): each path's latest log row that still counted,
    /// else, in a worktree, HEAD's file then (a `git` row with id 0 and no
    /// size). Content-addressable via `blob_hash`/`storage`, though the
    /// snapshot itself lists only a delta. The full gauge sweep builds its
    /// corpus from this.
    pub async fn list_tree_files_at(
        &self,
        snapshot_id: i64,
    ) -> Result<Vec<FileSnapshot>, DomainError> {
        self.db
            .call(move |conn| tree_files_at_conn(conn, snapshot_id))
            .await
    }

    pub async fn get(&self, id: i64) -> Result<Option<FileSnapshot>, DomainError> {
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, stream_id, path, blob_hash, size_bytes, captured_at, storage, snapshot_id, mtime_ms, content_hash
                     FROM file_snapshot WHERE id = ?1",
                )?;
                let mut rows = stmt.query_map(params![id], row_to_snapshot)?;
                rows.next().transpose()
            })
            .await
    }

    pub async fn list_for_stream(
        &self,
        stream_id: StreamId,
        limit: usize,
    ) -> Result<Vec<FileSnapshot>, DomainError> {
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, stream_id, path, blob_hash, size_bytes, captured_at, storage, snapshot_id, mtime_ms, content_hash
                     FROM file_snapshot WHERE stream_id = ?1
                     ORDER BY captured_at DESC, id DESC LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![stream_id.value(), limit as i64], row_to_snapshot)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// Most recent row's stat and identity per path **in one stream**. Used
    /// by the startup sweep (when `(size, mtime)` matches, the bytes are
    /// presumed identical and not re-read) and by capture (a re-captured
    /// path whose content equals its latest row writes no new row).
    /// `mtime_ms` is `None` for oversize and tombstone rows. Another stream's rows are a
    /// different worktree's history and never count here.
    pub async fn latest_stat_per_path(
        &self,
        stream_id: StreamId,
    ) -> Result<std::collections::HashMap<String, LatestStat>, DomainError> {
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare_cached(LATEST_STAT_SELECT)?;
                let rows = stmt.query_map(params![stream_id.value()], latest_stat_row)?;
                rows.collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()
            })
            .await
    }

    /// [`Self::latest_stat_per_path`] for only `paths` (those with no row
    /// are absent). A capture of a few changed files asks for these and
    /// no others, so its cost follows the change, not the history. The
    /// bind list is chunked to stay under SQLite's variable limit.
    pub async fn latest_stat_for_paths(
        &self,
        stream_id: StreamId,
        paths: &[String],
    ) -> Result<std::collections::HashMap<String, LatestStat>, DomainError> {
        if paths.is_empty() {
            return Ok(Default::default());
        }
        let paths = paths.to_vec();
        self.db
            .call(move |conn| {
                let mut out = std::collections::HashMap::new();
                for chunk in paths.chunks(LATEST_STAT_BIND_CHUNK) {
                    let mut stmt = conn.prepare_cached(&latest_stat_for_paths_sql(chunk.len()))?;
                    let args = std::iter::once(rusqlite::types::Value::Integer(stream_id.value()))
                        .chain(
                            chunk
                                .iter()
                                .map(|p| rusqlite::types::Value::Text(p.clone())),
                        );
                    let rows = stmt.query_map(rusqlite::params_from_iter(args), latest_stat_row)?;
                    for row in rows {
                        let (path, stat) = row?;
                        out.insert(path, stat);
                    }
                }
                Ok(out)
            })
            .await
    }

    /// [`Self::latest_stat_per_path`] for the paths under one directory
    /// (`dir` from the worktree root, with or without a trailing `/`;
    /// empty: all of them). A range on `path`, so it seeks the
    /// `(stream_id, path)` index: `a/` and below, never `a-b/` or `a0/`.
    pub async fn latest_stat_under(
        &self,
        stream_id: StreamId,
        dir: &str,
    ) -> Result<std::collections::HashMap<String, LatestStat>, DomainError> {
        let dir = dir.trim_end_matches('/');
        if dir.is_empty() {
            return self.latest_stat_per_path(stream_id).await;
        }
        // Every path under `dir/` sorts from `dir/` up to, not including,
        // `dir0` (`0` is the character after `/`).
        let (low, high) = (format!("{dir}/"), format!("{dir}0"));
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare_cached(&latest_stat_under_sql())?;
                let rows =
                    stmt.query_map(params![stream_id.value(), low, high], latest_stat_row)?;
                rows.collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()
            })
            .await
    }

    /// The commit `stream`'s HEAD part is from; `None` when it has none.
    pub async fn head_commit(&self, stream: StreamId) -> Result<Option<String>, DomainError> {
        self.db
            .read(move |tx| {
                tx.query_row(
                    "SELECT commit_oid FROM recorded_file_head WHERE stream_id = ?1",
                    [stream.value()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(crate::database::map_sql_err)
            })
            .await
    }

    /// The commit `stream`'s HEAD part is from, and its files (path to git
    /// object). `None` when it has none (the primary stream, whose log
    /// holds every file; a worktree not yet reconciled).
    pub async fn head_tree(
        &self,
        stream: StreamId,
    ) -> Result<Option<(String, std::collections::HashMap<String, String>)>, DomainError> {
        self.db
            .read(move |tx| {
                let commit: Option<String> = tx
                    .query_row(
                        "SELECT commit_oid FROM recorded_file_head WHERE stream_id = ?1",
                        [stream.value()],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(crate::database::map_sql_err)?;
                let Some(commit) = commit else {
                    return Ok(None);
                };
                let mut st = tx
                    .prepare_cached(
                        "SELECT path, head_oid FROM recorded_file
                          WHERE stream_id = ?1 AND head_oid IS NOT NULL",
                    )
                    .map_err(crate::database::map_sql_err)?;
                let files = st
                    .query_map([stream.value()], |r| Ok((r.get(0)?, r.get(1)?)))
                    .and_then(|rows| rows.collect())
                    .map_err(crate::database::map_sql_err)?;
                Ok(Some((commit, files)))
            })
            .await
    }

    /// Move `stream`'s HEAD part to `commit`: each change is a path and the
    /// object HEAD now has there with its content hash, or `None` for a path
    /// HEAD no longer has; paths not named keep theirs. Logs
    /// `stream.head_tree_changed` when a path moved, in the same
    /// transaction.
    ///
    /// A row of the stream's log whose file is HEAD's stops counting: the
    /// tree falls back to HEAD's file, and the log keeps the row. That is
    /// each snapshot part whose object or content equals its HEAD file's,
    /// and each of `yielded` (paths whose file on disk the caller found is
    /// already the new HEAD's, though the row says otherwise: what a merge
    /// brought). So a take compares them with HEAD, and records nothing for
    /// what HEAD brought.
    pub async fn set_head_tree(
        &self,
        stream: StreamId,
        commit: String,
        changes: Vec<HeadChange>,
        yielded: Vec<String>,
    ) -> Result<(), DomainError> {
        let now = ts_to_string(Timestamp::now());
        let vocabulary = self.vocabulary.clone();
        self.db
            .transaction(move |tx| {
                let mut set = tx
                    .prepare_cached(
                        "INSERT INTO recorded_file (stream_id, path, name, head_oid, head_content_hash)
                         VALUES (?1, ?2, substr(?2, length(rtrim(?2, replace(?2, '/', ''))) + 1), ?3, ?4)
                         ON CONFLICT (stream_id, path) DO UPDATE SET
                             head_oid = excluded.head_oid,
                             head_content_hash = excluded.head_content_hash",
                    )
                    .map_err(crate::database::map_sql_err)?;
                let mut unset = tx
                    .prepare_cached(
                        "UPDATE recorded_file SET head_oid = NULL, head_content_hash = NULL
                          WHERE stream_id = ?1 AND path = ?2",
                    )
                    .map_err(crate::database::map_sql_err)?;
                let mark = newest_snapshot_tx(tx).map_err(crate::database::map_sql_err)?;
                for (path, object) in &changes {
                    match object {
                        Some((oid, hash)) => set.execute(params![stream.value(), path, oid, hash]),
                        None => unset.execute(params![stream.value(), path]),
                    }
                    .map_err(crate::database::map_sql_err)?;
                    let object = object.as_ref().map(|(oid, hash)| (oid.as_str(), hash.as_deref()));
                    log_head_change_tx(tx, stream, path, object, mark, &now)
                        .map_err(crate::database::map_sql_err)?;
                }
                for path in &yielded {
                    yield_to_head_tx(tx, stream, mark, "AND path = ?3", Some(path))
                        .map_err(crate::database::map_sql_err)?;
                }
                yield_to_head_tx(
                    tx,
                    stream,
                    mark,
                    "AND ((storage = 'git' AND blob_hash = head_oid)
                          OR (content_hash IS NOT NULL AND content_hash = head_content_hash))",
                    None,
                )
                .map_err(crate::database::map_sql_err)?;
                tx.execute(
                    "DELETE FROM recorded_file
                      WHERE stream_id = ?1 AND file_snapshot_id IS NULL AND head_oid IS NULL",
                    [stream.value()],
                )
                .map_err(crate::database::map_sql_err)?;
                tx.execute(
                    "INSERT INTO recorded_file_head (stream_id, commit_oid, updated_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT (stream_id) DO UPDATE SET
                         commit_oid = excluded.commit_oid, updated_at = excluded.updated_at",
                    params![stream.value(), commit, now],
                )
                .map_err(crate::database::map_sql_err)?;
                if !changes.is_empty() {
                    let env = Envelope::typed::<StreamHeadTreeChanged>(
                        "system:tree-head",
                        &StreamHeadTreeChangedV1 {
                            stream: stream.to_string(),
                            commit: commit.clone(),
                            changed: changes.len() as u32,
                        },
                    )
                    .with_anchors(Anchors {
                        stream_id: Some(stream),
                        ..Anchors::default()
                    })
                    .with_subject(vec![stream_uri(stream)]);
                    append_tx(tx, &vocabulary.current(), &env)?;
                }
                Ok(())
            })
            .await
    }

    /// Drop `stream`'s HEAD part (archived, or no commit): its tree is what
    /// it recorded.
    pub async fn clear_head_tree(&self, stream: StreamId) -> Result<(), DomainError> {
        let now = ts_to_string(Timestamp::now());
        self.db
            .transaction(move |tx| {
                let mark = newest_snapshot_tx(tx).map_err(crate::database::map_sql_err)?;
                tx.execute(
                    "INSERT INTO head_file_log (stream_id, path, oid, content_hash, after_snapshot, recorded_at)
                     SELECT stream_id, path, NULL, NULL, ?2, ?3 FROM recorded_file
                      WHERE stream_id = ?1 AND head_oid IS NOT NULL",
                    params![stream.value(), mark, now],
                )
                .map_err(crate::database::map_sql_err)?;
                tx.execute(
                    "UPDATE recorded_file SET head_oid = NULL, head_content_hash = NULL
                      WHERE stream_id = ?1 AND head_oid IS NOT NULL",
                    [stream.value()],
                )
                .map_err(crate::database::map_sql_err)?;
                tx.execute(
                    "DELETE FROM recorded_file
                      WHERE stream_id = ?1 AND file_snapshot_id IS NULL AND head_oid IS NULL",
                    [stream.value()],
                )
                .map_err(crate::database::map_sql_err)?;
                tx.execute(
                    "DELETE FROM recorded_file_head WHERE stream_id = ?1",
                    [stream.value()],
                )
                .map_err(crate::database::map_sql_err)?;
                Ok(())
            })
            .await
    }

    /// Distinct non-null `blob_hash` values referenced by any row.
    /// Used by blob GC to decide which on-disk content is still live.
    /// Test-only: rewrite the oldest row for `path` to a given
    /// `captured_at`. Lets cleanup tests construct rows that fall
    /// outside a retention window without time-traveling the clock.
    #[doc(hidden)]
    pub async fn backdate_for_test(self: std::sync::Arc<Self>, path: &str, ts: Timestamp) {
        let path = path.to_string();
        self.db
            .call(move |conn| {
                conn.execute(
                    "UPDATE file_snapshot SET captured_at = ?1
                     WHERE id = (SELECT MIN(id) FROM file_snapshot WHERE path = ?2)",
                    params![ts_to_string(ts), path],
                )?;
                Ok(())
            })
            .await
            .expect("backdate_for_test snapshot update");
    }

    /// Delete snapshot rows whose `captured_at` is older than
    /// `cutoff`, except the most-recent row per path (so every
    /// file keeps at least one history entry no matter how old).
    /// Returns the number of rows deleted.
    /// The blob hashes the daily cleanup must KEEP on disk: every row inside
    /// the retention window, plus each `(stream, path)`'s newest row at ANY
    /// age — so every worktree's current tree stays viewable/rollbackable
    /// forever. Every other hash is content the cleanup may expire.
    ///
    /// The ROWS are never deleted: retention's job is bounding the
    /// on-disk file copies, and the records are a different thing — durable
    /// facts other subsystems replay (the per-path metric fold derives each
    /// capture's RESTATED SET from them, and the ancestry anchors ride the
    /// parent `snapshot` rows). Rows weigh bytes; blobs weigh megabytes.
    /// Deleting rows to save disk was aiming at the wrong mass, and it rotted
    /// the fold's inputs out from under durable captures.
    pub async fn retained_blob_hashes(
        &self,
        cutoff: Timestamp,
    ) -> Result<std::collections::HashSet<String>, DomainError> {
        let cutoff_str = ts_to_string(cutoff);
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT blob_hash FROM file_snapshot
                      WHERE blob_hash IS NOT NULL AND captured_at >= ?1
                     UNION
                     SELECT blob_hash FROM recorded_file
                      WHERE blob_hash IS NOT NULL",
                )?;
                let rows = stmt.query_map(params![cutoff_str], |row| row.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<std::collections::HashSet<_>>>()
            })
            .await
    }

    pub async fn list_for_path(&self, path: &str) -> Result<Vec<FileSnapshot>, DomainError> {
        let path = path.to_string();
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, stream_id, path, blob_hash, size_bytes, captured_at, storage, snapshot_id, mtime_ms, content_hash
                     FROM file_snapshot WHERE path = ?1 ORDER BY captured_at DESC, id DESC",
                )?;
                let rows = stmt.query_map(params![path], row_to_snapshot)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// A readable content handle for `path` as it is in the tree at
    /// `snapshot_id` ([`TREE_AT`]: its log row, or in a worktree HEAD's file
    /// then). `Ok(None)` when the file was absent, deleted, or oversize (no
    /// readable bytes) there. [`SnapshotContentRef::storage`] tells the
    /// caller where to read the bytes from (oxplow blob store vs git odb).
    pub async fn content_ref_for_path(
        &self,
        snapshot_id: i64,
        path: &str,
    ) -> Result<Option<SnapshotContentRef>, DomainError> {
        let path = path.to_string();
        self.db
            .call(move |conn| {
                Ok(tree_entry_at_conn(conn, snapshot_id, &path)?.and_then(|f| {
                    match (f.storage.has_bytes(), f.blob_hash) {
                        (true, Some(hash)) => Some(SnapshotContentRef {
                            storage: f.storage,
                            hash,
                        }),
                        _ => None,
                    }
                }))
            })
            .await
    }
}

/// Most recent `snapshot.id` for the stream, read on the caller's
/// connection; `None` when the stream has no snapshot yet.
pub fn latest_snapshot_id_for_stream_tx(
    conn: &rusqlite::Connection,
    stream_id: StreamId,
) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT id FROM snapshot WHERE stream_id = ?1
         ORDER BY created_at DESC, id DESC LIMIT 1",
        params![stream_id.value()],
        |row| row.get(0),
    )
    .optional()
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxplow_domain::ChangeStatus;

    #[test]
    fn timestamps_serialize_in_the_canonical_fixed_width_form() {
        // . Every `ORDER BY … _at` in this store compares these strings
        // lexicographically, and the trimmed RFC-3339 the `time` crate emits
        // inverts same-second neighbors ("…20.5Z" > "…20.51Z"). A whole-second
        // value is the deterministic trap: trimmed form has NO fraction.
        assert_eq!(
            ts_to_string(Timestamp::from_unix_ms(1_000)),
            "1970-01-01T00:00:01.000000Z",
            "fixed 6-digit fraction, always 27 chars"
        );
        assert_eq!(ts_to_string(Timestamp::from_unix_ms(1_500)).len(), 27);
    }

    /// Seed a stream + snapshots + file_snapshot rows for diff tests.
    /// `rows`: (snapshot_id, path, blob_hash, oversize).
    async fn seed_snapshots(db: &Database, rows: &[(i64, &str, Option<&str>, bool)]) {
        let snaps: std::collections::BTreeSet<i64> = rows.iter().map(|(s, ..)| *s).collect();
        let rows: Vec<(i64, String, Option<String>, bool)> = rows
            .iter()
            .map(|(s, p, h, o)| (*s, p.to_string(), h.map(|s| s.to_string()), *o))
            .collect();
        let db = db.clone();
        db.call(move |conn| {
            conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
            conn.execute(
                "INSERT INTO streams
                       (id, kind, title, branch, branch_ref, branch_source,
                        worktree_path, created_at, updated_at)
                     VALUES (1,'primary','s','main','refs/heads/main','origin',
                             '/tmp','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                [],
            )?;
            for sid in &snaps {
                conn.execute(
                    "INSERT INTO snapshot (id, stream_id, created_at)
                         VALUES (?1, 1, '2026-01-01T00:00:00Z')",
                    params![sid],
                )?;
            }
            for (sid, path, hash, oversize) in &rows {
                // Map the legacy (oversize bool, hash) test tuple onto the
                // explicit storage class: oversize → oversize; no-hash →
                // deletion tombstone; otherwise oxplow.
                let storage = if *oversize {
                    "oversize"
                } else if hash.is_none() {
                    "deleted"
                } else {
                    "oxplow"
                };
                conn.execute(
                    "INSERT INTO file_snapshot
                           (stream_id, path, blob_hash, size_bytes, captured_at,
                            storage, snapshot_id, mtime_ms, content_hash)
                         VALUES (1, ?1, ?2, 10, '2026-01-01T00:00:00Z', ?3, ?4, 1,
                                 CASE WHEN ?3 = 'oxplow' THEN ?2 END)",
                    params![path, hash, storage, sid],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn content_ref_for_path_returns_latest_at_or_before_snapshot() {
        let db = Database::in_memory();
        let store = SqliteSnapshotStore::new(db.clone());
        // snap 1: a.txt=hA, b.txt=hB
        // snap 2: a.txt=hA2 (modified), b.txt deleted (NULL hash, oversize=0)
        // snap 3: c.txt=hC (new)
        seed_snapshots(
            &db,
            &[
                (1, "a.txt", Some("hA"), false),
                (1, "b.txt", Some("hB"), false),
                (2, "a.txt", Some("hA2"), false),
                (2, "b.txt", None, false), // deletion row
                (3, "c.txt", Some("hC"), false),
            ],
        )
        .await;

        // At snap 1: a.txt has hA, b.txt has hB, c.txt absent
        assert_eq!(
            store
                .content_ref_for_path(1, "a.txt")
                .await
                .unwrap()
                .map(|r| r.hash),
            Some("hA".into())
        );
        assert_eq!(
            store
                .content_ref_for_path(1, "b.txt")
                .await
                .unwrap()
                .map(|r| r.hash),
            Some("hB".into())
        );
        assert_eq!(
            store
                .content_ref_for_path(1, "c.txt")
                .await
                .unwrap()
                .map(|r| r.hash),
            None
        );

        // At snap 2: a.txt updated, b.txt deleted, c.txt still absent
        assert_eq!(
            store
                .content_ref_for_path(2, "a.txt")
                .await
                .unwrap()
                .map(|r| r.hash),
            Some("hA2".into())
        );
        assert_eq!(
            store
                .content_ref_for_path(2, "b.txt")
                .await
                .unwrap()
                .map(|r| r.hash),
            None
        );
        assert_eq!(
            store
                .content_ref_for_path(2, "c.txt")
                .await
                .unwrap()
                .map(|r| r.hash),
            None
        );

        // At snap 3: c.txt now present, a.txt still hA2 from snap 2
        assert_eq!(
            store
                .content_ref_for_path(3, "a.txt")
                .await
                .unwrap()
                .map(|r| r.hash),
            Some("hA2".into())
        );
        assert_eq!(
            store
                .content_ref_for_path(3, "c.txt")
                .await
                .unwrap()
                .map(|r| r.hash),
            Some("hC".into())
        );
    }

    #[tokio::test]
    async fn content_ref_for_path_returns_none_for_oversize() {
        let db = Database::in_memory();
        let store = SqliteSnapshotStore::new(db.clone());
        seed_snapshots(&db, &[(1, "big.bin", None, true)]).await;
        assert_eq!(
            store
                .content_ref_for_path(1, "big.bin")
                .await
                .unwrap()
                .map(|r| r.hash),
            None
        );
    }

    #[tokio::test]
    async fn content_ref_for_path_returns_none_for_unknown_snapshot() {
        let db = Database::in_memory();
        let store = SqliteSnapshotStore::new(db);
        assert_eq!(
            store
                .content_ref_for_path(999, "a.txt")
                .await
                .unwrap()
                .map(|r| r.hash),
            None
        );
    }

    #[tokio::test]
    async fn tree_at_reconstructs_latest_row_per_path() {
        let db = Database::in_memory();
        let store = SqliteSnapshotStore::new(db.clone());
        seed_snapshots(
            &db,
            &[
                (1, "a.txt", Some("hA"), false),
                (1, "b.txt", Some("hB"), false),
                (2, "a.txt", Some("hA2"), false), // a modified at snap 2
                (2, "c.txt", Some("hC"), false),  // c added at snap 2
            ],
        )
        .await;

        let t1 = store.tree_at(1).await.unwrap();
        assert_eq!(
            t1.get("a.txt").map(TreeEntry::identity).as_deref(),
            Some("hA")
        );
        assert_eq!(
            t1.get("b.txt").map(TreeEntry::identity).as_deref(),
            Some("hB")
        );
        assert!(!t1.contains_key("c.txt"));

        let t2 = store.tree_at(2).await.unwrap();
        // b carries forward (no row at snap 2); a is the newer hash.
        assert_eq!(
            t2.get("a.txt").map(TreeEntry::identity).as_deref(),
            Some("hA2")
        );
        assert_eq!(
            t2.get("b.txt").map(TreeEntry::identity).as_deref(),
            Some("hB")
        );
        assert_eq!(
            t2.get("c.txt").map(TreeEntry::identity).as_deref(),
            Some("hC")
        );
    }

    /// A prefix keeps only the paths that start with it: the same entries
    /// the whole tree has there, a deleted one still dropped.
    #[tokio::test]
    async fn tree_at_prefix_is_the_whole_trees_paths_under_a_prefix() {
        let db = Database::in_memory();
        let store = SqliteSnapshotStore::new(db.clone());
        seed_snapshots(
            &db,
            &[
                (1, "src/a.rs", Some("hA"), false),
                (1, "src/lib/b.rs", Some("hB"), false),
                (1, "srcx/c.rs", Some("hC"), false),
                (1, "docs/d.md", Some("hD"), false),
                (2, "src/lib/b.rs", Some("hB2"), false),
                (2, "src/a.rs", None, false),
            ],
        )
        .await;
        for (snap, prefix) in [
            (1, "src/"),
            (2, "src/"),
            (2, "src/lib/"),
            (1, ""),
            (1, "zz"),
        ] {
            let whole = store.tree_at(snap).await.unwrap();
            let want: Vec<_> = whole
                .iter()
                .filter(|(p, _)| p.starts_with(prefix))
                .map(|(p, e)| (p.clone(), e.identity()))
                .collect();
            let got: Vec<_> = store
                .tree_at_prefix(snap, prefix)
                .await
                .unwrap()
                .iter()
                .map(|(p, e)| (p.clone(), e.identity()))
                .collect();
            assert_eq!(got, want, "snapshot {snap}, prefix {prefix:?}");
        }
        let src = store.tree_at_prefix(1, "src/").await.unwrap();
        assert_eq!(src.keys().collect::<Vec<_>>(), ["src/a.rs", "src/lib/b.rs"]);
    }

    #[tokio::test]
    async fn diff_snapshots_classifies_and_omits_noops() {
        let db = Database::in_memory();
        let store = SqliteSnapshotStore::new(db.clone());
        seed_snapshots(
            &db,
            &[
                (1, "a.txt", Some("hA"), false),
                (1, "b.txt", Some("hB"), false),
                (2, "a.txt", Some("hA2"), false), // modified
                (2, "c.txt", Some("hC"), false),  // added
                (3, "a.txt", Some("hA2"), false), // no-op rewrite (same hash)
                (4, "b.txt", None, false),        // deletion row
            ],
        )
        .await;

        let d12 = store.diff_snapshots(Some(1), 2).await.unwrap();
        assert_eq!(
            d12,
            vec![
                FileChange {
                    path: "a.txt".into(),
                    status: ChangeStatus::Modified
                },
                FileChange {
                    path: "c.txt".into(),
                    status: ChangeStatus::Added
                },
            ]
        );

        // snap 2 -> 3 is a byte-identical rewrite of a.txt: no change.
        assert!(store.diff_snapshots(Some(2), 3).await.unwrap().is_empty());

        // b.txt deleted by snap 4.
        let d14 = store.diff_snapshots(Some(1), 4).await.unwrap();
        assert!(d14.contains(&FileChange {
            path: "b.txt".into(),
            status: ChangeStatus::Deleted
        }));

        // from = None ⇒ everything in `to` is added.
        let d_none = store.diff_snapshots(None, 1).await.unwrap();
        assert_eq!(d_none.len(), 2);
        assert!(d_none.iter().all(|c| c.status == ChangeStatus::Added));
    }

    /// One typed row for [`seed_typed`].
    struct Seed<'a> {
        snapshot: i64,
        stream: i64,
        path: &'a str,
        storage: &'a str,
        blob: Option<&'a str>,
        content: Option<&'a str>,
    }

    /// `(snapshot, stream, path, storage, blob_hash, content_hash)`.
    fn seed<'a>(
        snapshot: i64,
        stream: i64,
        path: &'a str,
        storage: &'a str,
        blob: Option<&'a str>,
        content: Option<&'a str>,
    ) -> Seed<'a> {
        Seed {
            snapshot,
            stream,
            path,
            storage,
            blob,
            content,
        }
    }

    /// Insert typed snapshot rows (streams and snapshot rows as needed).
    async fn seed_typed(db: &Database, rows: &[Seed<'_>]) {
        let sql: Vec<(i64, i64, [Option<String>; 4])> = rows
            .iter()
            .map(|r| {
                (
                    r.snapshot,
                    r.stream,
                    [
                        Some(r.path.to_string()),
                        Some(r.storage.to_string()),
                        r.blob.map(str::to_string),
                        r.content.map(str::to_string),
                    ],
                )
            })
            .collect();
        db.call(move |conn| {
            for (sn, st, [path, storage, blob, content]) in &sql {
                conn.execute(
                    "INSERT OR IGNORE INTO streams
                       (id, kind, title, branch, branch_ref, branch_source,
                        worktree_path, created_at, updated_at)
                     VALUES (?1,'worktree','s','b','refs/heads/b','origin',
                             '/tmp','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                    params![st],
                )?;
                conn.execute(
                    "INSERT OR IGNORE INTO snapshot (id, stream_id, created_at)
                     VALUES (?1, ?2, '2026-01-01T00:00:00Z')",
                    params![sn, st],
                )?;
                conn.execute(
                    "INSERT INTO file_snapshot
                       (stream_id, path, blob_hash, size_bytes, captured_at,
                        storage, snapshot_id, mtime_ms, content_hash)
                     VALUES (?1, ?2, ?3, 10, '2026-01-01T00:00:00Z', ?4, ?5, 1, ?6)",
                    params![st, path, blob, storage, sn, content],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    }

    fn oid(c: char) -> String {
        std::iter::repeat_n(c, 40).collect()
    }

    #[tokio::test]
    async fn the_same_bytes_as_git_and_oxplow_rows_diff_as_unchanged() {
        // . Snapshot 1 recorded a.txt from the git odb (address = OID,
        // content not hashed yet); snapshot 2 re-captured the same bytes
        // into the blob store (address = content = xxh3 "x1").
        let db = Database::in_memory();
        let o = oid('a');
        seed_typed(
            &db,
            &[
                seed(1, 1, "a.txt", "git", Some(&o), None),
                seed(1, 1, "b.txt", "git", Some(&oid('b')), None),
                seed(2, 1, "a.txt", "oxplow", Some("x1"), Some("x1")),
            ],
        )
        .await;
        // Without a hasher the comparison is conservative: modified.
        let bare = SqliteSnapshotStore::new(db.clone());
        assert_eq!(
            bare.diff_snapshots(Some(1), 2).await.unwrap(),
            vec![FileChange {
                path: "a.txt".into(),
                status: ChangeStatus::Modified
            }]
        );
        // With the hasher (OID → xxh3 of the blob) they are the same bytes.
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = calls.clone();
        let o2 = o.clone();
        let store = SqliteSnapshotStore::new(db.clone()).with_content_hasher(std::sync::Arc::new(
            move |q: &str| {
                seen.lock().unwrap().push(q.to_string());
                (q == o2).then(|| "x1".to_string())
            },
        ));
        assert!(store.diff_snapshots(Some(1), 2).await.unwrap().is_empty());
        // Only the path that looked different was hashed (b.txt was not read).
        assert_eq!(*calls.lock().unwrap(), vec![o.clone()]);
        // …and the hash is persisted: the next compare needs no hasher.
        assert!(bare.diff_snapshots(Some(1), 2).await.unwrap().is_empty());
        let t1 = bare.tree_at(1).await.unwrap();
        assert_eq!(t1["a.txt"].content_hash.as_deref(), Some("x1"));
        assert_eq!(t1["a.txt"].address.as_deref(), Some(o.as_str()));
        assert_eq!(t1["a.txt"].storage, SnapshotStorage::Git);
        assert_eq!(t1["b.txt"].identity(), format!("git:{}", oid('b')));
    }

    #[tokio::test]
    async fn stats_ignore_rows_whose_content_did_not_change() {
        let db = Database::in_memory();
        seed_typed(
            &db,
            &[
                seed(1, 1, "same.txt", "oxplow", Some("s1"), Some("s1")),
                seed(1, 1, "edit.txt", "oxplow", Some("e1"), Some("e1")),
                seed(1, 1, "gone.txt", "oxplow", Some("g1"), Some("g1")),
                seed(2, 1, "same.txt", "oxplow", Some("s1"), Some("s1")), // touched, same bytes
                seed(2, 1, "edit.txt", "oxplow", Some("e2"), Some("e2")),
                seed(2, 1, "gone.txt", "deleted", None, None),
                seed(2, 1, "new.txt", "oxplow", Some("n1"), Some("n1")),
            ],
        )
        .await;
        let store = SqliteSnapshotStore::new(db);
        assert_eq!(
            store.stats_for_snapshot(2).await.unwrap(),
            SnapshotStats {
                created: 1,
                modified: 1,
                deleted: 1,
                total: 3
            }
        );
    }

    #[tokio::test]
    async fn latest_stat_per_path_is_scoped_to_one_stream() {
        let db = Database::in_memory();
        seed_typed(
            &db,
            &[
                seed(1, 1, "a.txt", "oxplow", Some("a1"), Some("a1")),
                seed(2, 2, "a.txt", "oxplow", Some("a2"), Some("a2")),
                seed(3, 2, "only2.txt", "git", Some(&oid('c')), None),
            ],
        )
        .await;
        let store = SqliteSnapshotStore::new(db);
        let s1 = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        assert_eq!(s1.len(), 1);
        assert_eq!(s1["a.txt"].content_hash.as_deref(), Some("a1"));
        let s2 = store.latest_stat_per_path(StreamId::new(2)).await.unwrap();
        assert_eq!(s2["a.txt"].content_hash.as_deref(), Some("a2"));
        assert_eq!(s2["only2.txt"].storage, SnapshotStorage::Git);
        assert_eq!(s2["only2.txt"].content_hash, None);
    }

    /// Two streams, history on several paths, a deleted one, and directory
    /// names that share a prefix (`a/`, `a-b/`, `a0/`, `ab/`).
    async fn lookup_store() -> SqliteSnapshotStore {
        let db = Database::in_memory();
        seed_typed(
            &db,
            &[
                seed(1, 1, "a/x.txt", "oxplow", Some("x1"), Some("x1")),
                seed(1, 1, "a/sub/y.txt", "oxplow", Some("y1"), Some("y1")),
                seed(1, 1, "a-b/x.txt", "oxplow", Some("ab1"), Some("ab1")),
                seed(1, 1, "a0/x.txt", "oxplow", Some("a01"), Some("a01")),
                seed(1, 1, "ab/x.txt", "oxplow", Some("abx1"), Some("abx1")),
                seed(1, 1, "top.txt", "oxplow", Some("t1"), Some("t1")),
                seed(1, 1, "gone.txt", "oxplow", Some("g1"), Some("g1")),
                seed(2, 1, "a/x.txt", "oxplow", Some("x2"), Some("x2")),
                seed(2, 1, "gone.txt", "deleted", None, None),
                seed(3, 1, "a/x.txt", "oxplow", Some("x3"), Some("x3")),
                seed(3, 2, "a/x.txt", "oxplow", Some("other"), Some("other")),
                seed(
                    3,
                    2,
                    "top.txt",
                    "oxplow",
                    Some("other-top"),
                    Some("other-top"),
                ),
            ],
        )
        .await;
        SqliteSnapshotStore::new(db)
    }

    fn sorted_keys(m: &std::collections::HashMap<String, LatestStat>) -> Vec<&str> {
        let mut k: Vec<&str> = m.keys().map(String::as_str).collect();
        k.sort();
        k
    }

    #[tokio::test]
    async fn latest_stat_for_paths_returns_the_latest_row_of_only_those_paths() {
        let store = lookup_store().await;
        let paths = ["a/x.txt", "gone.txt", "never-seen.txt"].map(String::from);
        let got = store
            .latest_stat_for_paths(StreamId::new(1), &paths)
            .await
            .unwrap();
        assert_eq!(sorted_keys(&got), vec!["a/x.txt", "gone.txt"]);
        assert_eq!(got["a/x.txt"].content_hash.as_deref(), Some("x3"));
        // A deleted path comes back as its tombstone, like the whole-stream read.
        assert_eq!(got["gone.txt"].storage, SnapshotStorage::Deleted);
        // Another stream's rows never count.
        let other = store
            .latest_stat_for_paths(StreamId::new(2), &paths)
            .await
            .unwrap();
        assert_eq!(sorted_keys(&other), vec!["a/x.txt"]);
        assert_eq!(other["a/x.txt"].content_hash.as_deref(), Some("other"));
        // No paths, no rows.
        assert!(store
            .latest_stat_for_paths(StreamId::new(1), &[])
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn latest_stat_for_paths_chunks_a_large_set_and_agrees_with_the_whole_read() {
        let store = lookup_store().await;
        let all = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        // Far more paths than one statement may bind; the real ones are at the ends.
        let mut paths: Vec<String> = (0..70_000).map(|i| format!("missing/{i}")).collect();
        paths.extend(all.keys().cloned());
        let got = store
            .latest_stat_for_paths(StreamId::new(1), &paths)
            .await
            .unwrap();
        assert_eq!(got, all);
    }

    #[tokio::test]
    async fn latest_stat_under_returns_one_directory_and_not_its_prefix_siblings() {
        let store = lookup_store().await;
        let got = store
            .latest_stat_under(StreamId::new(1), "a")
            .await
            .unwrap();
        // `a/` and below only: not `a-b/`, `a0/`, `ab/`, nor a root file.
        assert_eq!(sorted_keys(&got), vec!["a/sub/y.txt", "a/x.txt"]);
        assert_eq!(got["a/x.txt"].content_hash.as_deref(), Some("x3"));
        // A trailing slash names the same directory.
        let slash = store
            .latest_stat_under(StreamId::new(1), "a/")
            .await
            .unwrap();
        assert_eq!(slash, got);
        // A nested directory.
        let sub = store
            .latest_stat_under(StreamId::new(1), "a/sub")
            .await
            .unwrap();
        assert_eq!(sorted_keys(&sub), vec!["a/sub/y.txt"]);
        // Scoped to its stream.
        let other = store
            .latest_stat_under(StreamId::new(2), "a")
            .await
            .unwrap();
        assert_eq!(sorted_keys(&other), vec!["a/x.txt"]);
        assert_eq!(other["a/x.txt"].content_hash.as_deref(), Some("other"));
        // Nothing there.
        assert!(store
            .latest_stat_under(StreamId::new(1), "nope")
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn latest_stat_under_the_root_is_the_whole_stream_with_deleted_rows() {
        let store = lookup_store().await;
        let all = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        let root = store.latest_stat_under(StreamId::new(1), "").await.unwrap();
        assert_eq!(root, all);
        assert_eq!(root["gone.txt"].storage, SnapshotStorage::Deleted);
    }

    /// `(stream, path, storage, content hash, blob, row id, name:size:mtime:snapshot)`.
    type LatestRow = (
        i64,
        String,
        String,
        Option<String>,
        Option<String>,
        i64,
        String,
    );

    /// The log's latest row per (stream, path), as `recorded_file`'s snapshot part must hold
    /// it: `(stream, path, storage, content hash, blob, row id)`, sorted.
    fn log_latest(db: &Database) -> Vec<LatestRow> {
        let conn = db.conn().unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT f.stream_id, f.path, f.storage,
                        coalesce(f.content_hash, CASE WHEN f.storage = 'oxplow' THEN f.blob_hash END),
                        f.blob_hash, f.id,
                        substr(f.path, length(rtrim(f.path, replace(f.path, '/', ''))) + 1)
                          || ':' || f.size_bytes || ':' || coalesce(f.mtime_ms, '-')
                          || ':' || coalesce(f.snapshot_id, '-')
                 FROM file_snapshot f
                 JOIN (SELECT stream_id, path, max(id) AS id FROM file_snapshot GROUP BY stream_id, path) m
                   ON m.id = f.id
                 ORDER BY 1, 2",
            )
            .unwrap();
        stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn latest_table(db: &Database) -> Vec<LatestRow> {
        let conn = db.conn().unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT stream_id, path, storage, content_hash, blob_hash, file_snapshot_id,
                        name || ':' || size_bytes || ':' || coalesce(mtime_ms, '-')
                          || ':' || coalesce(snapshot_id, '-')
                 FROM recorded_file WHERE file_snapshot_id IS NOT NULL ORDER BY 1, 2",
            )
            .unwrap();
        stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    /// `recorded_file`'s snapshot part is the log's latest row per (stream, path) whatever
    /// writes the log — a take, a capture, a raw insert, a tombstone, a
    /// git row's content hash filled in later, a row deleted — because the
    /// log's own triggers keep it, so no writer can leave it behind.
    #[tokio::test]
    async fn the_latest_table_is_the_logs_latest_row_per_path() {
        let db = Database::in_memory();
        let paths = ["a.rs", "b.rs", "dir/c.ts", "dir/d.json"];
        // A fixed pseudo-random walk over streams, paths and storages.
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        for snap in 1..=40_i64 {
            let stream = 1 + next(3) as i64;
            let mut rows = Vec::new();
            for _ in 0..(1 + next(3)) {
                let path = paths[next(paths.len() as u64) as usize];
                let blob = format!("h{}", next(5));
                let seeded = match next(4) {
                    0 => seed(snap, stream, path, "deleted", None, None),
                    1 => seed(
                        snap,
                        stream,
                        path,
                        "git",
                        Some(Box::leak(blob.into_boxed_str())),
                        None,
                    ),
                    _ => {
                        let b: &'static str = Box::leak(blob.into_boxed_str());
                        seed(snap, stream, path, "oxplow", Some(b), Some(b))
                    }
                };
                rows.push(seeded);
            }
            seed_typed(&db, &rows).await;
            assert_eq!(latest_table(&db), log_latest(&db), "after snapshot {snap}");
        }
        // A git row's content hash, filled in later, reaches it.
        db.conn()
            .unwrap()
            .execute(
                "UPDATE file_snapshot SET content_hash = 'filled' WHERE storage = 'git'",
                [],
            )
            .unwrap();
        assert_eq!(
            latest_table(&db),
            log_latest(&db),
            "after a content-hash fill"
        );
        // A deleted row falls back to the path's row before it (or none).
        db.conn()
            .unwrap()
            .execute(
                "DELETE FROM file_snapshot WHERE id IN (SELECT max(id) FROM file_snapshot GROUP BY stream_id, path LIMIT 3)",
                [],
            )
            .unwrap();
        assert_eq!(
            latest_table(&db),
            log_latest(&db),
            "after deleting latest rows"
        );
    }

    /// A worktree stream's HEAD part is its file where it recorded nothing:
    /// a snapshot row (a take, a tombstone) is the file over it, and the
    /// HEAD part is the file again when that row goes. A HEAD that drops a
    /// path drops it from the tree; a recorded path stays.
    /// A worktree's first row of a file that came from HEAD keeps what it
    /// replaced (HEAD's file: what `v_snapshot_file` classifies it by), and a
    /// diff between snapshots says the first edit modified it and the delete
    /// deleted it, not "added" and nothing.
    #[tokio::test]
    async fn a_first_row_over_a_head_file_keeps_what_it_replaced() {
        let db = Database::in_memory();
        seed_stream(&db, 2);
        let store = SqliteSnapshotStore::new(db.clone());
        let s = StreamId::new(2);
        let obj = |oid: &str, h: &str| Some((oid.to_string(), Some(h.to_string())));
        store
            .set_head_tree(
                s,
                "c1".into(),
                vec![
                    ("b.rs".into(), obj("o2", "h2")),
                    ("c.rs".into(), obj("o3", "h3")),
                ],
                vec![],
            )
            .await
            .unwrap();
        seed_typed(&db, &[seed(1, 2, "a.rs", "oxplow", Some("x"), Some("x"))]).await;
        seed_typed(
            &db,
            &[
                seed(2, 2, "b.rs", "oxplow", Some("y"), Some("y")),
                seed(2, 2, "c.rs", "deleted", None, None),
                seed(2, 2, "new.rs", "oxplow", Some("n"), Some("n")),
            ],
        )
        .await;
        let prior: Vec<(String, Option<String>, Option<String>)> = {
            let conn = db.conn().unwrap();
            let mut st = conn
                .prepare("SELECT path, prior_blob_hash, prior_content_hash FROM file_snapshot WHERE snapshot_id = 2 ORDER BY path")
                .unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let row = |p: &str, o: Option<&str>, h: Option<&str>| {
            (p.to_string(), o.map(str::to_string), h.map(str::to_string))
        };
        assert_eq!(
            prior,
            vec![
                row("b.rs", Some("o2"), Some("h2")),
                row("c.rs", Some("o3"), Some("h3")),
                row("new.rs", None, None),
            ]
        );
        let mut changes: Vec<(String, String)> = store
            .diff_snapshots(Some(1), 2)
            .await
            .unwrap()
            .into_iter()
            .map(|c| (c.path, format!("{:?}", c.status)))
            .collect();
        changes.sort();
        assert_eq!(
            changes,
            vec![
                ("b.rs".to_string(), "Modified".to_string()),
                ("c.rs".to_string(), "Deleted".to_string()),
                ("new.rs".to_string(), "Added".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn a_streams_head_part_is_its_file_where_it_recorded_nothing() {
        let db = Database::in_memory();
        seed_typed(&db, &[seed(1, 2, "a.rs", "oxplow", Some("x"), Some("x"))]).await;
        let store = SqliteSnapshotStore::new(db.clone());
        let s = StreamId::new(2);
        let obj = |oid: &str, h: &str| Some((oid.to_string(), Some(h.to_string())));
        store
            .set_head_tree(
                s,
                "c1".into(),
                vec![
                    ("a.rs".into(), obj("o1", "h1")),
                    ("b.rs".into(), obj("o2", "h2")),
                    ("dir/c.rs".into(), obj("o3", "h3")),
                ],
                vec![],
            )
            .await
            .unwrap();
        let (commit, files) = store.head_tree(s).await.unwrap().unwrap();
        assert_eq!(commit, "c1");
        assert_eq!(files.len(), 3);
        assert_eq!(files["b.rs"], "o2");
        let current = |db: Database| async move {
            let conn = db.conn().unwrap();
            let mut st = conn
                .prepare("SELECT path, current_hash FROM recorded_file WHERE stream_id = 2 AND present ORDER BY path")
                .unwrap();
            st.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
        };
        let pair = |p: &str, h: &str| (p.to_string(), Some(h.to_string()));
        assert_eq!(
            current(db.clone()).await,
            vec![
                pair("a.rs", "x"),
                pair("b.rs", "h2"),
                pair("dir/c.rs", "h3")
            ],
            "the recorded a.rs over HEAD's"
        );
        let stat = store.latest_stat_per_path(s).await.unwrap();
        assert_eq!(stat["b.rs"].storage, SnapshotStorage::Git);
        assert_eq!(stat["b.rs"].blob_hash.as_deref(), Some("o2"));
        assert_eq!(stat["b.rs"].content_hash.as_deref(), Some("h2"));
        assert_eq!(stat["a.rs"].content_hash.as_deref(), Some("x"));
        // A tombstone hides HEAD's file; its row gone, HEAD's is back.
        seed_typed(&db, &[seed(2, 2, "b.rs", "deleted", None, None)]).await;
        assert_eq!(
            current(db.clone()).await,
            vec![pair("a.rs", "x"), pair("dir/c.rs", "h3")]
        );
        db.conn()
            .unwrap()
            .execute("DELETE FROM file_snapshot WHERE path = 'b.rs'", [])
            .unwrap();
        assert_eq!(
            current(db.clone()).await,
            vec![
                pair("a.rs", "x"),
                pair("b.rs", "h2"),
                pair("dir/c.rs", "h3")
            ]
        );
        // A new HEAD without a.rs and dir/c.rs: a.rs stays (recorded).
        store
            .set_head_tree(
                s,
                "c2".into(),
                vec![("a.rs".into(), None), ("dir/c.rs".into(), None)],
                vec![],
            )
            .await
            .unwrap();
        assert_eq!(
            current(db.clone()).await,
            vec![pair("a.rs", "x"), pair("b.rs", "h2")]
        );
        let (commit, files) = store.head_tree(s).await.unwrap().unwrap();
        assert_eq!((commit.as_str(), files.len()), ("c2", 1));
        // Cleared: what the stream recorded, and nothing else.
        store.clear_head_tree(s).await.unwrap();
        assert!(store.head_tree(s).await.unwrap().is_none());
        assert_eq!(current(db.clone()).await, vec![pair("a.rs", "x")]);
        let rows: i64 = db
            .conn()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM recorded_file WHERE stream_id = 2",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 1, "a row with neither part goes");
    }

    /// The plan text of `sql` with `args`, one line per step.
    async fn plan(store: &SqliteSnapshotStore, sql: String, args: Vec<String>) -> Vec<String> {
        store
            .db
            .call(move |conn| {
                let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
                let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), |r| {
                    r.get::<_, String>(3)
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .unwrap()
    }

    fn assert_seeks(plan: &[String]) {
        let text = plan.join("\n");
        assert!(
            plan.iter().any(|l| l.contains("SEARCH")),
            "expected a SEARCH:\n{text}"
        );
        assert!(
            text.contains("PRIMARY KEY (stream_id=?"),
            "expected the latest table's (stream_id, path) key:\n{text}"
        );
        assert!(
            !plan.iter().any(|l| l.starts_with("SCAN")),
            "a whole-table SCAN:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_latest_stat_lookups_seek_the_latest_table() {
        let store = lookup_store().await;
        assert_seeks(
            &plan(
                &store,
                latest_stat_for_paths_sql(3),
                vec!["1".into(), "a/x.txt".into(), "b".into(), "c".into()],
            )
            .await,
        );
        assert_seeks(
            &plan(
                &store,
                latest_stat_under_sql(),
                vec!["1".into(), "a/".into(), "a0".into()],
            )
            .await,
        );
    }

    #[tokio::test]
    async fn tree_hash_is_the_manifest_hash_and_equal_trees_share_it() {
        let db = Database::in_memory();
        seed_typed(
            &db,
            &[
                seed(1, 1, "a.txt", "oxplow", Some("a1"), Some("a1")),
                seed(1, 1, "b.txt", "oxplow", Some("b1"), Some("b1")),
                seed(2, 1, "a.txt", "oxplow", Some("a2"), Some("a2")),
                seed(3, 1, "a.txt", "oxplow", Some("a1"), Some("a1")), // reverted
            ],
        )
        .await;
        let store = SqliteSnapshotStore::new(db.clone());
        let h1 = store.set_tree_hash(1).await.unwrap();
        let h2 = store.set_tree_hash(2).await.unwrap();
        let h3 = store.set_tree_hash(3).await.unwrap();
        assert_eq!(
            h1,
            crate::snapshot_tree::manifest_hash(&store.tree_at(1).await.unwrap())
        );
        assert_ne!(h1, h2);
        assert_eq!(h1, h3, "a revert restores the tree identity");
        let unset: i64 = db
            .call(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM snapshot WHERE tree_hash IS NULL",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(unset, 0);
    }

    #[tokio::test]
    async fn capture_batch_records_content_hash_for_oxplow_rows() {
        let db = Database::in_memory();
        seed_typed(
            &db,
            &[seed(1, 1, "seed.txt", "oxplow", Some("s"), Some("s"))],
        )
        .await;
        let store = SqliteSnapshotStore::new(db);
        let row = |path: &str, storage, blob: Option<&str>| FileSnapshot {
            id: 0,
            stream_id: StreamId::new(1),
            path: path.into(),
            blob_hash: blob.map(str::to_string),
            size_bytes: 1,
            captured_at: Timestamp::now(),
            storage,
            snapshot_id: Some(1),
            mtime_ms: Some(1),
            content_hash: None,
        };
        store
            .capture_batch(vec![
                row("o.txt", SnapshotStorage::Oxplow, Some("xo")),
                row("g.txt", SnapshotStorage::Git, Some(&oid('d'))),
            ])
            .await
            .unwrap();
        let t = store.tree_at(1).await.unwrap();
        assert_eq!(t["o.txt"].content_hash.as_deref(), Some("xo"));
        assert_eq!(t["g.txt"].content_hash, None, "git rows are hashed lazily");
    }

    fn take(stream: i64, rows: Vec<(&str, &str)>, trigger: SnapshotTrigger) -> TakeRecord {
        TakeRecord {
            stream_id: StreamId::new(stream),
            rows: rows
                .into_iter()
                .map(|(path, hash)| FileSnapshot {
                    id: 0,
                    stream_id: StreamId::new(stream),
                    path: path.into(),
                    blob_hash: Some(hash.into()),
                    size_bytes: 1,
                    captured_at: Timestamp::now(),
                    storage: SnapshotStorage::Oxplow,
                    snapshot_id: None,
                    mtime_ms: Some(1),
                    content_hash: None,
                })
                .collect(),
            trigger,
            thread_id: None,
            turn_id: None,
            branch: Some("main".into()),
            revision: None,
            elapsed_ms: 5,
            budget_ms: None,
            source: "test".into(),
            provider: None,
            contents: true,
            handle: None,
            changed_at: Default::default(),
            git_oids: Default::default(),
        }
    }

    fn count(db: &Database, sql: &str) -> i64 {
        db.conn().unwrap().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn events(db: &Database, ty: &str) -> Vec<serde_json::Value> {
        let conn = db.conn().unwrap();
        let mut stmt = conn
            .prepare("SELECT payload FROM event_log WHERE type = ?1 ORDER BY seq")
            .unwrap();
        stmt.query_map(params![ty], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
            .collect()
    }

    /// The tree hash a take stores is the hash of the tree as stored — whether
    /// the tree was read before the write lock (laid over by the take's rows)
    /// or, when a take landed in between, read under it.
    #[tokio::test]
    async fn a_takes_stored_hash_is_the_hash_of_the_tree_it_stored() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let check = |db: &Database, id: i64| {
            let conn = db.conn().unwrap();
            let stored: String = conn
                .query_row("SELECT tree_hash FROM snapshot WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(stored, manifest_hash(&tree_at_conn(&conn, id).unwrap()));
        };
        let one = store
            .record_take(take(
                1,
                vec![("a.txt", "a1"), ("b.txt", "b1")],
                SnapshotTrigger::Startup,
            ))
            .await
            .unwrap()
            .unwrap();
        check(&db, one.snapshot_id);
        // A change, an addition and a deletion.
        let mut second = take(
            1,
            vec![("a.txt", "a2"), ("c.txt", "c1")],
            SnapshotTrigger::Manual,
        );
        let mut gone = second.rows[0].clone();
        gone.path = "b.txt".into();
        gone.blob_hash = None;
        gone.storage = SnapshotStorage::Deleted;
        second.rows.push(gone);
        let two = store.record_take(second).await.unwrap().unwrap();
        check(&db, two.snapshot_id);
        // A tree read before a take that has since landed is not used.
        let stale = {
            let conn = db.conn().unwrap();
            Some(ReadAhead {
                parent: Some(one.snapshot_id),
                head: head_mark_conn(&conn, StreamId::new(1)).unwrap(),
                tree: tree_at_conn(&conn, one.snapshot_id).unwrap(),
            })
        };
        let vocabulary = VocabularyHandle::core();
        let third = take(1, vec![("d.txt", "d1")], SnapshotTrigger::Manual);
        let out = db
            .transaction(move |tx| {
                record_take_tx(tx, &vocabulary.current(), &third, stale.clone(), None)
            })
            .await
            .unwrap()
            .unwrap();
        check(&db, out.snapshot_id);
    }

    /// A take after HEAD moved reads the whole tree before the write lock
    /// too, with rows or without, and lays its rows over that; one that HEAD
    /// moved under again reads it anew.
    /// Ids are never used again, so the newest snapshot's row gone (a take
    /// that failed) leaves marks at an id above the newest.
    #[tokio::test]
    async fn a_tree_read_ahead_has_head_as_it_moved_after_a_snapshot_that_is_gone() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let head = |commit: &str, oid: &str| {
            let change = ("h.txt".to_string(), Some((oid.to_string(), None)));
            store.set_head_tree(StreamId::new(1), commit.into(), vec![change], vec![])
        };
        head("c1", "o1").await.unwrap();
        let one = take(1, vec![("a.txt", "a1")], SnapshotTrigger::Startup);
        store.record_take(one).await.unwrap().unwrap();
        let failed = take(1, vec![("b.txt", "b1")], SnapshotTrigger::Manual);
        let gone = store
            .record_take(failed)
            .await
            .unwrap()
            .unwrap()
            .snapshot_id;
        head("c2", "o2").await.unwrap();
        db.conn()
            .unwrap()
            .execute("DELETE FROM snapshot WHERE id = ?1", [gone])
            .unwrap();
        let next = take(1, vec![("a.txt", "a2")], SnapshotTrigger::Manual);
        let id = store.record_take(next).await.unwrap().unwrap().snapshot_id;
        let conn = db.conn().unwrap();
        let stored: String = conn
            .query_row("SELECT tree_hash FROM snapshot WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(stored, manifest_hash(&tree_at_conn(&conn, id).unwrap()));
    }

    #[tokio::test]
    async fn a_take_after_head_moved_uses_the_tree_read_before_the_lock() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let s = StreamId::new(1);
        let head = |commit: &str, oid: &str| {
            let change = ("h.txt".to_string(), Some((oid.to_string(), None)));
            store.set_head_tree(s, commit.into(), vec![change], vec![])
        };
        let ahead = || {
            read_ahead_conn(
                &db.conn().unwrap(),
                &take(1, vec![], SnapshotTrigger::Manual),
            )
            .unwrap()
        };
        let record = |take: TakeRecord, read: Option<ReadAhead>| {
            let vocabulary = VocabularyHandle::core();
            db.transaction(move |tx| {
                record_take_tx(tx, &vocabulary.current(), &take, read.clone(), None)
            })
        };
        let hash = |id: i64| -> (String, String) {
            let conn = db.conn().unwrap();
            let stored = conn
                .query_row("SELECT tree_hash FROM snapshot WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .unwrap();
            (stored, manifest_hash(&tree_at_conn(&conn, id).unwrap()))
        };
        head("c1", "o1").await.unwrap();
        // The first take of a stream: HEAD's files are its tree before it.
        assert!(ahead().is_none(), "no rows and no snapshot to move from");
        let first = take(1, vec![("a.txt", "a1")], SnapshotTrigger::Startup);
        let read = read_ahead_conn(&db.conn().unwrap(), &first)
            .unwrap()
            .unwrap();
        assert_eq!(read.tree.len(), 1);
        let one = store.record_take(first).await.unwrap().unwrap();
        assert!(
            ahead().is_none(),
            "nothing moved: a quiet take reads no tree"
        );

        head("c2", "o2").await.unwrap();
        let mut read = ahead().unwrap();
        // What it read is what it hashes: a file only `read` has shows.
        let extra = read.tree["a.txt"].clone();
        read.tree.insert("only-in-the-read.txt".into(), extra);
        let want = manifest_hash(&read.tree);
        let two = record(take(1, vec![], SnapshotTrigger::Manual), Some(read))
            .await
            .unwrap()
            .unwrap();
        assert!(!two.unchanged && two.snapshot_id != one.snapshot_id);
        assert_eq!(hash(two.snapshot_id).0, want);

        head("c3", "o3").await.unwrap();
        let read = ahead();
        head("c4", "o4").await.unwrap();
        let three = record(
            take(1, vec![("b.txt", "b1")], SnapshotTrigger::Manual),
            read,
        )
        .await
        .unwrap()
        .unwrap();
        let (stored, real) = hash(three.snapshot_id);
        assert_eq!(stored, real, "HEAD moved after the read: it is read again");

        // As `record_take` runs them.
        for rows in [vec![], vec![("a.txt", "a2")]] {
            head("c5", &format!("o5-{}", rows.len())).await.unwrap();
            let four = store
                .record_take(take(1, rows, SnapshotTrigger::Manual))
                .await
                .unwrap()
                .unwrap();
            let (stored, real) = hash(four.snapshot_id);
            assert_eq!(stored, real);
        }
    }

    fn big_take(n: usize, trigger: SnapshotTrigger) -> TakeRecord {
        let files: Vec<(String, String)> = (0..n)
            .map(|i| (format!("dir{}/f{i}.txt", i % 50), format!("h{i}")))
            .collect();
        take(
            1,
            files
                .iter()
                .map(|(p, h)| (p.as_str(), h.as_str()))
                .collect(),
            trigger,
        )
    }

    /// A take of many rows is stored in batches, and is the same take: its
    /// tree, its hash, its op and its event.
    #[tokio::test]
    async fn a_big_take_is_stored_whole() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let n = TAKE_BATCH_ROWS * 2 + 7;
        let out = store
            .record_take(big_take(n, SnapshotTrigger::Startup))
            .await
            .unwrap()
            .unwrap();
        assert!(!out.unchanged);
        assert_eq!(out.file_count as usize, n);
        {
            let conn = db.conn().unwrap();
            assert_eq!(tree_at_conn(&conn, out.snapshot_id).unwrap().len(), n);
            let stored: String = conn
                .query_row(
                    "SELECT tree_hash FROM snapshot WHERE id = ?1",
                    [out.snapshot_id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                stored,
                manifest_hash(&tree_at_conn(&conn, out.snapshot_id).unwrap())
            );
        }
        assert_eq!(count(&db, "SELECT COUNT(*) FROM snapshot"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM snapshot_op"), 1);
        assert_eq!(events(&db, "snapshot.taken").len(), 1);
        // The same files again: no new snapshot, and no rows left over.
        let again = store
            .record_take(big_take(n, SnapshotTrigger::Manual))
            .await
            .unwrap()
            .unwrap();
        assert!(again.unchanged);
        assert_eq!(again.snapshot_id, out.snapshot_id);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM snapshot"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM file_snapshot") as usize, n);
    }

    /// While a big take stores its rows, another write gets the slot between
    /// two batches instead of waiting for the whole take.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_write_gets_the_slot_between_a_big_takes_batches() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let take_done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let big = {
            let (started, done) = (started.clone(), take_done.clone());
            tokio::spawn(async move {
                started.store(true, std::sync::atomic::Ordering::SeqCst);
                let out = store
                    .record_take(big_take(TAKE_BATCH_ROWS * 40, SnapshotTrigger::Startup))
                    .await;
                done.store(true, std::sync::atomic::Ordering::SeqCst);
                out
            })
        };
        while !started.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        db.transaction(|tx| {
            tx.execute("CREATE TABLE IF NOT EXISTS scratch_w (x INTEGER)", [])
                .map_err(crate::database::map_sql_err)?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(
            !take_done.load(std::sync::atomic::Ordering::SeqCst),
            "the write waited for the whole take"
        );
        big.await.unwrap().unwrap().unwrap();
    }

    /// A worktree's tree holds HEAD's files, so its hash does: a take after
    /// HEAD moved hashes the tree as it is at its own snapshot, not its
    /// parent's tree under its rows; a take that only deletes a HEAD file is
    /// a new snapshot.
    #[tokio::test]
    async fn a_worktree_takes_hash_follows_its_head() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let s = StreamId::new(1);
        let obj = |oid: &str| Some((oid.to_string(), None));
        let check = |db: &Database, id: i64| {
            let conn = db.conn().unwrap();
            let stored: String = conn
                .query_row("SELECT tree_hash FROM snapshot WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(stored, manifest_hash(&tree_at_conn(&conn, id).unwrap()));
        };
        store
            .set_head_tree(s, "c1".into(), vec![("h.txt".into(), obj("o1"))], vec![])
            .await
            .unwrap();
        let one = store
            .record_take(take(1, vec![("a.txt", "a1")], SnapshotTrigger::Startup))
            .await
            .unwrap()
            .unwrap();
        check(&db, one.snapshot_id);
        store
            .set_head_tree(s, "c2".into(), vec![("h.txt".into(), obj("o2"))], vec![])
            .await
            .unwrap();
        let two = store
            .record_take(take(1, vec![("b.txt", "b1")], SnapshotTrigger::Manual))
            .await
            .unwrap()
            .unwrap();
        check(&db, two.snapshot_id);
        let mut gone = take(1, vec![("h.txt", "x")], SnapshotTrigger::Manual);
        gone.rows[0].blob_hash = None;
        gone.rows[0].storage = SnapshotStorage::Deleted;
        let three = store.record_take(gone).await.unwrap().unwrap();
        assert!(!three.unchanged, "a HEAD file's delete is a change");
        check(&db, three.snapshot_id);
    }

    /// A HEAD move changes a worktree's tree though the worktree changed
    /// nothing: a take with no rows after it is a new snapshot, whose delta
    /// (what a metric's incremental run scans) is the HEAD files that changed
    /// since the stream's last snapshot, read from the tree, gone ones as
    /// tombstones. A file the worktree has its own row for is still its own.
    #[tokio::test]
    async fn a_head_move_is_a_snapshot_whose_delta_is_what_head_changed() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let s = StreamId::new(1);
        let obj = |oid: &str| Some((oid.to_string(), None));
        store
            .set_head_tree(
                s,
                "c1".into(),
                vec![
                    ("a.rs".into(), obj("oa")),
                    ("b.rs".into(), obj("ob1")),
                    ("mine.rs".into(), obj("om1")),
                ],
                vec![],
            )
            .await
            .unwrap();
        let one = store
            .record_take(take(
                1,
                vec![("mine.rs", "edited")],
                SnapshotTrigger::Startup,
            ))
            .await
            .unwrap()
            .unwrap();
        // Nothing moved: an empty take is no snapshot.
        let same = store
            .record_take(take(1, vec![], SnapshotTrigger::Manual))
            .await
            .unwrap()
            .unwrap();
        assert!(same.unchanged);
        store
            .set_head_tree(
                s,
                "c2".into(),
                vec![
                    ("a.rs".into(), None),
                    ("b.rs".into(), obj("ob2")),
                    ("c.rs".into(), obj("oc")),
                    ("mine.rs".into(), obj("om2")),
                ],
                vec![],
            )
            .await
            .unwrap();
        let two = store
            .record_take(take(1, vec![], SnapshotTrigger::Manual))
            .await
            .unwrap()
            .unwrap();
        assert!(!two.unchanged, "HEAD moved: {two:?}");
        assert_ne!(two.snapshot_id, one.snapshot_id);
        assert_eq!(two.file_count, 3);
        let mut delta: Vec<(String, String, Option<String>)> = store
            .list_delta_files(two.snapshot_id)
            .await
            .unwrap()
            .into_iter()
            .map(|f| (f.path, f.storage.as_db_str().to_string(), f.blob_hash))
            .collect();
        delta.sort();
        let row = |p: &str, st: &str, o: Option<&str>| {
            (p.to_string(), st.to_string(), o.map(str::to_string))
        };
        assert_eq!(
            delta,
            vec![
                row("a.rs", "deleted", None),
                row("b.rs", "git", Some("ob2")),
                row("c.rs", "git", Some("oc")),
            ]
        );
        // The first snapshot has no earlier one: HEAD's files are all new to
        // it, under its own row.
        let mut first: Vec<String> = store
            .list_delta_files(one.snapshot_id)
            .await
            .unwrap()
            .into_iter()
            .map(|f| f.path)
            .collect();
        first.sort();
        assert_eq!(first, vec!["a.rs", "b.rs", "mine.rs"]);
        // A span over both says the same of HEAD's files.
        let mut span: Vec<String> = store
            .list_span_files(one.snapshot_id, two.snapshot_id)
            .await
            .unwrap()
            .into_iter()
            .map(|f| f.path)
            .collect();
        span.sort();
        assert_eq!(span, vec!["a.rs", "b.rs", "c.rs"]);
    }

    fn current_file(db: &Database, path: &str) -> Option<String> {
        db.conn()
            .unwrap()
            .query_row(
                "SELECT CASE WHEN file_snapshot_id IS NOT NULL THEN blob_hash ELSE head_oid END
                   FROM recorded_file WHERE stream_id = 1 AND path = ?1",
                [path],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// A HEAD entry logged before its object was hashed gets the hash when
    /// it is, as the HEAD part does: a compare never hashes it again.
    #[tokio::test]
    async fn a_head_entrys_content_hash_is_filled_when_hashed() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        store
            .set_head_tree(
                StreamId::new(1),
                "c1".into(),
                vec![("a.rs".into(), Some(("oa".to_string(), None)))],
                vec![],
            )
            .await
            .unwrap();
        store
            .set_git_content_hashes(vec![("oa".into(), "ha".into())])
            .await
            .unwrap();
        let logged: Option<String> = db
            .conn()
            .unwrap()
            .query_row(
                "SELECT content_hash FROM head_file_log WHERE path = 'a.rs'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(logged.as_deref(), Some("ha"));
    }

    /// Commit, then `git reset --soft HEAD~1`: the retake's row (the disk
    /// differs from the new HEAD) is a new snapshot, though the tree equals
    /// its parent's, and later trees keep it.
    #[tokio::test]
    async fn a_soft_reset_after_a_commit_keeps_the_worktrees_file() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let s = StreamId::new(1);
        let obj = |oid: &str, h: &str| Some((oid.to_string(), Some(h.to_string())));
        store
            .set_head_tree(
                s,
                "c1".into(),
                vec![
                    ("a.py".into(), obj("oa1", "v1")),
                    ("b.py".into(), obj("ob1", "b1")),
                ],
                vec![],
            )
            .await
            .unwrap();
        // The worktree edits a.py.
        let p = store
            .record_take(take(1, vec![("a.py", "mine")], SnapshotTrigger::Manual))
            .await
            .unwrap()
            .unwrap();
        // git commit: HEAD has a.py as the worktree does; its row yields.
        store
            .set_head_tree(
                s,
                "c2".into(),
                vec![("a.py".into(), obj("oa2", "mine"))],
                vec!["a.py".into()],
            )
            .await
            .unwrap();
        // git reset --soft HEAD~1: HEAD is c1 again, the disk still has "mine".
        store
            .set_head_tree(
                s,
                "c1".into(),
                vec![("a.py".into(), obj("oa1", "v1"))],
                vec![],
            )
            .await
            .unwrap();
        // The retake: a.py on disk differs from the new HEAD's.
        let retake = store
            .record_take(take(1, vec![("a.py", "mine")], SnapshotTrigger::HeadMoved))
            .await
            .unwrap()
            .unwrap();
        assert!(!retake.unchanged && retake.snapshot_id > p.snapshot_id);
        let later = store
            .record_take(take(1, vec![("c.txt", "c")], SnapshotTrigger::Manual))
            .await
            .unwrap()
            .unwrap();
        let tree = store.tree_at(later.snapshot_id).await.unwrap();
        assert_eq!(
            tree["a.py"].address.as_deref(),
            Some("mine"),
            "the later snapshot's tree has the disk's a.py"
        );
    }

    /// `git reset --soft` to a commit with another a.py, files unchanged: the
    /// retake's row stays, so the recorded tree has the disk's file.
    #[tokio::test]
    async fn a_soft_reset_keeps_the_disks_file_in_the_tree() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let s = StreamId::new(1);
        let obj = |oid: &str, h: &str| Some((oid.to_string(), Some(h.to_string())));
        store
            .set_head_tree(
                s,
                "c2".into(),
                vec![("a.py".into(), obj("oa2", "v2"))],
                vec![],
            )
            .await
            .unwrap();
        let p = store
            .record_take(take(1, vec![("n.txt", "n")], SnapshotTrigger::Manual))
            .await
            .unwrap()
            .unwrap();
        // git reset --soft c1: HEAD's a.py is v1, the disk still has v2.
        store
            .set_head_tree(
                s,
                "c1".into(),
                vec![("a.py".into(), obj("oa1", "v1"))],
                vec![],
            )
            .await
            .unwrap();
        let retake = store
            .record_take(take(1, vec![("a.py", "v2")], SnapshotTrigger::HeadMoved))
            .await
            .unwrap()
            .unwrap();
        assert!(!retake.unchanged && retake.snapshot_id > p.snapshot_id);
        let later = store
            .record_take(take(1, vec![("c.txt", "c")], SnapshotTrigger::Manual))
            .await
            .unwrap()
            .unwrap();
        let tree = store.tree_at(later.snapshot_id).await.unwrap();
        assert_eq!(tree["a.py"].address.as_deref(), Some("v2"));
        assert_eq!(
            current_file(&db, "a.py").as_deref(),
            Some("v2"),
            "the current tree has the disk's a.py"
        );
    }

    /// A pull that brings a HEAD file to a clean worktree: the take finds no
    /// row of its own, yet the tree moved, so the current snapshot (stamped
    /// with the new commit) has the new file.
    #[tokio::test]
    async fn a_pull_on_a_clean_worktree_is_a_snapshot_of_the_new_tree() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let s = StreamId::new(1);
        let obj = |oid: &str, h: &str| Some((oid.to_string(), Some(h.to_string())));
        store
            .set_head_tree(
                s,
                "c1".into(),
                vec![("h.rs".into(), obj("oh1", "h1"))],
                vec![],
            )
            .await
            .unwrap();
        let p = store
            .record_take(take(1, vec![("n.txt", "n")], SnapshotTrigger::Manual))
            .await
            .unwrap()
            .unwrap();
        // git pull: HEAD and the disk get h.rs = h2; the take finds nothing.
        store
            .set_head_tree(
                s,
                "c2".into(),
                vec![("h.rs".into(), obj("oh2", "h2"))],
                vec![],
            )
            .await
            .unwrap();
        let after = store
            .record_take(take(1, vec![], SnapshotTrigger::GitRefs))
            .await
            .unwrap()
            .unwrap();
        store
            .record_head_moved(s, after.snapshot_id, Revision::git("c2"))
            .await
            .unwrap();
        assert!(!after.unchanged && after.snapshot_id > p.snapshot_id);
        let tree = store.tree_at(after.snapshot_id).await.unwrap();
        assert_eq!(
            tree["h.rs"].address.as_deref(),
            Some("oh2"),
            "the snapshot stamped c2 has c2's h.rs"
        );
    }

    /// Reading one file at a snapshot reads the tree there: a HEAD file the
    /// log never had, and HEAD's file over a row that yielded.
    #[tokio::test]
    async fn reading_one_file_at_a_snapshot_reads_the_tree_there() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let s = StreamId::new(1);
        let obj = |oid: &str, h: &str| Some((oid.to_string(), Some(h.to_string())));
        store
            .set_head_tree(
                s,
                "c1".into(),
                vec![
                    ("a.py".into(), obj("oa1", "v1")),
                    ("h.rs".into(), obj("oh1", "h1")),
                ],
                vec![],
            )
            .await
            .unwrap();
        let one = store
            .record_take(take(1, vec![("a.py", "mine")], SnapshotTrigger::Manual))
            .await
            .unwrap()
            .unwrap();
        // A merge brings another a.py: the row yields.
        store
            .set_head_tree(
                s,
                "c2".into(),
                vec![("a.py".into(), obj("oa2", "merged"))],
                vec!["a.py".into()],
            )
            .await
            .unwrap();
        let two = store
            .record_take(take(1, vec![("n.txt", "n")], SnapshotTrigger::Manual))
            .await
            .unwrap()
            .unwrap();
        let tree = store.tree_at(two.snapshot_id).await.unwrap();
        let h = store
            .content_ref_for_path(one.snapshot_id, "h.rs")
            .await
            .unwrap();
        let a = store
            .content_ref_for_path(two.snapshot_id, "a.py")
            .await
            .unwrap();
        assert_eq!(a.map(|r| r.hash), tree["a.py"].address.clone());
        assert!(h.is_some());
    }

    /// A row over a HEAD file whose path has an older, yielded row compares
    /// with HEAD's file it replaced: stats say what the diff says.
    #[tokio::test]
    async fn stats_compare_a_row_with_the_file_it_replaced_not_a_yielded_row() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let s = StreamId::new(1);
        let obj = |oid: &str, h: &str| Some((oid.to_string(), Some(h.to_string())));
        store
            .set_head_tree(
                s,
                "c1".into(),
                vec![("a.py".into(), obj("oa1", "v1"))],
                vec![],
            )
            .await
            .unwrap();
        store
            .record_take(take(1, vec![("a.py", "mine")], SnapshotTrigger::Manual))
            .await
            .unwrap()
            .unwrap();
        // git commit: the row yields.
        store
            .set_head_tree(
                s,
                "c2".into(),
                vec![("a.py".into(), obj("oa2", "mine"))],
                vec!["a.py".into()],
            )
            .await
            .unwrap();
        store
            .record_take(take(1, vec![("n.txt", "n")], SnapshotTrigger::Manual))
            .await
            .unwrap()
            .unwrap();
        // A pull brings theirs.
        store
            .set_head_tree(
                s,
                "c3".into(),
                vec![("a.py".into(), obj("oa3", "theirs"))],
                vec![],
            )
            .await
            .unwrap();
        let three = store
            .record_take(take(1, vec![("m.txt", "m")], SnapshotTrigger::Manual))
            .await
            .unwrap()
            .unwrap();
        // The worktree puts its own version back.
        let four = store
            .record_take(take(1, vec![("a.py", "mine")], SnapshotTrigger::Manual))
            .await
            .unwrap()
            .unwrap();
        let stats = store.stats_for_snapshot(four.snapshot_id).await.unwrap();
        let diff = store
            .diff_snapshots(Some(three.snapshot_id), four.snapshot_id)
            .await
            .unwrap();
        assert_eq!(stats.modified as usize, diff.len());
    }

    /// A provider's take records the name it gave the marked state on the
    /// op, an unchanged take too: the stream's newest op names where the
    /// worktree is, in the provider's terms.
    #[tokio::test]
    async fn a_take_records_the_providers_handle_on_its_op() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let mut first = take(1, vec![("a.txt", "a1")], SnapshotTrigger::Startup);
        first.handle = Some("m1".into());
        let one = store.record_take(first).await.unwrap().unwrap();
        assert_eq!(
            store
                .op_for_snapshot(one.snapshot_id)
                .await
                .unwrap()
                .unwrap()
                .handle
                .as_deref(),
            Some("m1")
        );
        let mut again = take(1, vec![], SnapshotTrigger::TurnEnd);
        again.handle = Some("m2".into());
        let two = store.record_take(again).await.unwrap().unwrap();
        assert!(two.unchanged);
        let ops = store.list_ops(StreamId::new(1), 1).await.unwrap();
        assert_eq!(ops[0].handle.as_deref(), Some("m2"));
        // A take that names none (core's own capture) records none.
        let mut core = take(1, vec![("a.txt", "a2")], SnapshotTrigger::Quiet);
        core.handle = None;
        store.record_take(core).await.unwrap().unwrap();
        let ops = store.list_ops(StreamId::new(1), 1).await.unwrap();
        assert_eq!(ops[0].handle, None);
    }

    #[tokio::test]
    async fn a_take_writes_snapshot_rows_op_and_event_together() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        // Nothing to record and no baseline: no op at all.
        assert_eq!(
            store
                .record_take(take(1, vec![], SnapshotTrigger::Startup))
                .await
                .unwrap(),
            None
        );
        let mut first = take(
            1,
            vec![("a.txt", "a1"), ("b.txt", "b1")],
            SnapshotTrigger::Startup,
        );
        first.revision = Some(Revision::git("c0ffee"));
        let one = store.record_take(first).await.unwrap().unwrap();
        assert!(!one.unchanged);
        assert_eq!((one.parent_snapshot_id, one.file_count), (None, 2));
        let listed = store
            .list_snapshots_for_stream(StreamId::new(1), 5)
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].branch.as_deref(), Some("main"));
        assert_eq!(listed[0].revision, Some(Revision::git("c0ffee")));
        assert_eq!(
            listed[0].tree_hash.as_deref(),
            Some(
                crate::snapshot_tree::manifest_hash(&store.tree_at(one.snapshot_id).await.unwrap())
                    .as_str()
            )
        );

        db.conn()
            .unwrap()
            .execute_batch(
                "INSERT INTO threads (id, stream_id, title, created_at, updated_at)
                   VALUES (7, 1, 't', '2026-01-01', '2026-01-01');
                 INSERT INTO agent_turn (id, thread_id, prompt, started_at)
                   VALUES (3, 7, 'p', '2026-01-01');",
            )
            .unwrap();
        let mut second = take(1, vec![("a.txt", "a2")], SnapshotTrigger::TurnEnd);
        second.thread_id = Some(ThreadId::new(7));
        second.turn_id = Some(3);
        second.budget_ms = Some(2);
        let two = store.record_take(second).await.unwrap().unwrap();
        assert_eq!(two.parent_snapshot_id, Some(one.snapshot_id));
        assert!(two.over_budget, "5 ms against a 2 ms budget");

        let ops = store.list_ops(StreamId::new(1), 10).await.unwrap();
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[0].trigger, SnapshotTrigger::TurnEnd);
        assert_eq!(ops[0].parent_snapshot_id, Some(one.snapshot_id));
        assert_eq!(
            (ops[0].turn_id, ops[0].thread_id),
            (Some(3), Some(ThreadId::new(7)))
        );
        assert!(ops[0].over_budget);
        assert_eq!(ops[0].budget_ms, Some(2));
        let taken = events(&db, "snapshot.taken");
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[1]["snapshot"], serde_json::json!(two.snapshot_id));
        assert_eq!(taken[1]["parent"], serde_json::json!(one.snapshot_id));
        assert_eq!(taken[1]["trigger"], "turn_end");
        assert_eq!(taken[1]["over_budget"], true);
        let turn_anchor: Option<i64> = db
            .conn()
            .unwrap()
            .query_row(
                "SELECT turn_id FROM event_log WHERE type = 'snapshot.taken' ORDER BY seq DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(turn_anchor, Some(3));
        assert_eq!(
            store
                .op_for_snapshot(two.snapshot_id)
                .await
                .unwrap()
                .unwrap()
                .seq,
            ops[0].seq
        );
    }

    /// P2.11: a listed snapshot carries what its creating op
    /// recorded — its parent (the "previous" a diff starts from), trigger
    /// and whether it ran over budget; the op log lists newest first.
    #[tokio::test]
    async fn a_listed_snapshot_carries_its_creating_ops_parent_and_trigger() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db);
        let first = store
            .record_take(take(1, vec![("a.txt", "h1")], SnapshotTrigger::Startup))
            .await
            .unwrap()
            .unwrap();
        let mut slow = take(1, vec![("a.txt", "h2")], SnapshotTrigger::TurnEnd);
        slow.budget_ms = Some(1);
        slow.elapsed_ms = 50;
        let second = store.record_take(slow).await.unwrap().unwrap();
        // A later empty take lands on the second snapshot and logs no op;
        // the snapshot's creating op is still the turn-end one.
        store
            .record_take(take(1, vec![], SnapshotTrigger::Quiet))
            .await
            .unwrap();

        let rows = store
            .list_snapshots_for_stream(StreamId::new(1), 10)
            .await
            .unwrap();
        let row = |id: i64| rows.iter().find(|r| r.id == id).unwrap().clone();
        let a = row(first.snapshot_id);
        assert_eq!(
            (a.parent_snapshot_id, a.trigger, a.over_budget),
            (None, SnapshotTrigger::Startup, false)
        );
        let b = row(second.snapshot_id);
        assert_eq!(
            (b.parent_snapshot_id, b.trigger, b.over_budget),
            (Some(first.snapshot_id), SnapshotTrigger::TurnEnd, true)
        );

        let ops = store.list_ops(StreamId::new(1), 3).await.unwrap();
        let triggers: Vec<SnapshotTrigger> = ops.iter().map(|o| o.trigger).collect();
        assert_eq!(
            triggers,
            vec![SnapshotTrigger::TurnEnd, SnapshotTrigger::Startup]
        );
    }

    /// A request that finds nothing answers the stream's current snapshot and
    /// logs no operation: an operation is a take that captured files.
    #[tokio::test]
    async fn an_empty_or_identical_take_answers_the_current_snapshot_and_logs_no_op() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let base = store
            .record_take(take(1, vec![("a.txt", "a1")], SnapshotTrigger::Startup))
            .await
            .unwrap()
            .unwrap();
        // Nothing dirty.
        let empty = store
            .record_take(take(1, vec![], SnapshotTrigger::TurnEnd))
            .await
            .unwrap()
            .unwrap();
        assert!(empty.unchanged);
        assert_eq!(empty.snapshot_id, base.snapshot_id);
        assert_eq!(empty.parent_snapshot_id, Some(base.snapshot_id));
        assert_eq!(empty.op_seq, None);
        // Rows that net out to the same tree (a change and its revert).
        let same = store
            .record_take(take(1, vec![("a.txt", "a1")], SnapshotTrigger::Quiet))
            .await
            .unwrap()
            .unwrap();
        assert!(same.unchanged);
        assert_eq!(same.snapshot_id, base.snapshot_id);
        assert_eq!(count(&db, "SELECT count(*) FROM snapshot"), 1);
        assert_eq!(count(&db, "SELECT count(*) FROM file_snapshot"), 1);
        assert_eq!(count(&db, "SELECT count(*) FROM snapshot_op"), 1);
        // The dropped snapshot's rows went by cascade: the latest table
        // is back to the base's row.
        assert_eq!(latest_table(&db), log_latest(&db));
        // Nobody waits on these requests: no event either.
        assert_eq!(events(&db, "snapshot.taken").len(), 1);
        // Nor does a `git_refs` take that found nothing: a move of HEAD is
        // `vcs.head.moved`'s.
        let moved = store
            .record_take(take(1, vec![], SnapshotTrigger::GitRefs))
            .await
            .unwrap()
            .unwrap();
        assert!(moved.unchanged);
        assert_eq!(count(&db, "SELECT count(*) FROM snapshot_op"), 1);
        assert_eq!(events(&db, "snapshot.taken").len(), 1);
    }

    /// A request that names a turn or a thread is waited on (the
    /// checkpoint): it logs `snapshot.taken` as
    /// unchanged, though no operation.
    #[tokio::test]
    async fn an_unchanged_request_that_someone_waits_on_still_logs_its_event() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let base = store
            .record_take(take(1, vec![("a.txt", "a1")], SnapshotTrigger::Startup))
            .await
            .unwrap()
            .unwrap();
        let mut end = take(1, vec![], SnapshotTrigger::TurnEnd);
        end.turn_id = Some(7);
        let out = store.record_take(end).await.unwrap().unwrap();
        assert_eq!((out.unchanged, out.snapshot_id), (true, base.snapshot_id));
        assert_eq!(count(&db, "SELECT count(*) FROM snapshot_op"), 1);
        let taken = events(&db, "snapshot.taken");
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[1]["unchanged"], true);
        assert_eq!(taken[1]["file_count"], 0);
    }

    /// A git object is hashed once, whichever stream or row asks: the hash
    /// goes into the object map, and a later ask answers from it.
    #[tokio::test]
    async fn a_git_object_is_hashed_once() {
        let db = Database::in_memory();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = calls.clone();
        let store = SqliteSnapshotStore::new(db.clone()).with_content_hasher(std::sync::Arc::new(
            move |oid: &str| {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Some(format!("h-{oid}"))
            },
        ));
        let first = store
            .git_content_hashes(vec!["o1".into(), "o2".into()])
            .await
            .unwrap();
        assert_eq!(first["o1"], "h-o1");
        let again = store
            .git_content_hashes(vec!["o1".into(), "o3".into()])
            .await
            .unwrap();
        assert_eq!(again.len(), 2);
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "o1 once"
        );
        assert_eq!(count(&db, "SELECT count(*) FROM git_blob_hash"), 3);
    }

    /// A HEAD file whose object couldn't be hashed when its HEAD part was
    /// written gets its hash when the object is hashed later, so it is in
    /// the stream's tree as a version.
    #[tokio::test]
    async fn a_head_files_hash_found_later_reaches_its_tree_row() {
        let db = Database::in_memory();
        seed_stream(&db, 2);
        let store = SqliteSnapshotStore::new(db.clone())
            .with_content_hasher(std::sync::Arc::new(|oid: &str| Some(format!("h-{oid}"))));
        store
            .set_head_tree(
                StreamId::new(2),
                "c1".into(),
                vec![("a.rs".into(), Some(("o1".into(), None)))],
                vec![],
            )
            .await
            .unwrap();
        store.git_content_hashes(vec!["o1".into()]).await.unwrap();
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM recorded_file WHERE path = 'a.rs' AND current_hash = 'h-o1'"
            ),
            1
        );
    }

    /// Hashing a git object updates only the log's unhashed rows of it, by
    /// index: never a scan of the whole log (it runs as a HEAD moves).
    #[tokio::test]
    async fn hashing_a_git_object_seeks_the_unhashed_rows() {
        let db = Database::in_memory();
        let plan: Vec<String> = {
            let conn = db.conn().unwrap();
            let mut st = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {SET_GIT_CONTENT_HASH}"))
                .unwrap();
            st.query_map(params!["{}"], |r| r.get::<_, String>(3))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let text = plan.join("\n");
        assert!(!text.contains("SCAN file_snapshot"), "{text}");
        assert!(text.contains("file_snapshot_unhashed_git"), "{text}");
    }

    /// A snapshot's stats count what `v_snapshot_file` says: a worktree's
    /// first edit of a HEAD file is modified, its delete of one deleted.
    #[tokio::test]
    async fn a_snapshots_stats_read_as_its_files_do() {
        let db = Database::in_memory();
        seed_typed(&db, &[seed(1, 2, "x.rs", "oxplow", Some("x"), Some("x"))]).await;
        let store = SqliteSnapshotStore::new(db.clone());
        let obj = |oid: &str, h: &str| Some((oid.to_string(), Some(h.to_string())));
        store
            .set_head_tree(
                StreamId::new(2),
                "c1".into(),
                vec![
                    ("b.rs".into(), obj("o2", "h2")),
                    ("c.rs".into(), obj("o3", "h3")),
                ],
                vec![],
            )
            .await
            .unwrap();
        seed_typed(
            &db,
            &[
                seed(2, 2, "b.rs", "oxplow", Some("y"), Some("y")),
                seed(2, 2, "c.rs", "deleted", None, None),
                seed(2, 2, "new.rs", "oxplow", Some("n"), Some("n")),
            ],
        )
        .await;
        let stats = store.stats_for_snapshot(2).await.unwrap();
        assert_eq!(
            (stats.created, stats.modified, stats.deleted, stats.total),
            (1, 1, 1, 3)
        );
    }

    /// When a worktree's HEAD part moves, a row whose file is the new HEAD's
    /// stops counting: its tree falls back to HEAD's file and its log keeps
    /// the row. So does a path the caller names (its disk is already HEAD's
    /// file: what a merge brought). A row that differs keeps counting.
    #[tokio::test]
    async fn a_row_that_is_heads_file_stops_counting_when_head_moves() {
        let db = Database::in_memory();
        let s = StreamId::new(2);
        let store = SqliteSnapshotStore::new(db.clone());
        let obj = |oid: &str, h: &str| Some((oid.to_string(), Some(h.to_string())));
        seed_typed(
            &db,
            &[
                seed(1, 2, "same.rs", "oxplow", Some("h2"), Some("h2")),
                seed(1, 2, "merged.rs", "oxplow", Some("mine"), Some("mine")),
                seed(1, 2, "edited.rs", "oxplow", Some("e"), Some("e")),
                seed(1, 2, "gitrow.rs", "git", Some("o4"), None),
            ],
        )
        .await;
        store
            .set_head_tree(
                s,
                "c1".into(),
                vec![
                    ("same.rs".into(), obj("o2", "h2")),
                    ("merged.rs".into(), obj("o3", "h3")),
                    ("edited.rs".into(), obj("o5", "h5")),
                    ("gitrow.rs".into(), obj("o4", "h4")),
                ],
                vec!["merged.rs".into()],
            )
            .await
            .unwrap();
        let tree: Vec<(String, Option<i64>, Option<String>)> = {
            let conn = db.conn().unwrap();
            let mut st = conn
                .prepare("SELECT path, file_snapshot_id, current_hash FROM recorded_file WHERE stream_id = 2 ORDER BY path")
                .unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let counts = |t: &[(String, Option<i64>, Option<String>)], p: &str| {
            t.iter().find(|r| r.0 == p).unwrap().1.is_some()
        };
        assert!(!counts(&tree, "same.rs"), "equal content: {tree:?}");
        assert!(!counts(&tree, "gitrow.rs"), "equal object: {tree:?}");
        assert!(!counts(&tree, "merged.rs"), "named: {tree:?}");
        assert!(counts(&tree, "edited.rs"), "differs: {tree:?}");
        assert_eq!(
            tree.iter()
                .find(|r| r.0 == "merged.rs")
                .unwrap()
                .2
                .as_deref(),
            Some("h3"),
            "HEAD's file"
        );
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM file_snapshot WHERE stream_id = 2"
            ),
            4
        );
    }

    /// A worktree's tree at a snapshot is HEAD's files as they were then,
    /// under the rows that still counted then: a HEAD move counts from the
    /// next snapshot on, and a row that became HEAD's file stops counting
    /// from then on, while earlier snapshots keep reading it.
    #[tokio::test]
    async fn a_worktrees_tree_at_a_snapshot_is_its_head_then_under_its_rows() {
        let db = Database::in_memory();
        let s = StreamId::new(2);
        let store = SqliteSnapshotStore::new(db.clone());
        let obj = |oid: &str, h: &str| Some((oid.to_string(), Some(h.to_string())));
        let tree = |at: i64| {
            let store = store.clone();
            async move {
                let mut out: Vec<(String, String, String)> = store
                    .tree_at(at)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|(p, e)| {
                        (
                            p,
                            e.storage.as_db_str().to_string(),
                            e.address.unwrap_or_default(),
                        )
                    })
                    .collect();
                out.sort();
                out
            }
        };
        let files = |at: i64| {
            let store = store.clone();
            async move {
                let mut out: Vec<(String, String)> = store
                    .list_tree_files_at(at)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|f| (f.path, f.blob_hash.unwrap_or_default()))
                    .collect();
                out.sort();
                out
            }
        };
        let row = |p: &str, st: &str, a: &str| (p.to_string(), st.to_string(), a.to_string());
        seed_stream(&db, 2);
        store
            .set_head_tree(
                s,
                "c1".into(),
                vec![
                    ("a.rs".into(), obj("oa1", "ha1")),
                    ("b.rs".into(), obj("ob1", "hb1")),
                ],
                vec![],
            )
            .await
            .unwrap();
        seed_typed(&db, &[seed(1, 2, "a.rs", "oxplow", Some("x"), Some("x"))]).await;
        // HEAD moves: b.rs changes, c.rs comes.
        store
            .set_head_tree(
                s,
                "c2".into(),
                vec![
                    ("b.rs".into(), obj("ob2", "hb2")),
                    ("c.rs".into(), obj("oc", "hc")),
                ],
                vec![],
            )
            .await
            .unwrap();
        seed_typed(&db, &[seed(2, 2, "d.txt", "oxplow", Some("d"), Some("d"))]).await;
        // A merge makes HEAD's a.rs the worktree's: its row stops counting.
        store
            .set_head_tree(
                s,
                "c3".into(),
                vec![("a.rs".into(), obj("oa3", "x"))],
                vec![],
            )
            .await
            .unwrap();
        seed_typed(&db, &[seed(3, 2, "e.txt", "oxplow", Some("e"), Some("e"))]).await;

        assert_eq!(
            tree(1).await,
            vec![row("a.rs", "oxplow", "x"), row("b.rs", "git", "ob1")]
        );
        assert_eq!(
            tree(2).await,
            vec![
                row("a.rs", "oxplow", "x"),
                row("b.rs", "git", "ob2"),
                row("c.rs", "git", "oc"),
                row("d.txt", "oxplow", "d"),
            ]
        );
        assert_eq!(
            tree(3).await,
            vec![
                row("a.rs", "git", "oa3"),
                row("b.rs", "git", "ob2"),
                row("c.rs", "git", "oc"),
                row("d.txt", "oxplow", "d"),
                row("e.txt", "oxplow", "e"),
            ]
        );
        let pairs = |t: Vec<(String, String, String)>| -> Vec<(String, String)> {
            t.into_iter().map(|(p, _, a)| (p, a)).collect()
        };
        assert_eq!(files(2).await, pairs(tree(2).await));
        assert_eq!(files(3).await, pairs(tree(3).await));
        // A diff between two snapshots sees the HEAD move between them.
        let changes = store.diff_snapshots(Some(1), 2).await.unwrap();
        let mut paths: Vec<String> = changes.iter().map(|c| c.path.clone()).collect();
        paths.sort();
        assert_eq!(paths, vec!["b.rs", "c.rs", "d.txt"]);
    }

    /// Moving a HEAD part logs `stream.head_tree_changed` with it, in its
    /// transaction; a commit that moves no file logs none.
    #[tokio::test]
    async fn moving_a_head_part_logs_what_moved() {
        let db = Database::in_memory();
        seed_stream(&db, 2);
        let store = SqliteSnapshotStore::new(db.clone());
        let s = StreamId::new(2);
        store
            .set_head_tree(
                s,
                "c1".into(),
                vec![("a.rs".into(), Some(("o1".into(), Some("h1".into()))))],
                vec![],
            )
            .await
            .unwrap();
        assert_eq!(store.head_commit(s).await.unwrap().as_deref(), Some("c1"));
        store
            .set_head_tree(s, "c2".into(), vec![], vec![])
            .await
            .unwrap();
        assert_eq!(store.head_commit(s).await.unwrap().as_deref(), Some("c2"));
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM event_log WHERE type = 'stream.head_tree_changed'
                   AND json_extract(payload, '$.commit') = 'c1'
                   AND json_extract(payload, '$.changed') = 1"
            ),
            1
        );
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM event_log WHERE type = 'stream.head_tree_changed'"
            ),
            1
        );
    }

    #[tokio::test]
    async fn a_failed_take_leaves_no_snapshot_rows_op_or_event() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        // The second row names a stream that doesn't exist: its insert
        // fails after the snapshot row and the first file row went in.
        let mut bad = take(
            1,
            vec![("a.txt", "a1"), ("b.txt", "b1")],
            SnapshotTrigger::Manual,
        );
        bad.rows[1].stream_id = StreamId::new(999);
        assert!(store.record_take(bad).await.is_err());
        for table in [
            "snapshot",
            "file_snapshot",
            "recorded_file",
            "snapshot_op",
            "event_log",
        ] {
            assert_eq!(
                count(&db, &format!("SELECT count(*) FROM {table}")),
                0,
                "{table}"
            );
        }
    }

    #[tokio::test]
    async fn a_head_move_restamps_the_current_snapshot_with_an_op_and_event() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        assert_eq!(
            store
                .record_head_moved(StreamId::new(1), 1, Revision::git("aaaaaaa"))
                .await
                .unwrap(),
            None,
            "no snapshot yet"
        );
        let mut first = take(1, vec![("a.txt", "a1")], SnapshotTrigger::Startup);
        first.revision = Some(Revision::git("aaaaaaa"));
        let base = store.record_take(first).await.unwrap().unwrap();
        db.conn()
            .unwrap()
            .execute(
                "INSERT INTO page_ref (source_uri, target_uri, source_resource, target_resource,
                   ref_type, local_snapshot_id, vcs_rev_exact)
                 VALUES ('oxplow:oxplow/knowledge?id=w&store=oxwiki', uri('oxplow/file', 'path', 'a.txt'),
                         'oxplow/knowledge', 'oxplow/file', 'mention', ?1, 0)",
                params![base.snapshot_id],
            )
            .unwrap();
        // Same commit: nothing to record.
        assert_eq!(
            store
                .record_head_moved(StreamId::new(1), base.snapshot_id, Revision::git("aaaaaaa"))
                .await
                .unwrap(),
            None
        );
        let moved = store
            .record_head_moved(StreamId::new(1), base.snapshot_id, Revision::git("bbbbbbb"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(moved.snapshot_id, base.snapshot_id);
        assert_eq!(
            store.get_snapshot_revision(base.snapshot_id).await.unwrap(),
            Some(Revision::git("bbbbbbb"))
        );
        let exact: (String, i64) = db
            .conn()
            .unwrap()
            .query_row(
                "SELECT closest_vcs_rev, vcs_rev_exact FROM page_ref",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(exact, ("bbbbbbb".to_string(), 1));
        let ops = store.list_ops(StreamId::new(1), 5).await.unwrap();
        assert_eq!(ops[0].trigger, SnapshotTrigger::HeadMoved);
        // A take landed after the caller saw the clean tree: the stamp is
        // refused rather than claiming the new (dirty) snapshot is HEAD.
        let later = store
            .record_take(take(1, vec![("a.txt", "dirty")], SnapshotTrigger::TurnEnd))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store
                .record_head_moved(StreamId::new(1), base.snapshot_id, Revision::git("ccccccc"),)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            store
                .get_snapshot_revision(later.snapshot_id)
                .await
                .unwrap(),
            None
        );
        // The re-stamp logs an op; the move is the listener's event.
        assert_eq!(events(&db, "vcs.head.moved").len(), 0);
        store
            .log_head_moved(
                StreamId::new(1),
                Some("aaaaaaa".into()),
                Some("bbbbbbb".into()),
                Some(base.snapshot_id),
                "test".into(),
            )
            .await
            .unwrap();
        store
            .log_head_moved(
                StreamId::new(1),
                Some("bbbbbbb".into()),
                Some("ccccccc".into()),
                None,
                "test".into(),
            )
            .await
            .unwrap();
        let moved_events = events(&db, "vcs.head.moved");
        assert_eq!(moved_events.len(), 2);
        assert_eq!(moved_events[0]["from"], "aaaaaaa");
        assert_eq!(moved_events[0]["to"], "bbbbbbb");
        assert_eq!(moved_events[0]["snapshot"], base.snapshot_id);
        assert_eq!(moved_events[1]["to"], "ccccccc");
        assert!(
            moved_events[1].get("snapshot").is_none(),
            "a dirty tree re-stamps none"
        );
    }

    #[tokio::test]
    async fn a_revision_stamp_cascades_to_file_refs() {
        // When a revision is stamped on a snapshot, every
        // `page_ref` row pointing at that
        // snapshot must pick up the sha and flip
        // `vcs_rev_exact` to 1. We bypass the domain stores
        // (FK setup noise) and seed the rows directly.
        let db = Database::in_memory();
        let snap_store = SqliteSnapshotStore::new(db.clone());
        let db_for_snap = db.clone();
        let snap_id: i64 = tokio::task::spawn_blocking(move || {
            db_for_snap.with_conn(|conn| {
                conn.execute(
                    "INSERT INTO streams
                       (id, kind, title, branch, branch_ref, branch_source,
                        worktree_path, created_at, updated_at)
                     VALUES (1, 'primary', 's', 'main', 'refs/heads/main', 'origin',
                             '/tmp', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO snapshot (stream_id, created_at)
                     VALUES (1, '2026-01-01T00:00:00Z')",
                    [],
                )?;
                Ok(conn.last_insert_rowid())
            })
        })
        .await
        .unwrap()
        .unwrap();
        // Seed one page_ref row pointing at this snapshot.
        let db_for_seed = db.clone();
        tokio::task::spawn_blocking(move || {
            db_for_seed.with_conn(|conn| {
                conn.execute(
                    "INSERT INTO page_ref
                       (source_uri, target_uri, source_resource, target_resource, ref_type,
                        source_extra, local_snapshot_id, closest_vcs_rev, vcs_rev_exact)
                     VALUES ('oxplow:oxplow/knowledge?id=intro&store=oxwiki',
                             uri('oxplow/file', 'path', 'src/a.rs'), 'oxplow/knowledge', 'oxplow/file',
                             'knowledge_file_ref', NULL, ?1, 'aaaa', 0)",
                    params![snap_id],
                )?;
                // A removed row's edges wait, and come back with their pins.
                conn.execute(
                    "INSERT INTO page_ref_removed SELECT * FROM page_ref",
                    [],
                )?;
                Ok(())
            })
        })
        .await
        .unwrap()
        .unwrap();

        snap_store
            .set_snapshot_revision(snap_id, Revision::git("bbbb"))
            .await
            .unwrap();

        let db_for_check = db.clone();
        let (edge_sha, edge_exact): (Option<String>, i64) =
            tokio::task::spawn_blocking(move || {
                db_for_check.with_conn(|conn| {
                    let er = conn.query_row(
                        "SELECT closest_vcs_rev, vcs_rev_exact FROM page_ref
                         WHERE source_uri = 'oxplow:oxplow/knowledge?id=intro&store=oxwiki'
                           AND target_uri = uri('oxplow/file', 'path', 'src/a.rs')",
                        [],
                        |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?)),
                    )?;
                    Ok((er.0, er.1))
                })
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(edge_sha.as_deref(), Some("bbbb"));
        assert_eq!(edge_exact, 1);
        let waiting: (Option<String>, i64) = db
            .read(|c| {
                c.query_row(
                    "SELECT closest_vcs_rev, vcs_rev_exact FROM page_ref_removed",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(crate::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(waiting, (Some("bbbb".into()), 1));
    }

    #[tokio::test]
    async fn set_snapshot_git_branch_is_listed() {
        // The branch a snapshot was captured on round-trips through
        // `set_snapshot_git_branch` → `list_snapshots_for_stream`, so the
        // diff picker can filter to a single branch. Unset snapshots read
        // back as `None`.
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db);
        let stream = StreamId::new(1);

        let mut taken = Vec::new();
        for (n, hash) in ["h1", "h2", "h3"].into_iter().enumerate() {
            let mut t = take(1, vec![("a.txt", hash)], SnapshotTrigger::Quiet);
            t.branch = None;
            let rec = store.record_take(t).await.unwrap().unwrap();
            taken.push((n, rec.snapshot_id));
        }
        let (on_main, on_feature, unstamped) = (taken[0].1, taken[1].1, taken[2].1);
        store
            .set_snapshot_branch(on_main, "main".into())
            .await
            .unwrap();
        store
            .set_snapshot_branch(on_feature, "feature-x".into())
            .await
            .unwrap();

        let rows = store.list_snapshots_for_stream(stream, 50).await.unwrap();
        let branch_of = |id: i64| {
            rows.iter()
                .find(|s| s.id == id)
                .and_then(|s| s.branch.clone())
        };
        assert_eq!(branch_of(on_main).as_deref(), Some("main"));
        assert_eq!(branch_of(on_feature).as_deref(), Some("feature-x"));
        assert_eq!(branch_of(unstamped), None);
    }

    #[tokio::test]
    async fn a_visit_lists_for_its_device_and_for_the_ones_no_device_owns() {
        let store = SqlitePageVisitStore::new(Database::in_memory());
        let (a, b) = (DeviceId::generate(), DeviceId::generate());
        store
            .record("task", "on-a", None, None, Some(&a))
            .await
            .unwrap();
        store
            .record("task", "on-b", None, None, Some(&b))
            .await
            .unwrap();
        store.record("task", "old", None, None, None).await.unwrap();
        let ids = |v: Vec<PageVisit>| {
            let mut ids: Vec<_> = v.into_iter().map(|v| v.page_id).collect();
            ids.sort();
            ids
        };
        assert_eq!(
            ids(store.list_recent(10, None, Some(&a)).await.unwrap()),
            ["old", "on-a"]
        );
        assert_eq!(
            ids(store.list_recent(10, None, Some(&b)).await.unwrap()),
            ["old", "on-b"]
        );
        assert_eq!(
            ids(store.list_recent(10, None, None).await.unwrap()),
            ["old", "on-a", "on-b"],
            "no device: every device's"
        );
        let top = store.list_top(10, None, Some(&a)).await.unwrap();
        assert_eq!(top.len(), 2);
        assert!(top.iter().all(|t| t.1 != "on-b"));
        let frequent = store.list_frequent(10, Some(&b)).await.unwrap();
        assert_eq!(ids(frequent), ["old", "on-b"]);
    }

    #[tokio::test]
    async fn page_visit_record_then_recent() {
        let store = SqlitePageVisitStore::new(Database::in_memory());
        store
            .record("oxplow/knowledge", "abc", None, None, None)
            .await
            .unwrap();
        store
            .record("task", "wi-1", None, None, None)
            .await
            .unwrap();
        let recent = store.list_recent(10, None, None).await.unwrap();
        assert_eq!(recent.len(), 2);
        // newest first
        assert_eq!(recent[0].page_kind, "task");
    }

    #[tokio::test]
    async fn page_visit_is_recorded_open_and_finishing_it_stores_how_long_it_lasted() {
        let store = SqlitePageVisitStore::new(Database::in_memory());
        let shown = store
            .record("oxplow/knowledge", "a", None, None, None)
            .await
            .unwrap();
        let other = store.record("task", "b", None, None, None).await.unwrap();
        assert_eq!(shown.duration_ms, None, "a visit starts with no length");
        store.finish(&shown.id, 4200).await.unwrap();
        let recent = store.list_recent(10, None, None).await.unwrap();
        let length = |id: &str| recent.iter().find(|v| v.id == id).unwrap().duration_ms;
        assert_eq!(length(&shown.id), Some(4200));
        assert_eq!(length(&other.id), None, "only the visit named is finished");
        assert!(
            store.finish("not-a-visit", 1).await.is_err(),
            "a visit id that doesn't parse is an error"
        );
    }

    #[tokio::test]
    async fn page_visit_top_groups_correctly() {
        let store = SqlitePageVisitStore::new(Database::in_memory());
        store
            .record("oxplow/knowledge", "a", None, None, None)
            .await
            .unwrap();
        store
            .record("oxplow/knowledge", "a", None, None, None)
            .await
            .unwrap();
        store
            .record("oxplow/knowledge", "b", None, None, None)
            .await
            .unwrap();
        let top = store.list_top(10, None, None).await.unwrap();
        assert_eq!(top[0].1, "a");
        assert_eq!(top[0].2, 2);
    }

    #[tokio::test]
    async fn page_visit_forget_clears_only_target() {
        let store = SqlitePageVisitStore::new(Database::in_memory());
        store
            .record("oxplow/knowledge", "a", None, None, None)
            .await
            .unwrap();
        store
            .record("oxplow/knowledge", "b", None, None, None)
            .await
            .unwrap();
        store.forget_page("oxplow/knowledge", "a").await.unwrap();
        let recent = store.list_recent(10, None, None).await.unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].page_id, "b");
    }

    #[tokio::test]
    async fn page_visit_recent_filters_by_thread() {
        let store = SqlitePageVisitStore::new(Database::in_memory());
        store
            .record("oxplow/knowledge", "a", None, Some("thr1"), None)
            .await
            .unwrap();
        store
            .record("oxplow/knowledge", "b", None, Some("thr2"), None)
            .await
            .unwrap();
        store
            .record("oxplow/knowledge", "c", None, None, None)
            .await
            .unwrap();
        let in_thread = store.list_recent(10, Some("thr1"), None).await.unwrap();
        assert_eq!(in_thread.len(), 1);
        assert_eq!(in_thread[0].page_id, "a");
        let global = store.list_recent(10, None, None).await.unwrap();
        assert_eq!(global.len(), 3);
    }

    #[tokio::test]
    async fn page_visit_top_filters_by_thread() {
        let store = SqlitePageVisitStore::new(Database::in_memory());
        store
            .record("oxplow/knowledge", "a", None, Some("thr1"), None)
            .await
            .unwrap();
        store
            .record("oxplow/knowledge", "a", None, Some("thr1"), None)
            .await
            .unwrap();
        store
            .record("oxplow/knowledge", "a", None, Some("thr2"), None)
            .await
            .unwrap();
        store
            .record("oxplow/knowledge", "b", None, Some("thr1"), None)
            .await
            .unwrap();
        let in_thread = store.list_top(10, Some("thr1"), None).await.unwrap();
        // a appears twice in b-1, b once
        assert_eq!(in_thread[0].1, "a");
        assert_eq!(in_thread[0].2, 2);
        assert_eq!(in_thread[1].1, "b");
        assert_eq!(in_thread[1].2, 1);
    }

    #[tokio::test]
    async fn usage_event_round_trip() {
        let store = SqliteUsageStore::new(Database::in_memory());
        store
            .record("agent_turn_started", serde_json::json!({"thread": "b-1"}))
            .await
            .unwrap();
        let recent = store.list_recent(10).await.unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].kind, "agent_turn_started");
    }

    #[tokio::test]
    async fn code_quality_scan_lifecycle() {
        let store = SqliteCodeQualityStore::new(Database::in_memory());
        let id = store
            .create_scan("metrics", "workspace", "working", "all")
            .await
            .unwrap();
        store
            .finish_scan_with_findings(
                id,
                vec![CodeQualityFinding {
                    id: 0,
                    scan_id: id,
                    path: "src/main.rs".into(),
                    start_line: 10,
                    end_line: 50,
                    kind: "complexity".into(),
                    metric_value: 14.0,
                    extra_json: None,
                }],
            )
            .await
            .unwrap();
        let scans = store.list_scans(10).await.unwrap();
        assert_eq!(scans.len(), 1);
        assert_eq!(scans[0].status, CodeQualityScanStatus::Done);
        let findings = store.list_findings(id).await.unwrap();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].metric_value, 14.0);
    }

    /// Every finding of a finished scan gets its file edge, filed without
    /// replacing anything (a new row's id has no edges): measured 200 ms →
    /// 84 ms for 5000 findings in a debug build.
    #[tokio::test]
    async fn every_finding_of_a_finished_scan_gets_its_file_edge() {
        let db = Database::in_memory();
        let store = SqliteCodeQualityStore::new(db.clone());
        let id = store
            .create_scan("duplication", "w", "working", "all")
            .await
            .unwrap();
        let findings: Vec<CodeQualityFinding> = (0..300)
            .map(|i| CodeQualityFinding {
                id: 0,
                scan_id: id,
                path: format!("src/f{}.rs", i % 40),
                start_line: 1,
                end_line: 12,
                kind: "duplicate-block".into(),
                metric_value: 12.0,
                extra_json: None,
            })
            .collect();
        store.finish_scan_with_findings(id, findings).await.unwrap();
        let (findings, edges) = db
            .call(|conn| {
                Ok((
                    conn.query_row("SELECT count(*) FROM code_quality_finding", [], |r| {
                        r.get::<_, i64>(0)
                    })?,
                    conn.query_row(
                        "SELECT count(DISTINCT source_uri) FROM page_ref
                          WHERE source_resource = 'oxplow/finding'",
                        [],
                        |r| r.get::<_, i64>(0),
                    )?,
                ))
            })
            .await
            .unwrap();
        assert_eq!((findings, edges), (300, 300));
    }

    /// The boot repair restates edges from a listing it took earlier: a
    /// finding a newer scan replaced meanwhile gets no edge back.
    #[tokio::test]
    async fn restating_edges_skips_findings_that_are_gone() {
        let db = Database::in_memory();
        let store = SqliteCodeQualityStore::new(db.clone());
        let scan = store
            .create_scan("duplication", "w", "working", "all")
            .await
            .unwrap();
        let finding = CodeQualityFinding {
            id: 0,
            scan_id: scan,
            path: "src/a.rs".into(),
            start_line: 1,
            end_line: 12,
            kind: "duplicate-block".into(),
            metric_value: 12.0,
            extra_json: None,
        };
        store
            .finish_scan_with_findings(scan, vec![finding.clone()])
            .await
            .unwrap();
        let listed = store.list_all_findings_for_backfill().await.unwrap();
        // A newer scan replaces the first, and its findings and edges go.
        let newer = store
            .create_scan("duplication", "w", "working", "all")
            .await
            .unwrap();
        store
            .finish_scan_with_findings(newer, vec![])
            .await
            .unwrap();
        store.restate_finding_edges(listed).await.unwrap();
        let edges: i64 = db
            .call(|conn| {
                conn.query_row(
                    "SELECT count(*) FROM page_ref WHERE source_resource = 'oxplow/finding'",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(edges, 0, "the finding is gone, so is its edge");
    }

    /// A rescan writes what changed: a finding the replaced scan already had
    /// moves to the new one, keeping its id and edge (a link to it stays
    /// good), each copy of equal findings counting once.
    #[tokio::test]
    async fn a_rescan_keeps_the_findings_that_did_not_change() {
        let db = Database::in_memory();
        let store = SqliteCodeQualityStore::new(db.clone());
        let finding = |path: &str, line: i32| CodeQualityFinding {
            id: 0,
            scan_id: 0,
            path: path.into(),
            start_line: line,
            end_line: line + 11,
            kind: "duplicate-block".into(),
            metric_value: 12.0,
            extra_json: None,
        };
        let scan = |findings: Vec<CodeQualityFinding>| {
            let store = store.clone();
            async move {
                let id = store
                    .create_scan("duplication", "w", "working", "all")
                    .await
                    .unwrap();
                store.finish_scan_with_findings(id, findings).await.unwrap();
                id
            }
        };
        let rows = || async {
            db.call(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT f.id, f.scan_id, f.path, f.start_line,
                            (SELECT count(*) FROM page_ref r
                              WHERE r.source_uri = uri('oxplow/finding', 'id', f.id))
                       FROM code_quality_finding f ORDER BY f.id",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i32>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .unwrap()
        };
        scan(vec![
            finding("same.rs", 1),
            finding("twice.rs", 5),
            finding("twice.rs", 5),
            finding("moved.rs", 1),
        ])
        .await;
        let before: Vec<i64> = rows().await.iter().map(|r| r.0).collect();
        let newer = scan(vec![
            finding("moved.rs", 3),
            finding("twice.rs", 5),
            finding("same.rs", 1),
        ])
        .await;
        let after = rows().await;
        assert_eq!(
            after
                .iter()
                .map(|r| (r.1, r.2.as_str(), r.3, r.4))
                .collect::<Vec<_>>(),
            [
                (newer, "same.rs", 1, 1),
                (newer, "twice.rs", 5, 1),
                (newer, "moved.rs", 3, 1)
            ]
        );
        assert_eq!(after[0].0, before[0], "the same finding, the same id");
        assert!(before[1..3].contains(&after[1].0), "one of the two copies");
        assert!(!before.contains(&after[2].0), "a moved one is new");
        let edges: i64 = db
            .call(|c| {
                c.query_row(
                    "SELECT count(*) FROM page_ref WHERE source_resource = 'oxplow/finding'",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(edges, 3, "what went took its edge");
    }

    /// Replacing a scope's older scans deletes their finding edges by key,
    /// never by walking every finding edge in page_ref.
    #[tokio::test]
    async fn superseded_finding_edges_are_deleted_by_key() {
        let db = Database::in_memory();
        let plan: Vec<String> = db
            .call(|conn| {
                let mut stmt = conn.prepare(&format!(
                    "EXPLAIN QUERY PLAN {}",
                    super::SUPERSEDED_FINDING_EDGES_DELETE
                ))?;
                let rows = stmt.query_map([1_i64], |r| r.get::<_, String>(3))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .unwrap();
        assert!(
            plan.iter()
                .any(|l| l.starts_with("SEARCH page_ref") && l.ends_with("(source_uri=?)")),
            "{plan:#?}"
        );
    }

    /// A scan's findings land with it in one write, and a newer finished
    /// scan of the same tool and scope replaces the older ones — their
    /// findings and file edges with them — while other scopes stay.
    #[tokio::test]
    async fn a_finished_scan_replaces_its_scopes_older_scans() {
        let db = Database::in_memory();
        let store = SqliteCodeQualityStore::new(db.clone());
        let finding = |path: &str| CodeQualityFinding {
            id: 0,
            scan_id: 0,
            path: path.into(),
            start_line: 1,
            end_line: 12,
            kind: "duplicate-block".into(),
            metric_value: 12.0,
            extra_json: None,
        };
        let scan = |scope: &'static str| {
            let store = &store;
            async move {
                store
                    .create_scan("duplication", scope, "working", "x")
                    .await
                    .unwrap()
            }
        };
        let old = scan("change 1").await;
        store
            .finish_scan_with_findings(old, vec![finding("a.rs"), finding("b.rs")])
            .await
            .unwrap();
        let other = scan("change 2").await;
        store
            .finish_scan_with_findings(other, vec![finding("c.rs")])
            .await
            .unwrap();
        let new = scan("change 1").await;
        store
            .finish_scan_with_findings(new, vec![finding("a.rs")])
            .await
            .unwrap();

        let mut ids: Vec<i64> = store
            .list_scans(10)
            .await
            .unwrap()
            .iter()
            .map(|s| s.id)
            .collect();
        ids.sort();
        assert_eq!(ids, vec![other, new]);
        assert_eq!(
            store.list_scans(10).await.unwrap()[0].status,
            CodeQualityScanStatus::Done
        );
        assert_eq!(store.list_findings(new).await.unwrap().len(), 1);
        assert!(store.list_findings(old).await.unwrap().is_empty());
        let edges: i64 = db
            .call(|c| {
                c.query_row(
                    "SELECT count(*) FROM page_ref WHERE source_resource = 'oxplow/finding'",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(
            edges, 2,
            "one edge each for the new scan's and change 2's findings"
        );
    }

    #[tokio::test]
    async fn snapshot_capture_then_list() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        store
            .capture(FileSnapshot {
                id: 0,
                stream_id: StreamId::new(1),
                path: "src/foo.rs".into(),
                blob_hash: Some("abc".into()),
                size_bytes: 42,
                captured_at: Timestamp::now(),
                storage: SnapshotStorage::Oxplow,
                snapshot_id: None,
                mtime_ms: None,
                content_hash: None,
            })
            .await
            .unwrap();
        let list = store.list_for_path("src/foo.rs").await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].size_bytes, 42);
        // The same row, published as `v_snapshot_file`.
        let published = db
            .read(|tx| {
                let rows = || -> rusqlite::Result<Vec<(String, String, i64)>> {
                    let mut st =
                        tx.prepare("SELECT path, storage, size_bytes FROM v_snapshot_file")?;
                    let rows = st
                        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok(rows)
                };
                rows().map_err(|e| DomainError::Storage(e.to_string()))
            })
            .await
            .unwrap();
        assert_eq!(
            published,
            vec![("src/foo.rs".to_string(), "oxplow".to_string(), 42)]
        );
    }

    #[tokio::test]
    async fn capture_round_trips_storage_class() {
        let db = Database::in_memory();
        // file_snapshot.stream_id FK → seed a stream first.
        seed_snapshots(&db, &[(1, "seed.txt", Some("h0"), false)]).await;
        let store = SqliteSnapshotStore::new(db);
        // A git-backed row: blob_hash holds the git OID, storage = Git.
        let id = store
            .capture(FileSnapshot {
                id: 0,
                stream_id: StreamId::new(1),
                path: "src/clean.rs".into(),
                blob_hash: Some("deadbeefcafe".into()),
                size_bytes: 10,
                captured_at: Timestamp::now(),
                storage: SnapshotStorage::Git,
                snapshot_id: None,
                mtime_ms: None,
                content_hash: None,
            })
            .await
            .unwrap();
        let got = store.get(id).await.unwrap().unwrap();
        assert_eq!(got.storage, SnapshotStorage::Git);
        assert_eq!(got.blob_hash.as_deref(), Some("deadbeefcafe"));
        assert!(got.storage.has_bytes());

        // A deletion tombstone: NULL hash, storage = Deleted.
        let del = store
            .capture(FileSnapshot {
                id: 0,
                stream_id: StreamId::new(1),
                path: "src/clean.rs".into(),
                blob_hash: None,
                size_bytes: 0,
                captured_at: Timestamp::now(),
                storage: SnapshotStorage::Deleted,
                snapshot_id: None,
                mtime_ms: None,
                content_hash: None,
            })
            .await
            .unwrap();
        let got = store.get(del).await.unwrap().unwrap();
        assert_eq!(got.storage, SnapshotStorage::Deleted);
        assert!(!got.storage.has_bytes());
    }

    #[tokio::test]
    async fn stats_for_snapshot_classifies_created_modified_deleted() {
        let db = Database::in_memory();
        seed_stream(&db, 1);
        let store = SqliteSnapshotStore::new(db.clone());
        let stream = StreamId::new(1);

        // Parent 1: baseline of three paths.
        let p1 = store.create_snapshot(stream).await.unwrap();
        for path in ["a.txt", "b.txt", "c.txt"] {
            store
                .capture(FileSnapshot {
                    id: 0,
                    stream_id: stream,
                    path: path.into(),
                    blob_hash: Some(format!("h-{path}-v1")),
                    size_bytes: 10,
                    captured_at: Timestamp::now(),
                    storage: SnapshotStorage::Oxplow,
                    snapshot_id: Some(p1),
                    mtime_ms: None,
                    content_hash: None,
                })
                .await
                .unwrap();
        }

        // Parent 2: a modified, c deleted (a tombstone row), d created.
        let p2 = store.create_snapshot(stream).await.unwrap();
        store
            .capture(FileSnapshot {
                id: 0,
                stream_id: stream,
                path: "a.txt".into(),
                blob_hash: Some("h-a.txt-v2".into()),
                size_bytes: 20,
                captured_at: Timestamp::now(),
                storage: SnapshotStorage::Oxplow,
                snapshot_id: Some(p2),
                mtime_ms: None,
                content_hash: None,
            })
            .await
            .unwrap();
        store
            .capture(FileSnapshot {
                id: 0,
                stream_id: stream,
                path: "c.txt".into(),
                blob_hash: None,
                size_bytes: 0,
                captured_at: Timestamp::now(),
                storage: SnapshotStorage::Deleted,
                snapshot_id: Some(p2),
                mtime_ms: None,
                content_hash: None,
            })
            .await
            .unwrap();
        store
            .capture(FileSnapshot {
                id: 0,
                stream_id: stream,
                path: "d.txt".into(),
                blob_hash: Some("h-d.txt-v1".into()),
                size_bytes: 5,
                captured_at: Timestamp::now(),
                storage: SnapshotStorage::Oxplow,
                snapshot_id: Some(p2),
                mtime_ms: None,
                content_hash: None,
            })
            .await
            .unwrap();

        let summary = store.stats_for_snapshot(p2).await.unwrap();
        assert_eq!(summary.created, 1, "d.txt is new");
        assert_eq!(summary.modified, 1, "a.txt had a prior hash");
        assert_eq!(summary.deleted, 1, "c.txt has no blob");
        assert_eq!(summary.total, 3);

        // The same classification, published: `v_snapshot_file.kind` is what a
        // snapshot did to each path (`added`, `modified`, `deleted`).
        let kinds = db
            .read(move |tx| {
                let rows = || -> rusqlite::Result<Vec<(String, Option<String>)>> {
                    let mut st = tx.prepare(
                        "SELECT path, kind FROM v_snapshot_file WHERE snapshot_id = ?1 ORDER BY path",
                    )?;
                    let rows = st
                        .query_map([p2], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok(rows)
                };
                rows().map_err(|e| DomainError::Storage(e.to_string()))
            })
            .await
            .unwrap();
        assert_eq!(
            kinds,
            vec![
                ("a.txt".to_string(), Some("modified".to_string())),
                ("c.txt".to_string(), Some("deleted".to_string())),
                ("d.txt".to_string(), Some("added".to_string())),
            ]
        );

        // p1 itself: three created rows, nothing else.
        let p1_summary = store.stats_for_snapshot(p1).await.unwrap();
        assert_eq!(p1_summary.created, 3);
        assert_eq!(p1_summary.modified, 0);
        assert_eq!(p1_summary.deleted, 0);
        assert_eq!(p1_summary.total, 3);
    }

    fn seed_stream(db: &Database, id: i64) {
        let conn = db.conn().unwrap();
        conn.execute(
            "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
             VALUES (?1, 'primary', 't', 'main', 'refs/heads/main', 'main', '/r', '2026-01-01', '2026-01-01')",
            params![id],
        ).unwrap();
    }
}
