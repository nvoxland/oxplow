//! A page's actions run by the open run they were pressed on: a whole-page
//! action with the run's params, a row action on a row the run holds — the
//! server binds both from its own copy of the run.

use std::collections::BTreeMap;

use oxplow_db::SqlCell;
use oxplow_domain::{Actor, CommandError};

use super::actions::{
    page_action_form, page_form, run_page_action, submit_page_form, PageActionCall,
};
use super::open_runs::PageRuns;
use super::runner::{RunRequest, RunTarget};
use super::test_support::fixture;
use crate::pages::spec::ViewContext;

/// The titles of the threads the actions made (the fixture's own thread is
/// titled "Thread" and left out).
async fn titles(svc: &crate::Services) -> Vec<String> {
    let r = svc
        .sql
        .run(oxplow_db::SqlQuery::new(
            "SELECT title FROM v_thread WHERE title != 'Thread' ORDER BY title",
        ))
        .await
        .unwrap();
    r.rows
        .iter()
        .map(|row| match &row[0] {
            SqlCell::Text(t) => t.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

fn call(
    run_id: &str,
    node: Option<&str>,
    action: &str,
    row: Option<&[(&str, &str)]>,
) -> PageActionCall {
    PageActionCall {
        run_id: run_id.into(),
        node: node.map(str::to_string),
        action: action.into(),
        row: row.map(|r| {
            r.iter()
                .map(|(k, v)| (k.to_string(), SqlCell::Text(v.to_string())))
                .collect::<BTreeMap<_, _>>()
        }),
        input: None,
        drop: None,
        option: None,
        on_behalf_of: Actor::Human,
        confirmed: false,
        caller: None,
    }
}

#[tokio::test]
async fn a_page_action_runs_with_the_runs_params_and_a_row_action_on_its_row() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let (id, _) = runs
        .open(
            &svc,
            RunRequest {
                target: RunTarget::Page("acme/acts".into()),
                params: BTreeMap::new(),
                ctx: ViewContext::default(),
                viewer: Actor::Human,
            },
            "w",
        )
        .await
        .unwrap();
    run_page_action(&svc, &runs, call(&id, None, "add", None))
        .await
        .unwrap();
    run_page_action(
        &svc,
        &runs,
        call(&id, Some("names"), "add-row", Some(&[("name", "beta")])),
    )
    .await
    .unwrap();
    assert_eq!(titles(&svc).await, ["beta", "from-page"]);
    // A row the run doesn't hold is refused: the page changed under it.
    let err = run_page_action(
        &svc,
        &runs,
        call(&id, Some("names"), "add-row", Some(&[("name", "gamma")])),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&err, CommandError::Invalid { message, .. } if message.contains("isn't one of")),
        "{err:?}"
    );
    // An unknown run says so.
    let err = run_page_action(&svc, &runs, call("nope", None, "add", None))
        .await
        .unwrap_err();
    assert!(matches!(err, CommandError::Invalid { .. }), "{err:?}");
}

/// A whole-page action that reads a row runs on the page's first loader's
/// one row, which the server reads: a document's row, as it was.
#[tokio::test]
async fn a_page_action_reads_the_first_loaders_row() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let (id, _) = runs
        .open(
            &svc,
            RunRequest {
                target: RunTarget::Page("acme/session".into()),
                params: BTreeMap::new(),
                ctx: ViewContext::default(),
                viewer: Actor::Human,
            },
            "w",
        )
        .await
        .unwrap();
    run_page_action(&svc, &runs, call(&id, None, "stop", None))
        .await
        .unwrap();
    assert_eq!(titles(&svc).await, ["stop sess-1"]);
}

/// An `open` page action runs nothing: pressed, it tells what URI to open
/// (the row's column), with no command run record; a row with no URI is refused.
#[tokio::test]
async fn an_open_action_returns_the_uri_and_runs_no_command() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let id = open(&svc, &runs, "acme/opens").await;
    let out = run_page_action(&svc, &runs, call(&id, None, "show", None))
        .await
        .unwrap();
    assert_eq!(
        out.result,
        serde_json::json!({ "opened": "oxplow:oxplow/file?path=a.rs" })
    );
    assert!(out.command_run_id.is_none() && out.event_id.is_none() && out.inverse.is_none());
    let err = run_page_action(&svc, &runs, call(&id, None, "nothing", None))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, CommandError::Invalid { message, .. } if message.contains("no URI to open")),
        "{err:?}"
    );
}

async fn open(svc: &std::sync::Arc<crate::Services>, runs: &PageRuns, page: &str) -> String {
    runs.open(
        svc,
        RunRequest {
            target: RunTarget::Page(page.into()),
            params: BTreeMap::new(),
            ctx: ViewContext::default(),
            viewer: Actor::Human,
        },
        "w",
    )
    .await
    .unwrap()
    .0
}

/// A whole-page form action starts from the first loader's one row, as
/// its press would run on it.
#[tokio::test]
async fn a_page_form_action_starts_from_the_first_loaders_row() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let id = open(&svc, &runs, "acme/rename").await;
    let form = page_action_form(&svc, &runs, &id, None, "rename", None)
        .await
        .unwrap();
    assert_eq!(form.values["title"], serde_json::json!("sess-1"));
}

/// An embed node names the embedded page: its whole-page actions press
/// and open on the embedded run, with that run's row.
#[tokio::test]
async fn an_embed_nodes_page_actions_run_on_the_embedded_run() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let id = open(&svc, &runs, "acme/hosts-rename").await;
    let form = page_action_form(&svc, &runs, &id, Some("inner"), "rename", None)
        .await
        .unwrap();
    assert_eq!(form.values["title"], serde_json::json!("sess-1"));
    let mut press = call(&id, Some("inner"), "rename", None);
    press.input = Some(serde_json::json!({ "title": "renamed" }));
    run_page_action(&svc, &runs, press).await.unwrap();
    assert_eq!(titles(&svc).await, ["renamed"]);
}

/// A row action's choices may run their loader with params bound from the
/// row (each provider's own models), and may be `open`: suggestions the
/// person may type past, which the form start says.
#[tokio::test]
async fn a_row_forms_choices_bind_the_row_and_may_be_open() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let id = open(&svc, &runs, "acme/pick-model").await;
    for (provider, model) in [("a", "a-1"), ("b", "b-1")] {
        let row = BTreeMap::from([("id".to_string(), SqlCell::Text(provider.into()))]);
        let form = page_action_form(&svc, &runs, &id, Some("providers"), "use", Some(row))
            .await
            .unwrap();
        let values: Vec<&str> = form.choices["title"]
            .iter()
            .map(|c| c.value.as_str())
            .collect();
        assert_eq!(values, [model], "provider {provider}");
        assert_eq!(form.open_choices, ["title"]);
    }
}

/// A form node starts from its defaults (params bound) with its choices
/// read from a page's loader, and submits its command for the person.
#[tokio::test]
async fn a_form_node_starts_from_its_defaults_and_submits() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let (id, _) = runs
        .open(
            &svc,
            RunRequest {
                target: RunTarget::Page("acme/new-item".into()),
                params: BTreeMap::new(),
                ctx: ViewContext::default(),
                viewer: Actor::Human,
            },
            "w",
        )
        .await
        .unwrap();
    let start = page_form(&svc, &runs, &id, "view").await.unwrap();
    assert_eq!(start.command.id, "oxplow.thread.create");
    assert_eq!(start.values["title"], serde_json::json!("drafted"));
    let states: Vec<&str> = start.choices["from"]
        .iter()
        .map(|c| c.value.as_str())
        .collect();
    assert_eq!(states, ["todo", "done"]);
    let caller = oxplow_domain::Caller {
        device: oxplow_domain::DeviceId::generate(),
        connection: oxplow_domain::ConnectionId::generate(),
    };
    submit_page_form(
        &svc,
        &runs,
        &id,
        "view",
        serde_json::json!({ "title": "submitted" }),
        Actor::Human,
        false,
        Some(&caller),
    )
    .await
    .unwrap();
    assert_eq!(titles(&svc).await, ["submitted"]);
    // The press keeps the device it came from.
    let devices = svc
        .sql
        .run(oxplow_db::SqlQuery::new(
            "SELECT device_id FROM v_command_run WHERE command = 'oxplow.thread.create'",
        ))
        .await
        .unwrap();
    assert_eq!(
        devices.rows,
        vec![vec![SqlCell::Text(caller.device.to_string())]]
    );
}

fn page_of(slug: &str, yaml: &str) -> RunTarget {
    RunTarget::Spec(std::sync::Arc::new(
        crate::pages::schema::parse_page(
            "acme",
            "acme",
            slug,
            &format!("pages/{slug}.yaml"),
            yaml,
            crate::pages::schema::PageKind::Page,
        )
        .unwrap(),
    ))
}

async fn open_target(
    svc: &std::sync::Arc<crate::Services>,
    runs: &PageRuns,
    target: RunTarget,
    params: &[(&str, &str)],
    ctx: ViewContext,
) -> (String, super::runner::PageRun) {
    runs.open(
        svc,
        RunRequest {
            target,
            params: params
                .iter()
                .map(|(k, v)| (k.to_string(), SqlCell::Text(v.to_string())))
                .collect(),
            ctx,
            viewer: Actor::Human,
        },
        "w",
    )
    .await
    .unwrap()
}

/// T1: a row with a whole-number REAL cell, sent back as a window sends it
/// (JS writes 2.0 as `2`), is one of the node's rows.
/// FAILS: Invalid { field: "/row", "that row isn't one of node `scores`'s rows now: the page changed" }
/// A row with a whole-number REAL cell, sent back as a window sends it (JS
/// writes 2.0 as `2`), is still one of the node's rows.
#[tokio::test]
async fn a_row_with_a_whole_real_cell_is_still_its_row() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let page = page_of(
        "scores",
        r#"
title: Scores
loaders:
  scores: { sql: "SELECT 'beta' AS name, round(2.4) AS score" }
view:
  viz: table
  from: scores
  actions:
    - { id: add-row, label: Add this, command: oxplow.thread.create, input: { stream: str1, title: "{{row.name}}" }, row: true }
"#,
    );
    let (id, run) = open_target(&svc, &runs, page, &[], ViewContext::default()).await;
    let cell = &run.loaders["scores"].result.rows[0][1];
    assert_eq!(cell, &SqlCell::Real(2.0));
    // The daemon's wire text for the cell, and what `JSON.stringify(JSON.parse(..))` makes of it.
    assert_eq!(serde_json::to_string(cell).unwrap(), "2.0");
    let from_window: BTreeMap<String, SqlCell> =
        serde_json::from_str(r#"{"name":"beta","score":2}"#).unwrap();
    let mut press = call(&id, Some("scores"), "add-row", None);
    press.row = Some(from_window);
    run_page_action(&svc, &runs, press).await.unwrap();
    assert_eq!(titles(&svc).await, ["beta"]);
}

/// An empty `row` names no row: it doesn't take the first.
#[tokio::test]
async fn an_empty_row_names_no_row() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let id = open(&svc, &runs, "acme/acts").await;
    let outcome =
        run_page_action(&svc, &runs, call(&id, Some("names"), "add-row", Some(&[]))).await;
    assert!(outcome.is_err(), "ran on a row: {:?}", titles(&svc).await);
}
