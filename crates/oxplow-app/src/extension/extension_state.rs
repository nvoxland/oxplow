//! Private state services over a host-owned project and execution context.
//! Namespace identity is never part of an extension's request. Writes compose
//! with the command bus transaction; no script or external wait runs here.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use oxplow_domain::extension_state::{Area, Namespace, Scope, Snapshot, Stamp, StateError};
use oxplow_domain::grant::{Decision, Need};
use oxplow_domain::run::{Mode, RunContext};
use rusqlite::Connection;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::commands::TxCtx;
use crate::extension::extension_catalog::ExtensionCatalog;

/// Only storage scope/area are selectable. Both remain in this host's project.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadInput {
    pub scope: Scope,
    pub area: Area,
}

/// Whole-namespace update, with no extension, path, SQL or authority fields.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteInput {
    pub scope: Scope,
    pub area: Area,
    pub expected: Option<Stamp>,
    pub schema_version: u32,
    pub values: BTreeMap<String, Value>,
}

#[derive(Debug, thiserror::Error)]
pub enum StateHostError {
    #[error("extension state access denied: {0}")]
    Denied(&'static str),
    #[error(transparent)]
    State(#[from] StateError),
}

/// Backend service bound to the primary project. It supplies no raw RPC surface.
/// Callers provide their already-owned connection, never open another transaction.
#[derive(Clone)]
pub struct StateHost {
    catalog: Arc<ExtensionCatalog>,
    project: PathBuf,
}

/// State reads for hosts that release the database between script calls.
/// This is separate from SQL: it exposes only the host-derived namespace.
#[derive(Clone)]
pub struct StateSource {
    host: StateHost,
    db: oxplow_db::Database,
}

impl StateSource {
    pub fn new(host: StateHost, db: oxplow_db::Database) -> Self {
        Self { host, db }
    }

    pub async fn snapshot(
        &self,
        run: RunContext,
        input: ReadInput,
    ) -> Result<Option<Snapshot>, StateHostError> {
        let host = self.host.clone();
        self.db
            .read_or(move |conn| {
                host.snapshot(conn, &run, input)
                    .map_err(|error| match error {
                        StateHostError::State(StateError::Storage(storage)) => {
                            oxplow_db::TxError::Storage(storage)
                        }
                        other => oxplow_db::TxError::Aborted(other),
                    })
            })
            .await
            .map_err(|error| match error {
                oxplow_db::TxError::Storage(storage) => {
                    StateHostError::State(StateError::Storage(storage))
                }
                oxplow_db::TxError::Aborted(other) => other,
            })
    }
}

impl StateSource {
    /// A capability implementation's script writes its extension's own
    /// namespace, in a transaction of its own: the same checks as
    /// [`StateHost::compare_exchange`] (the run declared `state.write`, is
    /// allowed it and live, the owner is the current deployment — before the
    /// write and again before it commits, which a refusal rolls back), but not
    /// inside a command's audited transaction: a verb is called by core, with
    /// no command around it. The run's trace counts the call.
    pub async fn write(
        &self,
        run: RunContext,
        input: WriteInput,
    ) -> Result<Snapshot, StateHostError> {
        let host = self.host.clone();
        self.db
            .transaction_or(move |tx| {
                let namespace = host
                    .authorize(&run, "state.write", input.scope, input.area)
                    .map_err(oxplow_db::TxError::Aborted)?;
                let snapshot = oxplow_db::extension_state_store::compare_exchange_tx(
                    tx,
                    &namespace,
                    input.expected,
                    input.schema_version,
                    &input.values,
                )
                .map_err(|error| match error {
                    StateError::Storage(storage) => oxplow_db::TxError::Storage(storage),
                    other => oxplow_db::TxError::Aborted(StateHostError::State(other)),
                })?;
                host.authorize(&run, "state.write", input.scope, input.area)
                    .map_err(oxplow_db::TxError::Aborted)?;
                Ok(snapshot)
            })
            .await
            .map_err(|error| match error {
                oxplow_db::TxError::Storage(storage) => {
                    StateHostError::State(StateError::Storage(storage))
                }
                oxplow_db::TxError::Aborted(other) => other,
            })
    }
}

impl StateHost {
    pub fn new(catalog: Arc<ExtensionCatalog>, project: PathBuf) -> Self {
        let project = catalog.project_of(&project).checkout().to_path_buf();
        Self { catalog, project }
    }

    /// Read on the caller's snapshot, including a command composer's connection.
    pub fn snapshot(
        &self,
        conn: &Connection,
        run: &RunContext,
        input: ReadInput,
    ) -> Result<Option<Snapshot>, StateHostError> {
        let namespace = self.authorize(run, "state.read", input.scope, input.area)?;
        let snapshot = oxplow_db::extension_state_store::snapshot_tx(conn, &namespace)?;
        self.authorize(run, "state.read", input.scope, input.area)?;
        run.trace().count("state.read");
        run.used_scope("state.read");
        Ok(snapshot)
    }

    /// Trusted native handlers only: persist alongside their audit/domain writes.
    /// The returned values stay private; public command results should use only
    /// the stamp, and private inputs need audit/proposal handling before exposure.
    /// Propagate storage errors to abort the outer transaction, including a
    /// failure to release or roll back the publication savepoint.
    pub fn compare_exchange(
        &self,
        ctx: &TxCtx<'_>,
        input: &WriteInput,
    ) -> Result<Snapshot, StateHostError> {
        if ctx.run.mode() == Mode::Pure {
            return Err(StateHostError::Denied("a pure run cannot change state"));
        }
        if ctx.conn.is_autocommit() || ctx.events.cause.is_none() {
            return Err(StateHostError::Denied(
                "state changes require the caller's audited transaction",
            ));
        }
        let namespace = self.authorize(ctx.run, "state.write", input.scope, input.area)?;
        // If a live check rejects publication, leave no mutation even if the
        // trusted caller catches the error and continues its outer transaction.
        ctx.conn
            .execute_batch("SAVEPOINT extension_state_publication")
            .map_err(storage)?;
        let result = (|| {
            let snapshot = oxplow_db::extension_state_store::compare_exchange_tx(
                ctx.conn,
                &namespace,
                input.expected,
                input.schema_version,
                &input.values,
            )?;
            self.authorize(ctx.run, "state.write", input.scope, input.area)?;
            Ok(snapshot)
        })();
        match result {
            Ok(snapshot) => {
                ctx.conn
                    .execute_batch("RELEASE extension_state_publication")
                    .map_err(storage)?;
                ctx.trace.count("state.write");
                ctx.run.used_scope("state.write");
                Ok(snapshot)
            }
            Err(error) => {
                ctx.conn
                    .execute_batch(
                        "ROLLBACK TO extension_state_publication; RELEASE extension_state_publication",
                    )
                    .map_err(storage)?;
                Err(error)
            }
        }
    }

    fn authorize(
        &self,
        run: &RunContext,
        service: &str,
        scope: Scope,
        area: Area,
    ) -> Result<Namespace, StateHostError> {
        // The namespace's: extensions sharing one share their private state.
        self.with_owner(run, service, |ext| Namespace {
            namespace: ext.namespace.clone(),
            scope,
            area,
        })
    }

    /// Shared private-service ownership boundary. The callback reads captured
    /// declaration data only; it cannot accept an owner from service arguments.
    pub(crate) fn with_owner<T>(
        &self,
        run: &RunContext,
        service: &str,
        read: impl FnOnce(&crate::extension::extensions::Extension) -> T,
    ) -> Result<T, StateHostError> {
        if !run.declares_scope(service) {
            return Err(StateHostError::Denied("the service was not declared"));
        }
        if !matches!(run.decide(Need::Scope(service.into())), Decision::Allowed) {
            return Err(StateHostError::Denied("live run authority refused access"));
        }
        self.with_contribution_owner(run, read)
    }

    /// The extension a run's contribution belongs to, when it is live and
    /// enabled; no service need be declared. A core command a script composes
    /// runs as that contribution, so this names the composing extension.
    pub(crate) fn with_contribution_owner<T>(
        &self,
        run: &RunContext,
        read: impl FnOnce(&crate::extension::extensions::Extension) -> T,
    ) -> Result<T, StateHostError> {
        let owner = run
            .contribution_ref()
            .filter(|owner| owner.id.problem().is_none())
            .ok_or(StateHostError::Denied(
                "a valid contribution owner is required",
            ))?;
        self.with_owner_ref(owner, read)
    }

    /// [`Self::with_contribution_owner`] for the contribution whose script
    /// composed `run`'s command; none when the command was run directly.
    pub(crate) fn with_composer<T>(
        &self,
        run: &RunContext,
        read: impl FnOnce(&crate::extension::extensions::Extension) -> T,
    ) -> Result<T, StateHostError> {
        let owner = run
            .composed_by()
            .filter(|owner| owner.id.problem().is_none())
            .ok_or(StateHostError::Denied("no extension composed this"))?;
        self.with_owner_ref(owner, read)
    }

    fn with_owner_ref<T>(
        &self,
        owner: &oxplow_domain::run::ContributionRef,
        read: impl FnOnce(&crate::extension::extensions::Extension) -> T,
    ) -> Result<T, StateHostError> {
        let snapshot = self.catalog.live_snapshot(&self.project);
        // A run that holds no generation (a collector's, an effect's, a
        // job's) is decided by the checks below: its extension's version,
        // enabled state and declaration.
        if owner
            .generation
            .as_deref()
            .is_some_and(|generation| generation != snapshot.generation())
        {
            return Err(StateHostError::Denied(
                "the owning catalog generation is not current",
            ));
        }
        let ext = crate::extension::extensions::owner(snapshot.extensions(), &owner.extension)
            .filter(|ext| {
                ext.enabled
                    && ext.version == owner.version
                    && ext.contributions.iter().any(|item| item.id == owner.id)
            })
            .ok_or(StateHostError::Denied(
                "the contribution is not currently enabled",
            ))?;
        Ok(read(ext))
    }
}

fn storage(error: rusqlite::Error) -> StateHostError {
    StateError::Storage(oxplow_db::map_sql_err(error)).into()
}
