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

/// The window opens a whole-page form action with the one row it drew, as
/// its press names it: the form starts from that row, and a row the page
/// doesn't hold now is refused.
#[tokio::test]
async fn a_page_form_action_starts_from_the_row_the_window_drew() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let id = open(&svc, &runs, "acme/rename").await;
    let drawn = call(&id, None, "rename", Some(&[("session", "sess-1")])).row;
    let form = page_action_form(&svc, &runs, &id, None, "rename", drawn)
        .await
        .unwrap();
    assert_eq!(form.values["title"], serde_json::json!("sess-1"));

    let moved = call(&id, None, "rename", Some(&[("session", "sess-2")])).row;
    let err = page_action_form(&svc, &runs, &id, None, "rename", moved)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, CommandError::Invalid { message, .. } if message.contains("isn't one")),
        "{err:?}"
    );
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

/// An embed in the shown tab takes a column of a loader whose only view is in the hidden tab: that loader runs.
#[tokio::test]
async fn an_embed_takes_a_column_of_a_loader_shown_in_a_hidden_tab() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let page = page_of(
        "tabs",
        r#"
title: Tabs
params: [{ name: tab, role: filter, default: list }]
loaders:
  items: { sql: "SELECT 7 AS total" }
view:
  switch:
    param: tab
    children:
      - { id: list, title: List, viz: table, from: items }
      - { id: detail, title: Detail, embed: { page: acme/picked, params: { total: { from: items.total } } } }
"#,
    );
    let (_, run) = open_target(
        &svc,
        &runs,
        page,
        &[("tab", "detail")],
        ViewContext::default(),
    )
    .await;
    let embed = run.tree.children[0].embed.as_ref().expect("the embed ran");
    assert_eq!(
        embed.loaders["echo"].result.rows,
        vec![vec![SqlCell::Int(7)]],
        "host loaders that ran: {:?}",
        run.loaders.keys().collect::<Vec<_>>()
    );
}

/// A page's alert watches its first loader whichever tab is shown.
#[tokio::test]
async fn an_alert_fires_whichever_tab_is_shown() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let yaml = r#"
title: Alerting
params: [{ name: tab, role: filter, default: a }]
alert: { min_rows: 1, label: Rows }
loaders:
  first: { sql: "SELECT 1 AS n" }
  second: { sql: "SELECT 2 AS n" }
view:
  switch:
    param: tab
    children:
      - { id: a, title: A, viz: list, from: first }
      - { id: b, title: B, viz: list, from: second }
"#;
    let (_, shown) = open_target(
        &svc,
        &runs,
        page_of("alerting", yaml),
        &[],
        ViewContext::default(),
    )
    .await;
    assert!(
        shown.alert.as_ref().is_some_and(|a| a.firing),
        "control: {:?}",
        shown.alert
    );
    let (_, other) = open_target(
        &svc,
        &runs,
        page_of("alerting", yaml),
        &[("tab", "b")],
        ViewContext::default(),
    )
    .await;
    assert!(
        other.alert.as_ref().is_some_and(|a| a.firing),
        "tab b: {:?}",
        other.alert
    );
}

/// A loader borrowed from another page runs whatever that page's default tab shows.
#[tokio::test]
async fn a_page_loader_borrows_a_loader_of_a_hidden_tab() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let page = page_of(
        "borrower",
        r#"
title: Borrower
loaders:
  one: { page: acme/areas, loader: one }
  two: { page: acme/areas, loader: two }
view:
  stack:
    - { title: One, viz: list, from: one }
    - { title: Two, viz: list, from: two }
"#,
    );
    let (_, run) = open_target(&svc, &runs, page, &[], ViewContext::default()).await;
    assert_eq!(run.loaders["one"].error, None, "control");
    assert_eq!(run.loaders["two"].error, None);
    assert_eq!(
        run.loaders["two"].result.rows,
        vec![vec![SqlCell::Text("two".into())]]
    );
}

/// A form's choices query reads the view's stream, as the page does.
#[tokio::test]
async fn a_forms_choices_read_the_views_stream() {
    let (dir, svc) = fixture().await;
    super::test_support::write(
        dir.path(),
        ".oxplow/extensions/acme/queries/streams.yaml",
        "title: Streams\nparams: [{ name: stream_id }]\nloaders:\n  here: { sql: \"SELECT :stream_id AS value, 'here' AS label\" }\n",
    );
    let problems = crate::test_fixtures::activate_with_problems(&svc).await;
    assert!(problems.is_empty(), "{problems:?}");
    let runs = PageRuns::default();
    let ctx = ViewContext {
        stream_id: Some(1),
        ..Default::default()
    };
    // Control: the same query as a param's options gets the view's stream.
    let direct = super::options::source_rows(
        &svc,
        "acme/streams",
        &BTreeMap::new(),
        &ctx,
        &Actor::Human,
        Some("acme"),
    )
    .await
    .unwrap();
    assert_eq!(
        direct.rows,
        vec![vec![SqlCell::Int(1), SqlCell::Text("here".into())]]
    );
    let page = page_of(
        "pick",
        r#"
title: Pick
view:
  viz: form
  form:
    command: oxplow.thread.create
    defaults: { stream: str1, title: x }
    choices: { title: acme/streams }
"#,
    );
    let (id, _) = open_target(&svc, &runs, page, &[], ctx).await;
    let start = page_form(&svc, &runs, &id, "view").await.unwrap();
    let values: Vec<&str> = start.choices["title"]
        .iter()
        .map(|c| c.value.as_str())
        .collect();
    assert_eq!(values, ["1"]);
}

/// After a deploy removes a page, an open run of it no longer presses.
#[tokio::test]
async fn an_open_run_of_a_removed_page_presses_nothing() {
    let (dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let id = open(&svc, &runs, "acme/acts").await;
    std::fs::remove_file(dir.path().join(".oxplow/extensions/acme/pages/acts.yaml")).unwrap();
    let problems = crate::test_fixtures::activate_with_problems(&svc).await;
    assert!(problems.is_empty(), "{problems:?}");
    // Control: the page is gone from the live set.
    assert!(svc
        .extension_catalog
        .find_page(&svc.layout.project_dir, "acme/acts")
        .is_err());
    let changes = runs.all_changed(&svc).await;
    let outcome = run_page_action(&svc, &runs, call(&id, None, "add", None)).await;
    assert!(
        outcome.is_err(),
        "pressed an action of a page no longer live; changes told to the window: {changes:?}; \
         run still held: {}; threads: {:?}",
        runs.get(&id).is_some(),
        titles(&svc).await
    );
}

async fn open_plain(
    svc: &std::sync::Arc<crate::Services>,
    runs: &PageRuns,
    target: RunTarget,
    params: &[(&str, &str)],
) -> (String, super::runner::PageRun) {
    open_target(svc, runs, target, params, ViewContext::default()).await
}

fn call3(run_id: &str, node: Option<&str>, action: &str) -> PageActionCall {
    call(run_id, node, action, None)
}

const PICKY: &str = r#"
title: Picky
params:
  - { name: mode, default: a, options: [{ value: a, label: A }, { value: b, label: B }] }
loaders:
  names: { sql: "SELECT :mode AS name" }
actions:
  - { id: add, label: Add, command: oxplow.thread.create, input: { stream: str1, title: made } }
view: { viz: list, from: names }
"#;

/// a param change the page refuses (the window rolls its own copy back)
/// must leave the run as it was: still pressable.
#[tokio::test]
async fn a_refused_param_change_leaves_the_run_pressable() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let (id, _) = open_plain(&svc, &runs, page_of("picky", PICKY), &[]).await;
    // Control: the action presses.
    run_page_action(&svc, &runs, call3(&id, None, "add"))
        .await
        .expect("control: the action runs before the bad pick");
    let bad = runs
        .set_params(
            &svc,
            &id,
            BTreeMap::from([("mode".to_string(), SqlCell::Text("zzz".into()))]),
        )
        .await;
    assert!(bad.is_err(), "control: the bad value is refused");
    // The window shows the old run (mode = a) and rolled its params back.
    assert_eq!(
        runs.get(&id).unwrap().params["mode"],
        SqlCell::Text("a".into()),
        "control: the held run is the old one"
    );
    let pressed = run_page_action(&svc, &runs, call3(&id, None, "add")).await;
    assert!(pressed.is_ok(), "press after a refused pick: {pressed:?}");
}

/// after a refused param change, Refresh (and any change's re-run)
/// keeps failing: the refused value stays in the run's request.
#[tokio::test]
async fn refresh_works_after_a_refused_param_change() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let (id, _) = open_plain(&svc, &runs, page_of("picky", PICKY), &[]).await;
    runs.rerun(&svc, &id).await.expect("control: refresh works");
    let _ = runs
        .set_params(
            &svc,
            &id,
            BTreeMap::from([("mode".to_string(), SqlCell::Text("zzz".into()))]),
        )
        .await;
    let refreshed = runs.rerun(&svc, &id).await;
    assert!(
        refreshed.is_ok(),
        "refresh after a refused pick: {:?}",
        refreshed.err()
    );
}

const TABS_IMPLICIT: &str = r#"
title: Tabs
params: [{ name: tab, role: filter, default: list }]
loaders:
  items: { sql: "SELECT 7 AS total" }
view:
  switch:
    param: tab
    children:
      - { id: list, title: List, viz: table, from: items }
      - { id: detail, title: Detail, embed: { page: acme/picked } }
"#;

const STACK_IMPLICIT: &str = r#"
title: Stack
loaders:
  items: { sql: "SELECT 7 AS total" }
view:
  stack:
    - { id: list, title: List, viz: table, from: items }
    - { id: detail, title: Detail, embed: { page: acme/picked } }
"#;

/// an embed that takes a param by name from a host loader's first row
/// (no explicit `params:`) gets it whichever tab shows the loader.
#[tokio::test]
async fn an_embed_takes_a_param_by_name_from_a_loader_of_a_hidden_tab() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    // Control: with no switch, the column flows by name.
    let (_, stack) = open_plain(&svc, &runs, page_of("stack", STACK_IMPLICIT), &[]).await;
    let embed = stack.tree.children[1].embed.as_ref().expect("embed ran");
    assert_eq!(
        embed.loaders["echo"].result.rows,
        vec![vec![SqlCell::Int(7)]],
        "control"
    );
    let (_, run) = open_plain(
        &svc,
        &runs,
        page_of("tabs", TABS_IMPLICIT),
        &[("tab", "detail")],
    )
    .await;
    let embed = run.tree.children[0].embed.as_ref().expect("embed ran");
    assert_eq!(
        embed.loaders["echo"].result.rows,
        vec![vec![SqlCell::Int(7)]],
        "host loaders that ran: {:?}",
        run.loaders.keys().collect::<Vec<_>>()
    );
}

fn see_also_page(switch: bool) -> String {
    let view = if switch {
        "view:\n  switch:\n    param: tab\n    children:\n      - { id: list, title: List, viz: table, from: items }\n      - { id: other, title: Other, viz: table, from: other }\n"
    } else {
        "view:\n  stack:\n    - { id: list, title: List, viz: table, from: items }\n    - { id: other, title: Other, viz: table, from: other }\n"
    };
    format!(
        "title: Links\nparams: [{{ name: tab, role: filter, default: list }}]\nloaders:\n  items: {{ sql: \"SELECT 7 AS total\" }}\n  other: {{ sql: \"SELECT 1 AS x\" }}\n{view}see_also:\n  - {{ page: acme/numbers, params: {{ n: {{ from: items.total }} }} }}\n"
    )
}

/// a see-also link whose param is a loader's column carries it
/// whichever tab shows that loader.
#[tokio::test]
async fn a_see_also_param_comes_from_a_loader_of_a_hidden_tab() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let (_, shown) = open_plain(
        &svc,
        &runs,
        page_of("links", &see_also_page(true)),
        &[("tab", "list")],
    )
    .await;
    let control: Vec<String> = shown.see_also.iter().map(|s| s.uri.clone()).collect();
    assert!(
        control.iter().any(|u| u.contains("n=7")),
        "control: {control:?}"
    );
    let (_, hidden) = open_plain(
        &svc,
        &runs,
        page_of("links", &see_also_page(true)),
        &[("tab", "other")],
    )
    .await;
    let uris: Vec<String> = hidden.see_also.iter().map(|s| s.uri.clone()).collect();
    assert_eq!(
        uris,
        control,
        "host loaders that ran: {:?}",
        hidden.loaders.keys().collect::<Vec<_>>()
    );
}

const HIDDEN_EMBED: &str = r#"
title: Tabs
params: [{ name: tab, role: filter, default: list }]
loaders:
  first: { sql: "SELECT 1 AS x" }
  items: { sql: "SELECT 7 AS total" }
view:
  switch:
    param: tab
    children:
      - { id: list, title: List, viz: table, from: first }
      - id: detail
        title: Detail
        stack:
          - { id: t, title: T, viz: table, from: items }
          - { id: e, title: E, embed: { page: acme/picked, params: { total: { from: items.total } } } }
"#;

/// a loader only a hidden tab's nodes read (a viz and an embed
/// beside it) runs although neither is shown.
#[tokio::test]
async fn a_hidden_tabs_embed_column_does_not_run_its_loader() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let (_, run) = open_plain(
        &svc,
        &runs,
        page_of("tabs", HIDDEN_EMBED),
        &[("tab", "list")],
    )
    .await;
    assert!(
        !run.loaders.contains_key("items"),
        "loaders that ran with tab `list` shown: {:?}",
        run.loaders.keys().collect::<Vec<_>>()
    );
}

fn options_page(switch: bool) -> String {
    let (open, list, legend) = if switch {
        (
            "view:\n  switch:\n    param: tab\n    children:\n",
            "      ",
            "      ",
        )
    } else {
        ("view:\n  stack:\n", "    ", "    ")
    };
    format!(
        "title: Opt\nparams: [{{ name: tab, role: filter, default: list }}]\nloaders:\n  names: {{ sql: \"SELECT 'alpha' AS name\" }}\n  stages: {{ sql: \"SELECT 'amber' AS value, 'Amber' AS label\" }}\n{open}{list}- id: list\n{list}  title: List\n{list}  viz: list\n{list}  from: names\n{list}  actions:\n{list}    - {{ id: mark, label: Mark, command: oxplow.thread.create, row: true, options_from: stages, input: {{ stream: str1, title: \"{{{{option.value}}}}\" }} }}\n{legend}- {{ id: legend, title: Legend, viz: table, from: stages }}\n"
    )
}

/// a row action's `options_from` loader, also shown by a node of
/// another tab, still holds the options when the action's tab is shown.
#[tokio::test]
async fn an_actions_options_come_from_a_loader_of_a_hidden_tab() {
    let (_dir, svc) = fixture().await;
    let runs = PageRuns::default();
    let press = |id: &str| {
        let mut c = call3(id, Some("list"), "mark");
        c.row = Some(BTreeMap::from([(
            "name".to_string(),
            SqlCell::Text("alpha".into()),
        )]));
        c.option = Some("amber".into());
        c
    };
    // Control: both nodes shown (a stack): the option presses.
    let (id, _) = open_plain(&svc, &runs, page_of("opt", &options_page(false)), &[]).await;
    run_page_action(&svc, &runs, press(&id))
        .await
        .expect("control: pressed with both nodes shown");
    let (id, run) = open_plain(
        &svc,
        &runs,
        page_of("opt", &options_page(true)),
        &[("tab", "list")],
    )
    .await;
    let out = run_page_action(&svc, &runs, press(&id)).await;
    assert!(
        out.is_ok(),
        "{out:?}; loaders that ran: {:?}",
        run.loaders.keys().collect::<Vec<_>>()
    );
}

/// A press on a page's or a node's one row names the row the window drew,
/// and is refused when the run holds another now. A press that names none
/// (an agent) runs on the row the server holds.
#[tokio::test]
async fn a_one_row_press_is_refused_when_the_row_moved_on() {
    let (_dir, svc) = fixture().await;
    let make = |title: &'static str| {
        let svc = svc.clone();
        async move {
            svc.commands
                .run(
                    &Actor::Human,
                    "oxplow.thread.create",
                    serde_json::json!({ "stream": "str1", "title": title }),
                    false,
                )
                .await
                .unwrap();
        }
    };
    make("pick-b").await;
    let runs = PageRuns::default();
    let id = open(&svc, &runs, "acme/moving").await;
    make("pick-a").await;
    runs.rerun(&svc, &id).await.unwrap();

    // The window drew row b; the run holds a now.
    let err = run_page_action(&svc, &runs, call(&id, None, "go", Some(&[("t", "pick-b")])))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, CommandError::Invalid { message, .. } if message.contains("isn't one")),
        "{err:?}"
    );
    assert!(!titles(&svc).await.iter().any(|t| t.starts_with("go ")));

    // The row it drew is the row held: it runs. So does a press naming none.
    run_page_action(&svc, &runs, call(&id, None, "go", Some(&[("t", "pick-a")])))
        .await
        .unwrap();
    run_page_action(&svc, &runs, call(&id, None, "go", None))
        .await
        .unwrap();
    assert_eq!(
        titles(&svc)
            .await
            .iter()
            .filter(|t| *t == "go pick-a")
            .count(),
        2
    );
}
