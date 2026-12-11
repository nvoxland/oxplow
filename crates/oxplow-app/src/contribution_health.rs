//! One failure policy for every extension contribution (P7.C1): a provider
//! instance, a collector, an effect (P8.D11).
//!
//! [`ContributionHealth`] keeps each contribution's `contribution_health` row (V135,
//! read as `v_contribution_health`). A failure counts; [`FAILURES_TO_DISABLE`]
//! in a row disable it — the row and `contribution.disabled@2` commit together
//! — and it stays off, across restarts, until a person runs
//! `oxplow.contribution.enable` (`contribution.enabled@1`). A success starts the count over.
//! What "off" means is the contribution's: the provider registry stops
//! the instance; a collector's scheduler skips it; an effect stops
//! reacting (`effect_triggers`).

use oxplow_domain::vocabulary::VocabularyHandle;
use std::sync::{Arc, Weak};
use std::time::Duration;

use oxplow_db::contribution_health_store::{self as store, ContributionHealthRow, ContributionKey};
use oxplow_db::Database;
use oxplow_domain::events::schema::{
    ContributionDisabled, ContributionDisabledV2, ContributionEnabled, ContributionEnabledV1,
};
use oxplow_domain::{CommandError, DomainError, Envelope};
use serde::Deserialize;

use crate::commands::{Handler, HandlerOutput, Invocation};

pub use store::{DisabledBy, Verdict, FAILURES_TO_DISABLE};
/// The command a person runs to enable a disabled contribution again.
pub const ENABLE: &str = "oxplow.contribution.enable";
/// The command a person runs to enable every disabled contribution again.
pub const ENABLE_ALL: &str = "oxplow.contribution.enable_all";
/// What a disable after failures is logged as.
const SOURCE: &str = "system:extensions";

/// The policy over `contribution_health`. A cheap handle: clone it.
#[derive(Clone)]
pub struct ContributionHealth {
    db: Database,
    vocabulary: VocabularyHandle,
}

/// How late a scheduled run may start: the collector and provider
/// schedulers each tick once a minute.
pub const SCHEDULER_TICK_MS: i64 = 60_000;

/// When a scheduled contribution should have run again by: its last run —
/// or now, when it's due and runs now — plus its interval, plus one
/// scheduler tick. Past it, `v_contribution_health.fresh` says it missed its
/// schedule.
pub fn next_due_ms(last_ms: Option<i64>, every_ms: i64, now_ms: i64) -> i64 {
    let ran = match last_ms {
        Some(last) if now_ms - last < every_ms => last,
        _ => now_ms,
    };
    ran + every_ms + SCHEDULER_TICK_MS
}

fn now() -> String {
    oxplow_domain::Timestamp::now().to_string()
}

fn disabled_event(key: &ContributionKey, reason: &str, by: DisabledBy, source: &str) -> Envelope {
    Envelope::typed::<ContributionDisabled>(
        source,
        &ContributionDisabledV2 {
            contribution: key.id().to_string(),
            reason: reason.to_string(),
            by: by,
        },
    )
    .with_subject([key.id().to_string()])
}

impl ContributionHealth {
    pub fn new(db: Database, vocabulary: VocabularyHandle) -> Self {
        Self { db, vocabulary }
    }

    /// Count a failure. The [`FAILURES_TO_DISABLE`]th in a row disables it
    /// (unless it already is), with the row and `contribution.disabled@2` in one
    /// transaction.
    pub async fn failed(&self, key: &ContributionKey, error: &str) -> Result<Verdict, DomainError> {
        let (key, error, vocabulary) = (key.clone(), error.to_string(), self.vocabulary.clone());
        self.db
            .transaction(move |tx| {
                store::count_failure_tx(tx, &vocabulary.current(), &key, &error, &now())
            })
            .await
    }

    /// A success: the count starts over; `took` (a timed run or call)
    /// joins its average.
    pub async fn succeeded(
        &self,
        key: &ContributionKey,
        took: Option<Duration>,
    ) -> Result<(), DomainError> {
        let key = key.clone();
        let ms = took.map(|t| t.as_secs_f64() * 1000.0);
        self.db
            .transaction(move |tx| store::succeeded_tx(tx, &key, ms, &now()))
            .await
    }

    /// Forget `key`: its contribution is gone (a removed provider instance).
    pub async fn forget(&self, key: &ContributionKey) -> Result<(), DomainError> {
        store::SqliteContributionHealthStore::new(self.db.clone())
            .remove(key)
            .await
    }

    /// Every contribution's health row.
    pub async fn list(&self) -> Result<Vec<ContributionHealthRow>, DomainError> {
        store::SqliteContributionHealthStore::new(self.db.clone())
            .list()
            .await
    }

    /// Disable it now, for `reason` — something other than a count of
    /// failures (a provider that no longer answers with its approved
    /// declarations). Logged once: already disabled, nothing changes.
    pub async fn disable(&self, key: &ContributionKey, reason: &str) -> Result<(), DomainError> {
        self.disable_as(key, reason, DisabledBy::Oxplow, SOURCE)
            .await
    }

    /// A person turned it off (`oxplow.contribution.disable`, logged as
    /// `source`).
    pub async fn turn_off(&self, key: &ContributionKey, source: &str) -> Result<(), DomainError> {
        let reason = format!("turned off by {source}");
        self.disable_as(key, &reason, DisabledBy::Person, source)
            .await
    }

    async fn disable_as(
        &self,
        key: &ContributionKey,
        reason: &str,
        by: DisabledBy,
        source: &str,
    ) -> Result<(), DomainError> {
        let (key, reason, vocabulary) = (key.clone(), reason.to_string(), self.vocabulary.clone());
        let source = source.to_string();
        self.db
            .transaction(move |tx| {
                let stopped = store::get_tx(tx, &key)?.filter(|r| r.state == "disabled");
                if let Some(row) = stopped {
                    // A person turning off one oxplow stopped makes it theirs:
                    // it stays off when the stopped ones are started.
                    if by == DisabledBy::Person && row.disabled_by.as_deref() != Some(by.as_str()) {
                        store::disable_tx(tx, &key, &reason, by, &now())?;
                    }
                    return Ok(());
                }
                store::disable_tx(tx, &key, &reason, by, &now())?;
                oxplow_db::event_log_store::append_tx(
                    tx,
                    &vocabulary.current(),
                    &disabled_event(&key, &reason, by, &source),
                )
                .map(|_| ())
            })
            .await
    }

    /// A person enabled it again (`oxplow.contribution.enable`, logged as `source`):
    /// `ok`, its count starting over, and `contribution.enabled@1`.
    pub async fn enable(&self, key: &ContributionKey, source: &str) -> Result<(), DomainError> {
        let (key, source, vocabulary) = (key.clone(), source.to_string(), self.vocabulary.clone());
        self.db
            .transaction(move |tx| {
                store::enable_tx(tx, &key, &now())?;
                let event = Envelope::typed::<ContributionEnabled>(
                    source.clone(),
                    &ContributionEnabledV1 {
                        contribution: key.id().to_string(),
                    },
                )
                .with_subject([key.id().to_string()]);
                oxplow_db::event_log_store::append_tx(tx, &vocabulary.current(), &event).map(|_| ())
            })
            .await
    }

    /// What a scheduler planned, in one transaction: each contribution's
    /// [`next_due_ms`], `None` for one that doesn't run on a schedule now
    /// (manual, not approved, disabled).
    pub async fn set_next_due(
        &self,
        plans: Vec<(ContributionKey, Option<i64>)>,
    ) -> Result<(), DomainError> {
        self.db
            .transaction(move |tx| {
                let now = now();
                for (key, due) in &plans {
                    let due = due.map(|ms| oxplow_domain::Timestamp::from_unix_ms(ms).to_string());
                    store::set_next_due_tx(tx, key, due.as_deref(), &now)?;
                }
                Ok(())
            })
            .await
    }

    /// Why it's disabled, when it is.
    pub async fn disabled_reason(
        &self,
        key: &ContributionKey,
    ) -> Result<Option<String>, DomainError> {
        Ok(self
            .get(key)
            .await?
            .filter(|r| r.state == "disabled")
            .map(|r| r.reason.unwrap_or_default()))
    }

    pub async fn get(
        &self,
        key: &ContributionKey,
    ) -> Result<Option<ContributionHealthRow>, DomainError> {
        let key = key.clone();
        self.db.read(move |c| store::get_tx(c, &key)).await
    }
}

/// Which kind of contribution `oxplow.contribution.enable` names.
#[derive(Deserialize, schemars::JsonSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Provider,
    Collector,
    Effect,
    /// A language of an extension's `languages:`: off, it leaves the language
    /// set at the next activation.
    Language,
}

impl Kind {
    fn parse(raw: &str) -> Option<Kind> {
        [
            Kind::Provider,
            Kind::Collector,
            Kind::Effect,
            Kind::Language,
        ]
        .into_iter()
        .find(|k| k.as_str() == raw)
    }

    fn as_str(self) -> &'static str {
        match self {
            Kind::Provider => "provider",
            Kind::Collector => "collector",
            Kind::Effect => "effect",
            Kind::Language => "language",
        }
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct EnableInput {
    /// The namespace it is named in (its extension's).
    namespace: String,
    /// `provider`, `collector` or `effect`: two kinds may share an id.
    kind: Kind,
    /// Its provider's, collector's or effect's id.
    contribution: String,
}

/// Turn one contribution back on (recorded first, so a provider's reconcile
/// sees it cleared). Something has to be there to enable: a contribution
/// with health (a collector has it once it failed), or a provider instance
/// the registry knows (enabled from Settings before it ever failed).
async fn enable_one(
    health: &ContributionHealth,
    providers: &crate::providers::ProviderRegistry,
    key: ContributionKey,
    kind: Kind,
    source: &str,
) -> Result<Option<ContributionHealthRow>, CommandError> {
    let instance = format!("{}/{}", key.namespace, key.contribution);
    if health.get(&key).await?.is_none()
        && (kind != Kind::Provider || providers.find(&instance).is_none())
    {
        return Err(CommandError::Invalid {
            field: Some("/contribution".into()),
            message: format!(
                "no {} `{instance}` has failed or is configured; there's nothing to enable",
                kind.as_str()
            ),
        });
    }
    health.enable(&key, source).await?;
    if kind == Kind::Provider {
        providers.reset(&instance).await;
        providers.reconcile().await;
    }
    Ok(health.get(&key).await?)
}

/// A language back on changes what is activated (the language set): ask for
/// the next activation.
fn reactivate_for(
    kind: Kind,
    activation: &Weak<crate::extension::extension_activation::ExtensionActivation>,
) {
    if kind == Kind::Language {
        if let Some(activation) = activation.upgrade() {
            activation.request();
        }
    }
}

/// `oxplow.contribution.enable { namespace, kind, contribution }`: a person
/// turns a contribution back on on this machine, clearing an automatic disable. A provider
/// instance starts again when the project's config enables it; a
/// collector runs at its next trigger. Human
/// only (an agent can't undo what stopped a failing contribution); logs
/// `contribution.enabled@1`.
pub fn enable_op(
    health: ContributionHealth,
    providers: Weak<crate::providers::ProviderRegistry>,
    activation: Weak<crate::extension::extension_activation::ExtensionActivation>,
) -> crate::commands::ops::Op {
    crate::commands::ops::Op::new(
        "extensions.enable",
        "enable",
        serde_json::to_value(schemars::schema_for!(EnableInput)).expect("schema serializes"),
        false,
        Handler::External(Arc::new(move |invocation: Invocation, input| {
            let actor = invocation.actor().clone();
            let (health, providers, activation) =
                (health.clone(), providers.clone(), activation.clone());
            Box::pin(async move {
                let EnableInput {
                    namespace,
                    kind,
                    contribution,
                } = serde_json::from_value(input).map_err(|e| CommandError::Invalid {
                    field: None,
                    message: e.to_string(),
                })?;
                let providers = providers.upgrade().ok_or_else(|| CommandError::Failed {
                    message: "the provider registry is gone".into(),
                })?;
                let key = ContributionKey {
                    namespace,
                    contribution,
                    kind: kind.as_str(),
                };
                let row = enable_one(&health, &providers, key, kind, &actor.source()).await?;
                reactivate_for(kind, &activation);
                Ok(HandlerOutput {
                    result: serde_json::to_value(row).expect("row serializes"),
                    ..HandlerOutput::default()
                })
            })
        })),
    )
}

/// `oxplow.contribution.disable { namespace, kind, contribution }`: a person
/// turns one contribution off on this machine without turning its extension
/// off: a language (it leaves the language set at the next activation, its
/// files parse no more and `v_language.enabled` says 0), a collector (it
/// doesn't run) or an effect (it doesn't react). A provider instance is
/// turned off in Settings, not here. The inverse is `oxplow.contribution.enable`.
/// Human only; logs `contribution.disabled@2`.
pub fn disable_op(
    health: ContributionHealth,
    activation: Weak<crate::extension::extension_activation::ExtensionActivation>,
) -> crate::commands::ops::Op {
    crate::commands::ops::Op::new(
        "extensions.enable",
        "disable",
        serde_json::to_value(schemars::schema_for!(EnableInput)).expect("schema serializes"),
        true,
        Handler::External(Arc::new(move |invocation: Invocation, input| {
            let actor = invocation.actor().clone();
            let (health, activation) = (health.clone(), activation.clone());
            Box::pin(async move {
                let again = input.clone();
                let EnableInput {
                    namespace,
                    kind,
                    contribution,
                } = serde_json::from_value(input).map_err(|e| CommandError::Invalid {
                    field: None,
                    message: e.to_string(),
                })?;
                if kind == Kind::Provider {
                    return Err(CommandError::Invalid {
                        field: Some("/kind".into()),
                        message: "a provider instance is turned off in Settings → Integrations; \
                                  this turns off a collector, an effect or a language"
                            .into(),
                    });
                }
                let key = ContributionKey {
                    namespace,
                    contribution,
                    kind: kind.as_str(),
                };
                let was = health.disabled_reason(&key).await?;
                health.turn_off(&key, &actor.source()).await?;
                reactivate_for(kind, &activation);
                Ok(HandlerOutput {
                    result: serde_json::json!({
                        "namespace": key.namespace,
                        "kind": kind.as_str(),
                        "contribution": key.contribution,
                        "disabled": true,
                    }),
                    inverse: was.is_none().then(|| oxplow_domain::CommandCall {
                        name: "oxplow.contribution.enable".into(),
                        input: again,
                    }),
                    ..HandlerOutput::default()
                })
            })
        })),
    )
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct EnableAllInput {
    /// Only this namespace's contributions; every one's when absent.
    #[serde(default)]
    namespace: Option<String>,
}

/// `oxplow.contribution.enable_all { namespace? }`: a person turns back on
/// every contribution that stopped after repeated failures (one
/// namespace's, or all), each as `oxplow.contribution.enable` does it —
/// one `contribution.enabled@1` apiece. Human only. The result lists the
/// rows it enabled.
pub fn enable_all_op(
    health: ContributionHealth,
    providers: Weak<crate::providers::ProviderRegistry>,
    activation: Weak<crate::extension::extension_activation::ExtensionActivation>,
) -> crate::commands::ops::Op {
    crate::commands::ops::Op::new(
        "extensions.enable",
        "enable_all",
        serde_json::to_value(schemars::schema_for!(EnableAllInput)).expect("schema serializes"),
        false,
        Handler::External(Arc::new(move |invocation: Invocation, input| {
            let actor = invocation.actor().clone();
            let (health, providers, activation) =
                (health.clone(), providers.clone(), activation.clone());
            Box::pin(async move {
                let EnableAllInput { namespace } =
                    serde_json::from_value(input).map_err(|e| CommandError::Invalid {
                        field: None,
                        message: e.to_string(),
                    })?;
                let providers = providers.upgrade().ok_or_else(|| CommandError::Failed {
                    message: "the provider registry is gone".into(),
                })?;
                let mut enabled = Vec::new();
                for row in health.list().await? {
                    // Not what a person turned off: that stays off until
                    // they turn it on.
                    if row.disabled_by.as_deref() != Some(DisabledBy::Oxplow.as_str())
                        || namespace.as_deref().is_some_and(|n| n != row.namespace)
                    {
                        continue;
                    }
                    let Some(kind) = Kind::parse(&row.kind) else {
                        continue;
                    };
                    let key = ContributionKey {
                        namespace: row.namespace,
                        contribution: row.contribution,
                        kind: kind.as_str(),
                    };
                    enabled
                        .extend(enable_one(&health, &providers, key, kind, &actor.source()).await?);
                    reactivate_for(kind, &activation);
                }
                Ok(HandlerOutput {
                    result: serde_json::json!({ "enabled": enabled }),
                    ..HandlerOutput::default()
                })
            })
        })),
    )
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

    async fn events(db: &Database, kind: &'static str) -> Vec<serde_json::Value> {
        db.read(move |c| {
            let mut st = c
                .prepare("SELECT payload FROM event_log WHERE type = ?1 ORDER BY seq")
                .map_err(oxplow_db::map_sql_err)?;
            let rows = st
                .query_map([kind], |r| r.get::<_, String>(0))
                .map_err(oxplow_db::map_sql_err)?;
            Ok(rows
                .filter_map(|r| r.ok())
                .filter_map(|p| serde_json::from_str(&p).ok())
                .collect())
        })
        .await
        .unwrap()
    }

    /// Three failures in a row disable it, logged once with the reason; a
    /// success in between starts the count over; an enable clears it.
    #[tokio::test]
    async fn three_failures_in_a_row_disable_until_enabled() {
        let db = Database::in_memory();
        let h = ContributionHealth::new(db.clone(), VocabularyHandle::core());
        let k = key();
        assert_eq!(
            h.failed(&k, "a").await.unwrap(),
            Verdict::Backoff { failures: 1 }
        );
        h.succeeded(&k, Some(Duration::from_millis(5)))
            .await
            .unwrap();
        assert_eq!(
            h.failed(&k, "b").await.unwrap(),
            Verdict::Backoff { failures: 1 }
        );
        assert_eq!(
            h.failed(&k, "c").await.unwrap(),
            Verdict::Backoff { failures: 2 }
        );
        let Verdict::Disabled { reason } = h.failed(&k, "d").await.unwrap() else {
            panic!("disabled");
        };
        assert!(
            reason.contains("3 failures in a row") && reason.contains("d"),
            "{reason}"
        );
        // Already off: another failure doesn't log again.
        assert!(matches!(
            h.failed(&k, "e").await.unwrap(),
            Verdict::Disabled { .. }
        ));
        let disabled = events(&db, "contribution.disabled").await;
        assert_eq!(disabled.len(), 1);
        assert_eq!(
            disabled[0]["contribution"],
            "oxplow:oxplow/provider?provider=tracker/fake"
        );
        assert_eq!(h.disabled_reason(&k).await.unwrap(), Some(reason));

        h.enable(&k, "human").await.unwrap();
        assert_eq!(h.disabled_reason(&k).await.unwrap(), None);
        assert_eq!(events(&db, "contribution.enabled").await.len(), 1);
        assert_eq!(
            h.failed(&k, "f").await.unwrap(),
            Verdict::Backoff { failures: 1 }
        );
    }

    /// P7 review: a provider and a collector with the same
    /// `<extension>/<id>` are two contributions with two health rows.
    #[tokio::test]
    async fn a_provider_and_a_collector_named_alike_have_their_own_health() {
        let db = Database::in_memory();
        let h = ContributionHealth::new(db.clone(), VocabularyHandle::core());
        let provider = key();
        let collector = ContributionKey {
            kind: "collector",
            ..key()
        };
        h.failed(&collector, "a").await.unwrap();
        h.disable(&provider, "broken").await.unwrap();
        let p = h.get(&provider).await.unwrap().unwrap();
        let c = h.get(&collector).await.unwrap().unwrap();
        assert_eq!(
            (p.kind.as_str(), p.state.as_str()),
            ("provider", "disabled")
        );
        assert_eq!(
            (c.kind.as_str(), c.state.as_str(), c.consecutive_failures),
            ("collector", "failing", 1)
        );
        assert_eq!(h.disabled_reason(&collector).await.unwrap(), None);
    }

    /// A run due now is planned from now; one not yet due from its last
    /// run — either way plus its interval and one scheduler tick.
    #[test]
    fn next_due_is_the_run_plus_its_interval_and_a_tick() {
        let (every, now) = (600_000, 10_000_000);
        assert_eq!(
            next_due_ms(None, every, now),
            now + every + SCHEDULER_TICK_MS
        );
        assert_eq!(
            next_due_ms(Some(now - every), every, now),
            now + every + SCHEDULER_TICK_MS
        );
        assert_eq!(
            next_due_ms(Some(now - 1_000), every, now),
            now - 1_000 + every + SCHEDULER_TICK_MS
        );
    }
}

#[cfg(test)]
mod enable_all_tests {
    use super::*;
    use oxplow_domain::Actor;
    use serde_json::json;

    fn collector(namespace: &str, id: &str) -> ContributionKey {
        ContributionKey {
            namespace: namespace.into(),
            contribution: id.into(),
            kind: "collector",
        }
    }

    async fn state(health: &ContributionHealth, key: &ContributionKey) -> String {
        health.get(key).await.unwrap().unwrap().state
    }

    /// What a person turned off by hand stays off when every stopped one is
    /// started again: only turning it on itself starts it.
    #[tokio::test]
    async fn enable_all_leaves_off_what_a_person_turned_off() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let health = ContributionHealth::new(fx.svc.db.clone(), VocabularyHandle::core());
        let (off, broken) = (collector("one", "off"), collector("one", "broken"));
        let run = |command: &'static str, input: serde_json::Value| {
            let svc = fx.svc.clone();
            async move {
                svc.commands
                    .run(&Actor::Human, command, input, false)
                    .await
                    .unwrap()
            }
        };
        let named = json!({ "namespace": "one", "kind": "collector", "contribution": "off" });
        // oxplow stopped it first: turning it off by hand makes it the person's.
        health.disable(&off, "3 failures in a row").await.unwrap();
        run("oxplow.contribution.disable", named.clone()).await;
        health
            .disable(&broken, "3 failures in a row")
            .await
            .unwrap();
        let out = run(ENABLE_ALL, json!({})).await;
        assert_eq!(out.result["enabled"].as_array().unwrap().len(), 1);
        assert_eq!(state(&health, &broken).await, "ok");
        assert_eq!(state(&health, &off).await, "disabled");
        run(ENABLE, named).await;
        assert_eq!(state(&health, &off).await, "ok");
    }

    /// One command turns back on every contribution that stopped after
    /// repeated failures — all extensions', or one's — and leaves the
    /// healthy ones alone; an agent may run it too.
    #[tokio::test]
    async fn enable_all_turns_on_every_disabled_contribution_for_a_person() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let health = ContributionHealth::new(fx.svc.db.clone(), VocabularyHandle::core());
        let (a, b, c, ok) = (
            collector("one", "a"),
            collector("one", "b"),
            collector("two", "c"),
            collector("two", "fine"),
        );
        for key in [&a, &b, &c] {
            health.disable(key, "3 failures in a row").await.unwrap();
        }
        health.succeeded(&ok, None).await.unwrap();

        assert_eq!(state(&health, &a).await, "disabled");

        // Scoped to one extension.
        let out = fx
            .svc
            .commands
            .run(
                &Actor::Human,
                ENABLE_ALL,
                json!({ "namespace": "one" }),
                false,
            )
            .await
            .unwrap();
        assert_eq!(out.result["enabled"].as_array().unwrap().len(), 2);
        assert_eq!(state(&health, &a).await, "ok");
        assert_eq!(state(&health, &b).await, "ok");
        assert_eq!(state(&health, &c).await, "disabled");

        // Then the rest; the healthy one isn't touched.
        let out = fx
            .svc
            .commands
            .run(&Actor::Human, ENABLE_ALL, json!({}), false)
            .await
            .unwrap();
        assert_eq!(out.result["enabled"].as_array().unwrap().len(), 1);
        assert_eq!(state(&health, &c).await, "ok");
        assert_eq!(state(&health, &ok).await, "ok");
        let enabled = fx
            .svc
            .db
            .read(|c| {
                c.query_row(
                    "SELECT count(*) FROM event_log WHERE type = 'contribution.enabled'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(enabled, 3);

        // Nothing disabled: an empty answer, not an error.
        let out = fx
            .svc
            .commands
            .run(&Actor::Human, ENABLE_ALL, json!({}), false)
            .await
            .unwrap();
        assert!(out.result["enabled"].as_array().unwrap().is_empty());

        // An agent turns a stopped one back on, without asking.
        let agent = Actor::Agent {
            session_id: None,
            thread_id: Some(fx.thread),
            stream_id: None,
        };
        health.disable(&a, "3 failures in a row").await.unwrap();
        let out = fx
            .svc
            .commands
            .run(&agent, ENABLE_ALL, json!({}), false)
            .await
            .unwrap();
        assert_eq!(out.result["enabled"].as_array().unwrap().len(), 1);
        assert_eq!(state(&health, &a).await, "ok");
    }
}
