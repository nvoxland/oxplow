//! Where a symbol URI points (`.context/language-support.md` "Symbols"):
//! the current symbol is its `v_symbol` row; a URI pinned to a version
//! (`rev=snap:<id>`, `rev=git:<sha>`) is found by extracting the file as it was
//! then. A pin whose version is gone — a pruned snapshot, an unknown
//! commit — or no longer holds the symbol falls back to the current one,
//! flagged, rather than a dead link.

use std::path::Path;

use oxplow_domain::uri::build;
use oxplow_domain::uri::resources::SYMBOL;
use oxplow_domain::vcs::Revision;
use oxplow_domain::{DomainError, StreamId};
use serde::{Deserialize, Serialize};

use crate::Services;

/// Where a symbol is: its file and the line/column of its name (1-based),
/// at `revision` when the ref pinned one that still holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SymbolLocation {
    pub path: String,
    pub line: u32,
    pub col: u32,
    pub revision: Option<Revision>,
    /// The ref pinned a version that's gone (or no longer holds it): this
    /// is the current symbol instead.
    pub version_gone: bool,
}

/// Where `r` points in `stream` (working in `ws`), or `None` when it isn't
/// a symbol there now (and its pinned version, if any, doesn't have it
/// either).
pub async fn resolve(
    svc: &Services,
    stream: StreamId,
    ws: &Path,
    r: &str,
) -> Result<Option<SymbolLocation>, DomainError> {
    let parsed = build::parse_resource(r, SYMBOL)
        .map_err(|_| DomainError::Invalid(format!("`{r}` isn't a symbol URI")))?;
    let (Some(path), Some(symbol)) = (parsed.param("path"), parsed.param("symbol")) else {
        return Err(DomainError::Invalid(format!(
            "`{r}` names no path and symbol"
        )));
    };
    let mut version_gone = false;
    if let Some(rev) = parsed.param("rev") {
        let revision: Revision = rev
            .parse()
            .map_err(|e: String| DomainError::Invalid(format!("`{r}`: {e}")))?;
        match at_revision(svc, ws, path, symbol, &revision).await {
            Some(found) => return Ok(Some(found)),
            None => version_gone = true,
        }
    }
    let current = build::symbol_uri(path, symbol);
    let id = stream.value();
    let row = svc
        .db
        .read(move |tx| {
            tx.query_row(
                "SELECT path, line, col FROM v_symbol WHERE stream_id = ?1 AND uri = ?2",
                rusqlite::params![id, current],
                |row| Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?)),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e),
            })
            .map_err(oxplow_db::map_sql_err)
        })
        .await?;
    Ok(row.map(|(path, line, col)| SymbolLocation {
        path,
        line,
        col,
        revision: None,
        version_gone,
    }))
}

/// What an anchor's text is now, against its pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum AnchorState {
    /// Its text is what it was at its pin.
    Current,
    /// Its text changed since its pin.
    Changed,
    /// It isn't in this stream (its symbol or file is gone).
    Missing,
    /// It names no version to compare with.
    Unpinned,
    /// Its pinned version is gone (a pruned snapshot, an unknown commit),
    /// or no longer holds it: there's nothing to compare with.
    PinGone,
}

impl AnchorState {
    pub fn as_str(self) -> &'static str {
        match self {
            AnchorState::Current => "current",
            AnchorState::Changed => "changed",
            AnchorState::Missing => "missing",
            AnchorState::Unpinned => "unpinned",
            AnchorState::PinGone => "pin_gone",
        }
    }
}

/// An anchor as read in a stream: where it is now (its file and lines,
/// 1-based, inclusive) and whether its text is still what it was pinned at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchor {
    pub path: Option<String>,
    pub from: Option<u32>,
    pub to: Option<u32>,
    pub state: AnchorState,
}

/// What resolving anchors read, kept for one page run: each file's text
/// (now, or at a revision) and the definitions parsed from it, so ten steps
/// in one file read and parse it once.
#[derive(Default)]
pub struct AnchorReads {
    texts: std::collections::HashMap<(Option<String>, String), Option<std::sync::Arc<String>>>,
    defs: std::collections::HashMap<
        (Option<String>, String),
        std::sync::Arc<Vec<oxplow_code_metrics::Definition>>,
    >,
}

impl AnchorReads {
    /// `path`'s text in the worktree `ws` now (`rev` None), or at `rev`.
    async fn text(
        &mut self,
        svc: &Services,
        ws: &Path,
        rev: Option<&Revision>,
        path: &str,
    ) -> Option<std::sync::Arc<String>> {
        let key = (rev.map(|r| r.to_string()), path.to_string());
        if let Some(t) = self.texts.get(&key) {
            return t.clone();
        }
        let text = match rev {
            Some(rev) => svc.trees.read_at(ws, rev, path).await.ok().flatten(),
            None => tokio::fs::read(ws.join(path)).await.ok(),
        }
        .and_then(|b| String::from_utf8(b).ok())
        .map(std::sync::Arc::new);
        self.texts.insert(key, text.clone());
        text
    }

    /// The definitions in `path` now or at `rev`, parsed off the async
    /// threads; empty when the file isn't there.
    async fn defs(
        &mut self,
        svc: &Services,
        ws: &Path,
        rev: Option<&Revision>,
        path: &str,
    ) -> Option<std::sync::Arc<Vec<oxplow_code_metrics::Definition>>> {
        let key = (rev.map(|r| r.to_string()), path.to_string());
        if let Some(d) = self.defs.get(&key) {
            return Some(d.clone());
        }
        let text = self.text(svc, ws, rev, path).await?;
        let languages = svc.languages.current();
        let file = path.to_string();
        let defs = tokio::task::spawn_blocking(move || {
            oxplow_code_metrics::extract(&languages, &file, &text)
        })
        .await
        .ok()?;
        let defs = std::sync::Arc::new(defs);
        self.defs.insert(key, defs.clone());
        Some(defs)
    }
}

/// Where the anchor `uri` is in `stream`'s worktree `ws` now, and whether
/// its text changed since its pin: a symbol (`oxplow/symbol?path&symbol`)
/// is its definition, found by its id in the file as the worktree has it;
/// a file (`oxplow/file?path` with a view's `lines=a-b`) is those lines. A
/// `rev=snap:<id>` or `rev=git:<sha>` pins the version it was written
/// against: its text there is compared with its text now, line by line
/// without trailing spaces. Both sides are read the same way (the file,
/// parsed), never the index, which lags the worktree until a snapshot.
/// Refused: a URI that isn't a symbol or a file range, or a path that
/// leaves the worktree.
pub async fn anchor(
    svc: &Services,
    _stream: StreamId,
    ws: &Path,
    uri: &str,
    reads: &mut AnchorReads,
) -> Result<Anchor, DomainError> {
    use oxplow_domain::uri::OxplowUri;
    let invalid = |why: &str| DomainError::Invalid(format!("`{uri}` {why}"));
    let parsed = OxplowUri::parse(uri.trim()).map_err(|_| invalid("isn't an oxplow URI"))?;
    let path = parsed
        .param("path")
        .ok_or_else(|| invalid("names no path"))?
        .to_string();
    if std::path::Path::new(&path)
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(invalid("names a path outside the worktree"));
    }
    let pin: Option<Revision> = match parsed.param("rev") {
        Some(rev) => Some(rev.parse().map_err(|e: String| invalid(&e))?),
        None => None,
    };
    let missing = Anchor {
        path: None,
        from: None,
        to: None,
        state: AnchorState::Missing,
    };
    let resource = parsed.resource().to_string();
    // Its lines and text now, and its text at the pin (None: no pin;
    // Some(None): the pinned version, or it in that version, is gone).
    let (now, text_now, then): ((u32, u32), String, Option<Option<String>>) = if resource == SYMBOL
    {
        let symbol = parsed
            .param("symbol")
            .ok_or_else(|| invalid("names no symbol"))?;
        let Some(defs) = reads.defs(svc, ws, None, &path).await else {
            return Ok(missing);
        };
        let Some(d) = defs.iter().find(|d| d.id == symbol) else {
            return Ok(missing);
        };
        let range = (d.start_line, d.end_line);
        let text = reads.text(svc, ws, None, &path).await.unwrap_or_default();
        let then = match &pin {
            Some(rev) => Some(match reads.defs(svc, ws, Some(rev), &path).await {
                Some(old) => match (
                    old.iter().find(|d| d.id == symbol),
                    reads.text(svc, ws, Some(rev), &path).await,
                ) {
                    (Some(d), Some(t)) => Some(lines_of(&t, d.start_line, d.end_line)),
                    _ => None,
                },
                None => None,
            }),
            None => None,
        };
        (range, lines_of(&text, range.0, range.1), then)
    } else if resource == oxplow_domain::uri::resources::FILE {
        let (a, b) = parsed
            .view()
            .get("lines")
            .and_then(|l| line_range(l))
            .ok_or_else(|| invalid("names no `lines` (`#lines=3-9`)"))?;
        let Some(text) = reads.text(svc, ws, None, &path).await else {
            return Ok(missing);
        };
        let then = match &pin {
            Some(rev) => Some(
                reads
                    .text(svc, ws, Some(rev), &path)
                    .await
                    .map(|t| lines_of(&t, a, b)),
            ),
            None => None,
        };
        ((a, b), lines_of(&text, a, b), then)
    } else {
        return Err(invalid("isn't a symbol or a file range"));
    };
    let state = match then {
        None => AnchorState::Unpinned,
        Some(None) => AnchorState::PinGone,
        Some(Some(was)) if was == text_now => AnchorState::Current,
        Some(Some(_)) => AnchorState::Changed,
    };
    Ok(Anchor {
        path: Some(path),
        from: Some(now.0),
        to: Some(now.1),
        state,
    })
}

/// `a-b` (or `a`) as 1-based inclusive lines.
fn line_range(text: &str) -> Option<(u32, u32)> {
    let (a, b) = text.split_once('-').unwrap_or((text, text));
    let (a, b) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    (a >= 1 && b >= a).then_some((a, b))
}

/// Lines `a..=b` (1-based) of `text`, each without trailing spaces.
fn lines_of(text: &str, a: u32, b: u32) -> String {
    text.lines()
        .skip(a.saturating_sub(1) as usize)
        .take((b - a + 1) as usize)
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

/// `symbol` in the file at `path`, found as the file was at `revision`.
async fn at_revision(
    svc: &Services,
    ws: &Path,
    path: &str,
    symbol: &str,
    revision: &Revision,
) -> Option<SymbolLocation> {
    let Ok(Some(bytes)) = svc.trees.read_at(ws, revision, path).await else {
        return None;
    };
    let text = String::from_utf8(bytes).ok()?;
    let found = oxplow_code_metrics::extract(&svc.languages.current(), path, &text)
        .into_iter()
        .find(|d| d.id == symbol)?;
    Some(SymbolLocation {
        path: path.to_string(),
        line: found.name_line,
        col: found.name_col,
        revision: Some(revision.clone()),
        version_gone: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An anchor is resolved in the stream it is read in: where its symbol
    /// is now, and whether its text is still what it was at the pin.
    #[tokio::test]
    async fn an_anchor_is_current_changed_missing_or_unpinned() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        crate::test_fixtures::enable_language_packs(dir.path());
        let svc = Services::in_memory(dir.path()).await.unwrap();
        let stream = svc.streams.ensure_primary().await.unwrap().id;
        let then = "def keep():\n    return 1\n\ndef edit():\n    return 2\n";
        // Now: `keep` moved down a line, unchanged; `edit`'s body changed.
        let now = "\ndef keep():\n    return 1\n\ndef edit():\n    return 3\n";
        std::fs::create_dir_all(dir.path().join("lib")).unwrap();
        std::fs::write(dir.path().join("lib/m.py"), now).unwrap();
        let snap = svc.snapshot_store.create_snapshot(stream).await.unwrap();
        svc.snapshot_store
            .capture(oxplow_db::FileSnapshot {
                id: 0,
                stream_id: stream,
                path: "lib/m.py".into(),
                blob_hash: Some(svc.blobs.write(then.as_bytes()).unwrap()),
                size_bytes: then.len() as i64,
                captured_at: oxplow_domain::Timestamp::from_unix_ms(0),
                storage: oxplow_db::SnapshotStorage::Oxplow,
                snapshot_id: Some(snap),
                mtime_ms: Some(0),
                content_hash: None,
            })
            .await
            .unwrap();
        let rows = oxplow_code_metrics::extract(&svc.languages.current(), "lib/m.py", now)
            .into_iter()
            .map(|d| oxplow_db::SymbolRow {
                id: d.id.clone(),
                name: d.name.clone(),
                kind: d.kind.as_str().to_string(),
                container: None,
                signature: None,
                line: d.name_line.into(),
                col: d.name_col.into(),
                start_line: d.start_line.into(),
                start_col: d.start_col.into(),
                end_line: d.end_line.into(),
                end_col: d.end_col.into(),
            })
            .collect();
        // The stream's current version of the file, holding `now`'s symbols.
        svc.symbol_store
            .record_versions(vec![oxplow_db::FileVersion {
                path: "lib/m.py".into(),
                content_hash: crate::blob_store::BlobStore::hash(then.as_bytes()),
                language: "python".into(),
                language_fp: "test".into(),
                rows,
                relations: Vec::new(),
            }])
            .await
            .unwrap();
        let at = |uri: String| {
            let svc = &svc;
            let dir = dir.path().to_path_buf();
            async move {
                anchor(svc, stream, &dir, &uri, &mut AnchorReads::default())
                    .await
                    .unwrap()
            }
        };
        let keep = at(format!(
            "oxplow:oxplow/symbol?path=lib/m.py&rev=snap:{snap}&symbol=keep"
        ))
        .await;
        assert_eq!(
            (keep.state, keep.path.as_deref(), keep.from, keep.to),
            (AnchorState::Current, Some("lib/m.py"), Some(2), Some(3))
        );
        let edit = at(format!(
            "oxplow:oxplow/symbol?path=lib/m.py&rev=snap:{snap}&symbol=edit"
        ))
        .await;
        assert_eq!(edit.state, AnchorState::Changed);
        let gone = at(format!(
            "oxplow:oxplow/symbol?path=lib/m.py&rev=snap:{snap}&symbol=nope"
        ))
        .await;
        assert_eq!((gone.state, gone.path), (AnchorState::Missing, None));
        let loose = at("oxplow:oxplow/symbol?path=lib/m.py&symbol=keep".to_string()).await;
        assert_eq!(loose.state, AnchorState::Unpinned);
        let lost =
            at("oxplow:oxplow/symbol?path=lib/m.py&rev=snap:999999&symbol=keep".to_string()).await;
        assert_eq!(lost.state, AnchorState::PinGone);
        // The index lags the worktree: a line added above `keep` with no
        // snapshot since still finds it, unchanged, where it is now.
        std::fs::write(dir.path().join("lib/m.py"), format!("\n{now}")).unwrap();
        let moved = at(format!(
            "oxplow:oxplow/symbol?path=lib/m.py&rev=snap:{snap}&symbol=keep"
        ))
        .await;
        assert_eq!(
            (moved.state, moved.from, moved.to),
            (AnchorState::Current, Some(3), Some(4))
        );
        std::fs::write(dir.path().join("lib/m.py"), now).unwrap();
        // A file gone from the worktree is missing.
        std::fs::rename(dir.path().join("lib/m.py"), dir.path().join("lib/away.py")).unwrap();
        let away = at(format!(
            "oxplow:oxplow/symbol?path=lib/m.py&rev=snap:{snap}&symbol=keep"
        ))
        .await;
        assert_eq!(away.state, AnchorState::Missing);
        std::fs::rename(dir.path().join("lib/away.py"), dir.path().join("lib/m.py")).unwrap();
        // An anchor that isn't one, or leaves the worktree, is refused.
        for bad in [
            "oxplow:oxplow/task?id=tsk1".to_string(),
            "oxplow:oxplow/file?path=../outside.py#lines=1-2".to_string(),
            "oxplow:oxplow/file?path=lib/m.py".to_string(),
        ] {
            assert!(
                anchor(&svc, stream, dir.path(), &bad, &mut AnchorReads::default())
                    .await
                    .is_err(),
                "{bad}"
            );
        }
        // A file range pins its lines the same way.
        let lines = at(format!(
            "oxplow:oxplow/file?path=lib/m.py&rev=snap:{snap}#lines=1-2"
        ))
        .await;
        assert_eq!(
            (lines.state, lines.from, lines.to),
            (AnchorState::Changed, Some(1), Some(2))
        );
    }

    /// A current ref finds its row; a pin to a live snapshot finds the
    /// symbol where it was then; a pin to a snapshot that's gone falls back
    /// to the current symbol, flagged.
    #[tokio::test]
    async fn a_symbol_ref_resolves_now_at_its_version_and_past_a_gone_version() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        crate::test_fixtures::enable_language_packs(dir.path());
        let svc = Services::in_memory(dir.path()).await.unwrap();
        let stream = svc.streams.ensure_primary().await.unwrap().id;
        let old = "class Widget:\n    def spin(self): pass\n";
        let snap = svc.snapshot_store.create_snapshot(stream).await.unwrap();
        svc.snapshot_store
            .capture(oxplow_db::FileSnapshot {
                id: 0,
                stream_id: stream,
                path: "Lib/w.py".into(),
                blob_hash: Some(svc.blobs.write(old.as_bytes()).unwrap()),
                size_bytes: old.len() as i64,
                captured_at: oxplow_domain::Timestamp::from_unix_ms(0),
                storage: oxplow_db::SnapshotStorage::Oxplow,
                snapshot_id: Some(snap),
                mtime_ms: Some(0),
                content_hash: None,
            })
            .await
            .unwrap();
        // Now the method sits two lines lower.
        let rows = vec![oxplow_db::SymbolRow {
            id: "Widget::spin".into(),
            name: "spin".into(),
            kind: "method".into(),
            container: Some("Widget".into()),
            signature: None,
            line: 4,
            col: 9,
            start_line: 4,
            start_col: 5,
            end_line: 4,
            end_col: 25,
        }];
        // The stream's current version of the file, holding the moved method.
        svc.symbol_store
            .record_versions(vec![oxplow_db::FileVersion {
                path: "Lib/w.py".into(),
                content_hash: crate::blob_store::BlobStore::hash(old.as_bytes()),
                language: "python".into(),
                language_fp: "test".into(),
                rows,
                relations: Vec::new(),
            }])
            .await
            .unwrap();

        let now = resolve(
            &svc,
            stream,
            dir.path(),
            "oxplow:oxplow/symbol?path=Lib/w.py&symbol=Widget::spin",
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!((now.path.as_str(), now.line, now.col), ("Lib/w.py", 4, 9));
        assert!(!now.version_gone && now.revision.is_none());

        let then = resolve(
            &svc,
            stream,
            dir.path(),
            &format!("oxplow:oxplow/symbol?path=Lib/w.py&rev=snap:{snap}&symbol=Widget::spin"),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!((then.line, then.col), (2, 9));
        assert_eq!(then.revision, Some(Revision::Snapshot(snap)));

        let gone = resolve(
            &svc,
            stream,
            dir.path(),
            "oxplow:oxplow/symbol?path=Lib/w.py&rev=snap:999999&symbol=Widget::spin",
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!((gone.line, gone.version_gone), (4, true));

        assert!(resolve(
            &svc,
            stream,
            dir.path(),
            "oxplow:oxplow/symbol?path=Lib/w.py&symbol=Nope"
        )
        .await
        .unwrap()
        .is_none());
    }
}
