//! `contribution_health` (V135, P7.C1): each extension contribution's health on this
//! machine — a provider instance, a collector. The policy (when a failure
//! disables, what gets logged) is the app's `contribution_health.rs`; these are
//! its row updates, each runnable on a caller's transaction so a
//! transition commits with its event.

use rusqlite::{named_params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::database::map_sql_err;
use crate::Database;
use oxplow_domain::events::schema::{ContributionDisabled, ContributionDisabledV1};
use oxplow_domain::run::Outcome;
use oxplow_domain::vocabulary::Vocabulary;
use oxplow_domain::{DomainError, Envelope, Timestamp};

/// Consecutive failures that disable a contribution.
pub const FAILURES_TO_DISABLE: i64 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Backoff { failures: i64 },
    Disabled { reason: String },
}

/// Count a failure and, at the threshold, disable the contribution and
/// append the event in the caller's transaction.
pub fn count_failure_tx(
    conn: &Connection,
    vocabulary: &Vocabulary,
    key: &ContributionKey,
    error: &str,
    at: &str,
) -> Result<Verdict, DomainError> {
    let failures = failed_tx(conn, key, error, at)?;
    if let Some(row) = get_tx(conn, key)?.filter(|row| row.state == "disabled") {
        return Ok(Verdict::Disabled {
            reason: row.reason.unwrap_or_default(),
        });
    }
    if failures < FAILURES_TO_DISABLE {
        return Ok(Verdict::Backoff { failures });
    }
    let reason = format!("{failures} failures in a row; the last: {error}");
    disable_tx(conn, key, &reason, DisabledBy::Oxplow, at)?;
    let uri = key.id().to_string();
    let event = Envelope::typed::<ContributionDisabled>(
        "system:extensions",
        &ContributionDisabledV1 {
            contribution: uri.clone(),
            reason: reason.clone(),
        },
    )
    .with_subject([uri]);
    crate::event_log_store::append_tx(conn, vocabulary, &event)?;
    Ok(Verdict::Disabled { reason })
}

/// Count the result of a kind store's completed run while it writes that run.
pub(crate) fn record_completion_tx(
    conn: &Connection,
    vocabulary: &Vocabulary,
    key: &ContributionKey,
    outcome: Outcome,
    error: Option<&str>,
    took_ms: Option<f64>,
) -> Result<(), DomainError> {
    let at = Timestamp::now().to_string();
    match outcome {
        Outcome::Ok => succeeded_tx(conn, key, took_ms, &at),
        Outcome::Failed | Outcome::Interrupted => {
            count_failure_tx(conn, vocabulary, key, error.unwrap_or("run failed"), &at).map(|_| ())
        }
        _ => Ok(()),
    }
}

/// Which contribution: the `namespace` it is named in, its `kind`
/// (`provider`, `collector`) and `contribution` (that provider's or
/// collector's id) — all three: a provider and a collector may share an id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContributionKey {
    pub namespace: String,
    pub contribution: String,
    pub kind: &'static str,
}

impl ContributionKey {
    /// The contribution it keys: its ref is how events and readers name it.
    pub fn id(&self) -> oxplow_domain::contribution::ContributionId {
        let kind = oxplow_domain::contribution::KINDS
            .iter()
            .map(|k| k.kind)
            .find(|k| k.segment() == self.kind)
            .expect("a health row's kind is a kind of contribution");
        oxplow_domain::contribution::ContributionId::new(&self.namespace, kind, &self.contribution)
    }
}

/// Who turned a contribution off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisabledBy {
    /// oxplow, because it kept failing.
    Oxplow,
    /// A person, by hand: it stays off when every stopped one is started.
    Person,
}

impl DisabledBy {
    pub fn as_str(self) -> &'static str {
        match self {
            DisabledBy::Oxplow => "oxplow",
            DisabledBy::Person => "person",
        }
    }
}

/// One `contribution_health` row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ContributionHealthRow {
    pub namespace: String,
    pub contribution: String,
    pub kind: String,
    /// `ok`, `failing` or `disabled`.
    pub state: String,
    pub reason: Option<String>,
    /// `oxplow` or `person`, while it is disabled.
    pub disabled_by: Option<String>,
    pub consecutive_failures: i64,
    pub last_ok_at: Option<String>,
    pub last_error: Option<String>,
    pub mean_ms: Option<f64>,
    pub next_due_at: Option<String>,
    pub updated_at: String,
}

const SELECT: &str = "SELECT namespace, contribution, kind, state, reason, consecutive_failures,
        last_ok_at, last_error, mean_ms, next_due_at, updated_at, disabled_by
        FROM contribution_health";

/// The row a [`ContributionKey`] names, its parameters `:namespace`, `:kind`,
/// `:contribution`.
const KEY: &str = "namespace = :namespace AND kind = :kind AND contribution = :contribution";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ContributionHealthRow> {
    Ok(ContributionHealthRow {
        namespace: r.get(0)?,
        contribution: r.get(1)?,
        kind: r.get(2)?,
        state: r.get(3)?,
        reason: r.get(4)?,
        consecutive_failures: r.get(5)?,
        last_ok_at: r.get(6)?,
        last_error: r.get(7)?,
        mean_ms: r.get(8)?,
        next_due_at: r.get(9)?,
        updated_at: r.get(10)?,
        disabled_by: r.get(11)?,
    })
}

/// The row for `key`, if it has one.
pub fn get_tx(
    c: &Connection,
    key: &ContributionKey,
) -> Result<Option<ContributionHealthRow>, DomainError> {
    c.query_row(
        &format!("{SELECT} WHERE {KEY}"),
        named_params! { ":namespace": key.namespace, ":kind": key.kind, ":contribution": key.contribution },
        row,
    )
    .optional()
    .map_err(map_sql_err)
}

/// Make sure `key` has a row (state `ok`).
fn ensure(c: &Connection, key: &ContributionKey, now: &str) -> Result<(), DomainError> {
    c.execute(
        "INSERT INTO contribution_health (namespace, contribution, kind, state, updated_at)
         VALUES (:namespace, :contribution, :kind, 'ok', :now)
         ON CONFLICT (namespace, kind, contribution) DO NOTHING",
        named_params! {
            ":namespace": key.namespace, ":kind": key.kind, ":contribution": key.contribution,
            ":now": now,
        },
    )
    .map(|_| ())
    .map_err(map_sql_err)
}

/// Count a failure; returns the failures in a row now. A disabled
/// contribution stays disabled.
pub fn failed_tx(
    c: &Connection,
    key: &ContributionKey,
    error: &str,
    now: &str,
) -> Result<i64, DomainError> {
    ensure(c, key, now)?;
    c.query_row(
        &format!(
            "UPDATE contribution_health SET
               consecutive_failures = consecutive_failures + 1,
               last_error = :error,
               state = CASE WHEN state = 'disabled' THEN 'disabled' ELSE 'failing' END,
               updated_at = :now
             WHERE {KEY}
             RETURNING consecutive_failures"
        ),
        named_params! {
            ":namespace": key.namespace, ":kind": key.kind, ":contribution": key.contribution,
            ":error": error, ":now": now,
        },
        |r| r.get(0),
    )
    .map_err(map_sql_err)
}

/// A success: the failure count starts over, the last error is cleared
/// (a disabled contribution keeps it: it says why), and `took_ms` (a timed run
/// or call; `None` for one that wasn't, like a start) joins the moving
/// average.
pub fn succeeded_tx(
    c: &Connection,
    key: &ContributionKey,
    took_ms: Option<f64>,
    now: &str,
) -> Result<(), DomainError> {
    ensure(c, key, now)?;
    c.execute(
        &format!(
            "UPDATE contribution_health SET
               consecutive_failures = 0,
               state = CASE WHEN state = 'disabled' THEN 'disabled' ELSE 'ok' END,
               last_ok_at = :now,
               last_error = CASE WHEN state = 'disabled' THEN last_error ELSE NULL END,
               mean_ms = CASE WHEN :took IS NULL THEN mean_ms
                              WHEN mean_ms IS NULL THEN :took
                              ELSE mean_ms + (:took - mean_ms) / 10.0 END,
               updated_at = :now
             WHERE {KEY}"
        ),
        named_params! {
            ":namespace": key.namespace, ":kind": key.kind, ":contribution": key.contribution,
            ":took": took_ms, ":now": now,
        },
    )
    .map(|_| ())
    .map_err(map_sql_err)
}

/// Disable it, saying why.
pub fn disable_tx(
    c: &Connection,
    key: &ContributionKey,
    reason: &str,
    by: DisabledBy,
    now: &str,
) -> Result<(), DomainError> {
    ensure(c, key, now)?;
    c.execute(
        &format!(
            "UPDATE contribution_health SET state = 'disabled', reason = :reason, disabled_by = :by,
               updated_at = :now
             WHERE {KEY}"
        ),
        named_params! {
            ":namespace": key.namespace, ":kind": key.kind, ":contribution": key.contribution,
            ":reason": reason, ":by": by.as_str(), ":now": now,
        },
    )
    .map(|_| ())
    .map_err(map_sql_err)
}

/// A person enabled it again: `ok`, its failure count starting over.
pub fn enable_tx(c: &Connection, key: &ContributionKey, now: &str) -> Result<(), DomainError> {
    ensure(c, key, now)?;
    c.execute(
        &format!(
            "UPDATE contribution_health SET state = 'ok', reason = NULL, disabled_by = NULL, consecutive_failures = 0,
               updated_at = :now
             WHERE {KEY}"
        ),
        named_params! {
            ":namespace": key.namespace, ":kind": key.kind, ":contribution": key.contribution,
            ":now": now,
        },
    )
    .map(|_| ())
    .map_err(map_sql_err)
}

/// When it should have run again by (`None`: it doesn't run on a
/// schedule — then a contribution without a row gets none).
pub fn set_next_due_tx(
    c: &Connection,
    key: &ContributionKey,
    next_due_at: Option<&str>,
    now: &str,
) -> Result<(), DomainError> {
    if next_due_at.is_some() {
        ensure(c, key, now)?;
    }
    c.execute(
        &format!("UPDATE contribution_health SET next_due_at = :due WHERE {KEY}"),
        named_params! {
            ":namespace": key.namespace, ":kind": key.kind, ":contribution": key.contribution,
            ":due": next_due_at,
        },
    )
    .map(|_| ())
    .map_err(map_sql_err)
}

#[derive(Clone)]
pub struct SqliteContributionHealthStore {
    db: Database,
}

impl SqliteContributionHealthStore {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    pub async fn get(
        &self,
        key: &ContributionKey,
    ) -> Result<Option<ContributionHealthRow>, DomainError> {
        let key = key.clone();
        self.db.read(move |c| get_tx(c, &key)).await
    }

    /// Forget `key`'s row: its contribution is gone.
    pub async fn remove(&self, key: &ContributionKey) -> Result<(), DomainError> {
        let key = key.clone();
        self.db
            .transaction(move |c| {
                c.execute(
                    &format!("DELETE FROM contribution_health WHERE {KEY}"),
                    named_params! { ":namespace": key.namespace, ":kind": key.kind, ":contribution": key.contribution },
                )
                .map_err(map_sql_err)?;
                Ok(())
            })
            .await
    }

    pub async fn list(&self) -> Result<Vec<ContributionHealthRow>, DomainError> {
        self.db
            .read(|c| {
                let mut st = c
                    .prepare(&format!("{SELECT} ORDER BY namespace, contribution"))
                    .map_err(map_sql_err)?;
                let rows = st.query_map([], row).map_err(map_sql_err)?;
                rows.collect::<rusqlite::Result<_>>().map_err(map_sql_err)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> ContributionKey {
        ContributionKey {
            namespace: "tracker".into(),
            contribution: "fake".into(),
            kind: "provider",
        }
    }

    /// Failures count up and a success starts them over; a disable sticks
    /// through both until an enable.
    #[tokio::test]
    async fn failures_count_and_a_disable_sticks_until_enabled() {
        let db = Database::in_memory();
        let store = SqliteContributionHealthStore::new(db.clone());
        let k = key();
        let n = db
            .transaction({
                let k = k.clone();
                move |tx| {
                    failed_tx(tx, &k, "a", "t1")?;
                    failed_tx(tx, &k, "b", "t2")
                }
            })
            .await
            .unwrap();
        assert_eq!(n, 2);
        let r = store.get(&k).await.unwrap().unwrap();
        assert_eq!(
            (r.state.as_str(), r.last_error.as_deref()),
            ("failing", Some("b"))
        );
        db.transaction({
            let k = k.clone();
            move |tx| succeeded_tx(tx, &k, Some(40.0), "t3")
        })
        .await
        .unwrap();
        let r = store.get(&k).await.unwrap().unwrap();
        assert_eq!(
            (r.state.as_str(), r.consecutive_failures, r.mean_ms),
            ("ok", 0, Some(40.0))
        );
        // A success ends the failure: no error is kept past it.
        assert_eq!(r.last_error, None);

        db.transaction({
            let k = k.clone();
            move |tx| {
                disable_tx(tx, &k, "broken", DisabledBy::Oxplow, "t4")?;
                failed_tx(tx, &k, "c", "t5")?;
                succeeded_tx(tx, &k, None, "t6")
            }
        })
        .await
        .unwrap();
        let r = store.get(&k).await.unwrap().unwrap();
        assert_eq!(
            (r.state.as_str(), r.reason.as_deref()),
            ("disabled", Some("broken"))
        );
        db.transaction({
            let k = k.clone();
            move |tx| enable_tx(tx, &k, "t7")
        })
        .await
        .unwrap();
        let r = store.get(&k).await.unwrap().unwrap();
        assert_eq!(
            (r.state.as_str(), r.reason, r.consecutive_failures),
            ("ok", None, 0)
        );
    }

    /// `v_contribution_health` counts the contribution's pending dead letters
    /// (by its consumer, or events naming it) and marks an overdue
    /// schedule unfresh.
    #[tokio::test]
    async fn the_view_counts_dead_letters_and_marks_a_missed_schedule() {
        let db = Database::in_memory();
        let k = key();
        db.transaction({
            let k = k.clone();
            move |tx| {
                set_next_due_tx(tx, &k, Some("2000-01-01T00:00:00.000000Z"), "t1")?;
                for (seq, subject) in [(1, "[\"oxplow:oxplow/provider?provider=tracker/fake\"]"), (2, "[]"), (3, "[]")] {
                    tx.execute(
                        "INSERT INTO event_log (seq, id, type, v, at, source, subject, payload)
                         VALUES (?1, 'e' || ?1, 'x.y', 1, 't', 's', ?2, '{}')",
                        rusqlite::params![seq, subject],
                    )
                    .map_err(map_sql_err)?;
                }
                for (consumer, seq, state) in [
                    ("some.consumer", 1, "pending"),
                    ("oxplow:oxplow/provider?provider=tracker/fake", 2, "pending"),
                    ("oxplow:oxplow/provider?provider=tracker/fake", 3, "discarded"),
                ] {
                    tx.execute(
                        "INSERT INTO event_dead_letter (consumer, event_seq, error, first_failed_at, last_failed_at, state)
                         VALUES (?1, ?2, 'boom', 't', 't', ?3)",
                        rusqlite::params![consumer, seq, state],
                    )
                    .map_err(map_sql_err)?;
                }
                Ok(())
            }
        })
        .await
        .unwrap();
        let (letters, fresh): (i64, i64) = db
            .read(|c| {
                c.query_row(
                    "SELECT dead_letters, fresh FROM v_contribution_health",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!((letters, fresh), (2, 0));
    }
}
