//! A collector's credential, set as a command:
//! `oxplow.collector.set_credential`, the local value of the secret setting
//! the credential is. Secrets are a kind of value,
//! not a kind of actor: written and never read back, kept out of every
//! record (`value` is `writeOnly`, commands.md "Secrets"), masked where a
//! person types one. What gates who may write one is the harness's and the
//! person's permissions, not a floor here. Reading is presence only:
//! `v_collector_credential`.
//! `External`: secrets are kept outside the project's database.

use std::sync::Arc;

use oxplow_domain::CommandError;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::ops::Op;
use super::util::{failed, invalid, parse, schema, ServicesSlot};
use super::{Handler, HandlerOutput, Invocation};
use crate::collector_runner::{self, Collectors};
use crate::events::OxplowEvent;

pub const SET_CREDENTIAL: &str = "oxplow.collector.set_credential";

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetCredentialInput {
    /// The collector that declares the credential: its URI
    /// (`oxplow:oxplow/collector?collector=<extension>/<id>`) or its
    /// `<extension>/<id>`.
    pub collector: String,
    /// The credential's name, as the collector declares it.
    pub name: String,
    /// Its value, saved as the local override of the registered secret setting.
    /// Left out or blank, the local override is removed. A secret (`writeOnly`).
    #[serde(default)]
    #[schemars(extend("writeOnly" = true))]
    pub value: Option<String>,
}

/// The namespace a collector is named in, from its URI or `<namespace>/<id>`.
fn namespace_of(collector: &str) -> Result<String, CommandError> {
    let id = oxplow_domain::uri::oxplow_uri::OxplowUri::parse(collector)
        .ok()
        .and_then(|u| u.param("collector").map(str::to_string))
        .unwrap_or_else(|| collector.to_string());
    id.split_once('/')
        .map(|(extension, _)| extension.to_string())
        .filter(|e| !e.is_empty())
        .ok_or_else(|| {
            invalid(
                "/collector",
                "name a collector as `<namespace>/<id>` or its URI",
            )
        })
}

pub fn ops(services: ServicesSlot) -> Vec<Op> {
    let set_credential = {
        let services = services.clone();
        Op::new(
            "credentials.write",
            "set_credential",
            schema::<SetCredentialInput>(),
            false,
            Handler::External(Arc::new(move |_: Invocation, input| {
                let services = services.clone();
                Box::pin(async move {
                    let input: SetCredentialInput = parse(input)?;
                    let svc = services.get()?;
                    let namespace = namespace_of(&input.collector)?;
                    let root = svc.worktrees.resolve(None).await.into_local_path();
                    collector_runner::set_credential(
                        &Collectors::of(&svc, &root),
                        &namespace,
                        &input.name,
                        input.value.as_deref(),
                    )
                    .map_err(|e| match e {
                        oxplow_domain::DomainError::Invalid(m) => invalid("/name", m),
                        oxplow_domain::DomainError::NotFound => invalid(
                            "/collector",
                            format!("no extension in namespace `{namespace}`"),
                        ),
                        other => failed(other),
                    })?;
                    let given = collector_runner::credential_is_set(
                        &Collectors::of(&svc, &root),
                        &namespace,
                        &input.name,
                    )
                    .map_err(failed)?;
                    let key = crate::extension::extension_settings::credential_key(
                        &namespace,
                        &input.name,
                    );
                    svc.providers.secret_setting_changed(&key).await;
                    let events = svc.events.clone();
                    let name = input.name.clone();
                    Ok(HandlerOutput {
                        result: json!({ "collector": input.collector, "name": input.name, "set": given }),
                        after_commit: Some(Box::new(move || {
                            events.emit(OxplowEvent::CredentialChanged {
                                instance: namespace,
                                name,
                                sign_in: None,
                                error: None,
                            })
                        })),
                        ..HandlerOutput::default()
                    })
                })
            })),
        )
    };
    vec![set_credential]
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxplow_domain::Actor;

    /// A project extension whose collector declares the credential `TOKEN`,
    /// loaded by the fixture's catalog.
    fn extension(root: &std::path::Path) {
        let ext = root.join(".oxplow/extensions/acme");
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(
            ext.join("extension.yaml"),
            "manifest: 2\nname: acme\nintent:\n  purpose: test\npermissions: [process.run, secrets:TOKEN]\nconfiguration:\n  version: 1\n  schema:\n    type: object\n    properties:\n      TOKEN: { type: string, x-secret: true }\ncollectors:\n  - id: s\n    runtime: exec\n    entry: sync.sh\n    credentials: [TOKEN]\n    entities:\n      - { name: row, key: id, columns: { id: int } }\n",
        )
        .unwrap();
        std::fs::write(
            ext.join("sync.sh"),
            "#!/bin/sh\necho '{\"entities\":{\"row\":[]}}'\n",
        )
        .unwrap();
    }

    async fn run(
        fx: &crate::test_fixtures::ThreadFixture,
        actor: &Actor,
        name: &str,
        input: serde_json::Value,
    ) -> Result<crate::commands::CommandOutcome, CommandError> {
        fx.svc.commands.run(actor, name, input, true).await
    }

    /// A collector's credential is set and cleared as commands: the value
    /// goes to the keychain, `v_collector_credential` says whether one is
    /// set (never the value), the run's record and result leave the value
    /// out, and an agent may run it too — a secret is a value, not an
    /// actor's privilege.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_collector_credential_is_set_and_cleared_and_never_recorded() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        extension(dir.path());
        let fx = crate::test_fixtures::services_with_thread_in(dir).await;
        crate::test_fixtures::activate(&fx.svc).await;
        let collector = "oxplow:oxplow/collector?collector=acme/s";
        let set = || async {
            fx.svc
                .sql
                .query_sql(
                    "SELECT is_set FROM v_collector_credential WHERE name = 'TOKEN'",
                    vec![],
                    None,
                )
                .await
                .unwrap()
                .rows
        };
        let out = run(
            &fx,
            &Actor::Human,
            SET_CREDENTIAL,
            json!({ "collector": collector, "name": "TOKEN", "value": "sk-very-secret" }),
        )
        .await
        .unwrap();
        assert!(!out.result.to_string().contains("sk-very-secret"));
        assert_eq!(set().await[0][0], oxplow_db::SqlCell::Int(1));

        // Nowhere the command run or the event log holds it.
        let run_row = fx
            .svc
            .commands
            .command_run_store()
            .list_recent(1_000)
            .await
            .unwrap();
        assert!(
            !format!("{run_row:?}").contains("sk-very-secret"),
            "{run_row:?}"
        );

        // An agent may; a blank value clears it.
        let agent = Actor::Agent {
            session_id: None,
            thread_id: Some(fx.thread),
            stream_id: None,
        };
        run(
            &fx,
            &agent,
            SET_CREDENTIAL,
            json!({ "collector": "acme/s", "name": "TOKEN" }),
        )
        .await
        .unwrap();
        assert_eq!(set().await[0][0], oxplow_db::SqlCell::Int(0));

        // A credential nothing declares, or an unknown extension, is refused.
        for (input, field) in [
            (
                json!({ "collector": "acme/s", "name": "OTHER", "value": "x" }),
                "/name",
            ),
            (
                json!({ "collector": "nope/s", "name": "TOKEN", "value": "x" }),
                "/collector",
            ),
            (
                json!({ "collector": "no-slash", "name": "TOKEN", "value": "x" }),
                "/collector",
            ),
        ] {
            let err = run(&fx, &Actor::Human, SET_CREDENTIAL, input)
                .await
                .unwrap_err();
            assert!(
                matches!(&err, CommandError::Invalid { field: Some(f), .. } if f == field),
                "{err:?}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn generic_settings_and_collector_credentials_share_all_levels() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        extension(dir.path());
        let fx = crate::test_fixtures::services_with_thread_in(dir).await;
        crate::test_fixtures::activate(&fx.svc).await;
        let key = crate::extension::extension_settings::credential_key("acme", "TOKEN");
        let root = fx.svc.layout.project_dir.clone();
        let ctx = Collectors::of(&fx.svc, &root);
        for (level, value) in [("global", "global-private"), ("project", "project-private")] {
            run(
                &fx,
                &Actor::Human,
                "oxplow.config.set",
                json!({"key":key,"value":value,"level":level}),
            )
            .await
            .unwrap();
            assert_eq!(
                collector_runner::credential_value(&ctx, "acme", "TOKEN")
                    .unwrap()
                    .as_deref(),
                Some(value)
            );
        }
        run(
            &fx,
            &Actor::Human,
            SET_CREDENTIAL,
            json!({"collector":"acme/s","name":"TOKEN","value":"local-private"}),
        )
        .await
        .unwrap();
        assert_eq!(
            collector_runner::credential_value(&ctx, "acme", "TOKEN")
                .unwrap()
                .as_deref(),
            Some("local-private")
        );
        run(
            &fx,
            &Actor::Human,
            SET_CREDENTIAL,
            json!({"collector":"acme/s","name":"TOKEN"}),
        )
        .await
        .unwrap();
        assert_eq!(
            collector_runner::credential_value(&ctx, "acme", "TOKEN")
                .unwrap()
                .as_deref(),
            Some("project-private")
        );
        run(
            &fx,
            &Actor::Human,
            "oxplow.config.unset",
            json!({"key":key,"level":"project"}),
        )
        .await
        .unwrap();
        assert_eq!(
            collector_runner::credential_value(&ctx, "acme", "TOKEN")
                .unwrap()
                .as_deref(),
            Some("global-private")
        );
        let read = run(&fx, &Actor::Human, "oxplow.config.get", json!({"key":key}))
            .await
            .unwrap();
        assert_eq!(read.result["value"], json!(null));
        assert_eq!(read.result["origin"], json!("global"));
        let listed = fx
            .svc
            .sql
            .query_sql(
                "SELECT is_set FROM v_collector_credential WHERE name = 'TOKEN'",
                vec![],
                None,
            )
            .await
            .unwrap();
        assert_eq!(listed.rows[0][0], oxplow_db::SqlCell::Int(1));
        assert!(!format!(
            "{:?}",
            fx.svc
                .commands
                .command_run_store()
                .list_recent(1000)
                .await
                .unwrap()
        )
        .contains("-private"));
        for file in [
            root.join(".oxplow/local.yaml"),
            root.join(".oxplow/project.yaml"),
            fx.svc.global_config_dir.join("global.yaml"),
        ] {
            assert!(!std::fs::read_to_string(file)
                .unwrap_or_default()
                .contains("-private"));
        }
    }
}
