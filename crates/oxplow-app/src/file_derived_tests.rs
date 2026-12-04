//! Rows from repo files stay their extension's: a dataset over an entity a
//! file-reading collector wrote is read by its owner, by the person, and by
//! another extension only when the owner exports it — as a query runs.

use std::collections::BTreeMap;
use std::sync::Arc;

use oxplow_db::SqlCell;
use oxplow_domain::run::{Mode, RunContext};
use oxplow_domain::Actor;

use crate::collector_runner::{run_collector, Collectors, RunTrigger};
use crate::pages::runner::{PageRun, PageRunner, RunRequest, RunTarget};
use crate::pages::spec::ViewContext;
use crate::pages::test_support::write;

const Y: &str = "manifest: 2\nname: y\nintent: { purpose: Reads., origin: null, examples: [] }\n\
permissions: [files.read]\n\
collectors:\n\
\x20 - id: hits\n    runtime: starlark\n    entry: hits.star\n    needs: [tree.read]\n    entities:\n      - { name: hits, key: name, columns: { name: text } }\n\
datasets:\n\
\x20 - { name: names, version: 1, description: Names., fields: [{ name: name, type: TEXT, doc: A name. }] }\n\
\x20 - { name: shown, version: 1, description: Shown., fields: [{ name: name, type: TEXT, doc: A name. }] }\n\
exports:\n\
\x20 - { contribution: \"oxplow:oxplow/dataset?dataset=y/shown\", version: 1, visibility: stable }\n";

const X: &str = "manifest: 2\nname: x\nintent: { purpose: Borrows., origin: null, examples: [] }\n\
collectors:\n\
\x20 - id: copy\n    runtime: jaq\n    entry: copy.jq\n    input: \"SELECT name FROM v_y_hits\"\n    entities:\n      - { name: copied, key: name, columns: { name: text } }\n";

fn page(sql: &str) -> String {
    format!(
        "title: P\nloaders:\n  rows: {{ sql: \"{sql}\" }}\nview: {{ viz: table, from: rows }}\n"
    )
}

async fn run(svc: &Arc<crate::Services>, target: RunTarget) -> PageRun {
    PageRunner::of(svc)
        .run(RunRequest {
            target,
            params: BTreeMap::new(),
            ctx: ViewContext::default(),
            viewer: Actor::Human,
        })
        .await
        .unwrap()
}

fn names(run: &PageRun) -> Result<Vec<String>, String> {
    let l = &run.loaders["rows"];
    match &l.error {
        Some(e) => Err(e.clone()),
        None => Ok(l
            .result
            .rows
            .iter()
            .map(|r| match &r[0] {
                SqlCell::Text(t) => t.clone(),
                other => format!("{other:?}"),
            })
            .collect()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn another_extension_reads_file_rows_only_through_what_the_owner_exports() {
    let fx = crate::test_fixtures::services_with_thread().await;
    let svc = &fx.svc;
    let root = svc.layout.project_dir.clone();
    write(&root, ".oxplow/extensions/y/extension.yaml", Y);
    write(
        &root,
        ".oxplow/extensions/y/hits.star",
        "def transform(input):\n    return {\"entities\": {\"hits\": [{\"name\": \"alpha\"}]}}\n",
    );
    write(
        &root,
        ".oxplow/extensions/y/datasets/names.sql",
        "SELECT CAST(name AS TEXT) AS name FROM ref('hits')",
    );
    write(
        &root,
        ".oxplow/extensions/y/datasets/shown.sql",
        "SELECT name FROM ref('names')",
    );
    write(
        &root,
        ".oxplow/extensions/y/pages/own.yaml",
        &page("SELECT name FROM v_y_hits"),
    );
    write(&root, ".oxplow/extensions/x/extension.yaml", X);
    write(
        &root,
        ".oxplow/extensions/x/copy.jq",
        "{entities: {copied: .rows}}",
    );
    for (slug, view) in [
        ("raw", "v_y_hits"),
        ("names", "v_y_names"),
        ("shown", "v_y_shown"),
    ] {
        write(
            &root,
            &format!(".oxplow/extensions/x/pages/{slug}.yaml"),
            &page(&format!("SELECT name FROM {view}")),
        );
    }
    crate::test_fixtures::activate(svc).await;
    let as_person = RunContext::core(Actor::Human, Mode::External);
    let collectors = Collectors::of(svc, &root);
    run_collector(&collectors, &as_person, "y", "hits", RunTrigger::Manual)
        .await
        .unwrap();
    // The datasets over the entity compile now that it has synced.
    crate::test_fixtures::activate(svc).await;

    let page_of = |id: &str| RunTarget::Page(id.to_string());
    assert_eq!(
        names(&run(svc, page_of("y/own")).await),
        Ok(vec!["alpha".into()])
    );
    for refused in ["x/raw", "x/names"] {
        let why = names(&run(svc, page_of(refused)).await).expect_err(refused);
        assert!(
            why.contains("holds rows from repo files") && why.contains("`y`'s `files.read`"),
            "{refused}: {why}"
        );
    }
    assert_eq!(
        names(&run(svc, page_of("x/shown")).await),
        Ok(vec!["alpha".into()]),
        "y exports `shown`"
    );
    // The person reads it: an inline page reads as its viewer.
    let inline =
        crate::pages::schema::parse_inline_page(&page("SELECT name FROM v_y_hits")).unwrap();
    assert_eq!(
        names(&run(svc, RunTarget::Spec(Arc::new(inline))).await),
        Ok(vec!["alpha".into()])
    );
    // `v_dataset` says which datasets hold rows from repo files, and whose.
    let marks = crate::pages::schema::parse_inline_page(&page(
        "SELECT view || ':' || coalesce(file_origin, '-') || ':' || shared FROM v_dataset WHERE view IN ('v_y_hits', 'v_y_names', 'v_y_shown') ORDER BY view",
    ))
    .unwrap();
    assert_eq!(
        names(&run(svc, RunTarget::Spec(Arc::new(marks))).await),
        Ok(vec![
            "v_y_hits:y:0".into(),
            "v_y_names:y:0".into(),
            "v_y_shown:y:1".into(),
        ])
    );
    // A collector's `input:` reads as its extension.
    let err = run_collector(&collectors, &as_person, "x", "copy", RunTrigger::Manual)
        .await
        .expect_err("refused");
    assert!(
        format!("{err:?}").contains("holds rows from repo files"),
        "{err:?}"
    );
}
