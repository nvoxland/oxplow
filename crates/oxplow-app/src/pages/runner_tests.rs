//! Running a page: its loaders in order (temp tables, commands, other
//! pages, inline rows), its tree (a switch's child in view, embeds given
//! params by name), and which loaders a change makes run again.

use std::collections::BTreeMap;

use oxplow_db::SqlCell;
use oxplow_domain::Actor;

use super::runner::*;
use super::test_support::{fixture, run};
use crate::pages::spec::ViewContext;

fn ints(run: &PageRun, loader: &str) -> Vec<i64> {
    run.loaders[loader]
        .result
        .rows
        .iter()
        .map(|r| match &r[0] {
            SqlCell::Int(i) => *i,
            other => panic!("{other:?}"),
        })
        .collect()
}

/// "See also": a `page:` entry links to that page by its title with its
/// params, a `from:` entry makes a link per row of a loader; an unknown page,
/// a loader without `title`/`uri` columns and a repeated uri give no link
/// and no error.
#[tokio::test]
async fn see_also_links_resolve_in_order_without_errors() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/related", &[]).await;
    let links: Vec<(&str, &str, Option<&str>)> = r
        .see_also
        .iter()
        .map(|l| (l.title.as_str(), l.uri.as_str(), l.description.as_deref()))
        .collect();
    assert_eq!(
        links,
        [
            ("Numbers", "oxplow:oxplow/page?n=3&page=acme/numbers", None),
            (
                "Docs",
                "oxplow:oxplow/page?page=acme/numbers",
                Some("The numbers.")
            ),
        ],
        "an unknown page, a repeated uri, an empty uri and a loader with no columns give no link"
    );
}

/// A section's `link` opens its page with the host's params of the names
/// that page declares. A loader's column is never one: a section's rows
/// are not what its page is about. A param the host lacks is left out, and
/// a section with no `link` has none.
#[tokio::test]
async fn a_section_link_carries_the_params_of_its_page() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/linked", &[]).await;
    let links: Vec<(&str, Option<&str>)> = r
        .tree
        .children
        .iter()
        .map(|c| (c.id.as_str(), c.link.as_deref()))
        .collect();
    assert_eq!(
        links,
        [
            (
                "to-numbers",
                Some("oxplow:oxplow/page?n=4&page=acme/numbers")
            ),
            ("to-picked", Some("oxplow:oxplow/page?page=acme/picked")),
            ("plain", None),
        ]
    );
}

#[tokio::test]
async fn loaders_run_in_order_and_later_ones_read_earlier_ones() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/numbers", &[]).await;
    assert_eq!(ints(&r, "big"), [2, 3]);
    assert_eq!(ints(&r, "count"), [2]);
    let r = run(&svc, "acme/numbers", &[("n", SqlCell::Int(3))]).await;
    assert_eq!(ints(&r, "big"), [3]);
    assert_eq!(r.params.get("n"), Some(&SqlCell::Int(3)));
    // The tree mirrors the view.
    assert_eq!(r.tree.id, "stack");
    let ids: Vec<&str> = r.tree.children.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["big", "count"]);
}

#[tokio::test]
async fn an_embed_takes_params_by_name_from_the_hosts_loaders() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/host", &[]).await;
    let embed = r.tree.children[0].embed.as_ref().expect("the embed ran");
    assert_eq!(embed.page.id, "acme/picked");
    assert_eq!(ints(embed, "echo"), [3], "`total` came from loader `first`");
    // Another page's loader, run with the params it was given.
    assert_eq!(ints(&r, "borrowed"), [3]);
    // Inline rows.
    assert_eq!(r.loaders["colors"].result.columns, ["state"]);
    assert_eq!(r.loaders["colors"].result.rows.len(), 2);
}

/// Every section is in the run, rows or none: a page keeps one shape, and
/// an empty section says so with its `empty:` line.
#[tokio::test]
async fn an_empty_section_stays_in_the_run() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/sparse", &[]).await;
    let ids: Vec<&str> = r.tree.children.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["some", "none", "shown"]);
}

#[tokio::test]
async fn a_switch_runs_only_the_child_in_view() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/areas", &[]).await;
    let ids: Vec<&str> = r.tree.children.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["one"]);
    let r = run(&svc, "acme/areas", &[("area", SqlCell::Text("two".into()))]).await;
    let ids: Vec<&str> = r.tree.children.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["two"]);
    assert!(
        !r.loaders.contains_key("one"),
        "a loader only the hidden child shows doesn't run"
    );
}

/// A node's `when` keeps it out of the run while its params say so: the
/// one shown is the only child, and the hidden one's loader doesn't run.
/// Blank text is empty.
#[tokio::test]
async fn a_node_when_shows_it_only_while_its_params_say() {
    let (_dir, svc) = fixture().await;
    let ids =
        |r: &PageRun| -> Vec<String> { r.tree.children.iter().map(|c| c.id.clone()).collect() };
    let r = run(&svc, "acme/chosen", &[]).await;
    assert_eq!(ids(&r), ["every"]);
    assert!(
        !r.loaders.contains_key("found"),
        "the hidden node's loader doesn't run"
    );
    let r = run(&svc, "acme/chosen", &[("q", SqlCell::Text("  ".into()))]).await;
    assert_eq!(ids(&r), ["every"]);
    let r = run(&svc, "acme/chosen", &[("q", SqlCell::Text("fix".into()))]).await;
    assert_eq!(ids(&r), ["found"]);
    assert!(
        !r.loaders.contains_key("every"),
        "the hidden node's loader doesn't run"
    );
}

/// A custom component says how it sizes (`size:` in `custom_components:`);
/// the run carries it on each viz and node that shows it, so the page lays
/// out before the frame loads: `fill` takes the page's height (the viz
/// fills), `content` (the default) is as tall as what it draws.
#[tokio::test]
async fn a_run_carries_each_custom_components_declared_size() {
    use crate::pages::spec::ComponentSize;
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "gamma/sized", &[]).await;
    let viz = |id: &str| match &r
        .page
        .nodes()
        .into_iter()
        .find(|n| n.id == id)
        .unwrap()
        .kind
    {
        crate::pages::schema::NodeKind::Viz { config, .. } => (*config).clone(),
        _ => panic!("a viz"),
    };
    // A page whose view has a `size: fill` component is full width: the
    // layout is re-derived once the sizes are in.
    assert_eq!(r.page.layout, crate::pages::schema::Width::Full);
    assert_eq!(
        r.page.wide_by().as_deref(),
        Some("custom"),
        "the viz that fills says why"
    );
    let board = viz("board");
    assert_eq!(board.sizing, Some(ComponentSize::Fill));
    assert!(board.fills, "a component that fills makes its viz fill");
    let chart = viz("chart");
    assert_eq!(chart.sizing, Some(ComponentSize::Content));
    assert!(!chart.fills);
    let node = r.page.nodes().into_iter().find(|n| n.id == "node").unwrap();
    match &node.kind {
        crate::pages::schema::NodeKind::Component { sizing, .. } => {
            assert_eq!(*sizing, ComponentSize::Fill)
        }
        _ => panic!("a component node"),
    }
}

/// A loader only a choice's `options_from` names feeds the rail's list
/// and a form's open, on demand: a run of the page doesn't run it. One a
/// node also shows still runs.
#[tokio::test]
async fn a_loader_only_a_choice_names_does_not_run_with_the_page() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/chooser", &[]).await;
    assert!(r.loaders.contains_key("shown"));
    assert!(
        !r.loaders.contains_key("modes"),
        "an option-list loader runs on demand only"
    );
    let r = run(&svc, "acme/chooser_shown", &[]).await;
    assert!(r.loaders.contains_key("modes"), "a node shows it");
}

#[tokio::test]
async fn a_command_loader_runs_a_read_command_and_refuses_any_other() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/queried", &[]).await;
    assert_eq!(r.loaders["q"].error, None);
    assert_eq!(r.loaders["q"].result.columns, ["seven"]);
    assert_eq!(ints(&r, "q"), [7]);
    let r = run(&svc, "acme/writes", &[]).await;
    let err = r.loaders["w"].error.as_deref().unwrap_or_default();
    assert!(err.contains("isn't a read"), "{err}");
}

/// `items:` takes a list inside a command's result as the rows: the
/// definition's `nodes`, one row per node.
#[tokio::test]
async fn a_command_loaders_items_are_a_list_in_its_result() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/listed", &[]).await;
    assert_eq!(r.loaders["nodes"].error, None);
    let result = &r.loaders["nodes"].result;
    let id = result
        .columns
        .iter()
        .position(|c| c == "id")
        .expect("an id column");
    let ids: Vec<String> = result
        .rows
        .iter()
        .map(|row| format!("{:?}", row[id]))
        .collect();
    assert_eq!(ids.len(), 3, "{ids:?}");
    let err = r.loaders["missing"].error.as_deref().unwrap_or_default();
    assert!(err.contains("returned no `nope`"), "{err}");
}

/// A page resolves `head_sha` itself from the viewed stream: a change to
/// `v_stream` (a commit, a branch switch) reaches the loaders that bind
/// it, and only those.
#[tokio::test]
async fn a_stream_change_reaches_what_binds_head_sha() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/headed", &[]).await;
    let kept = unreached(&r, &["v_stream".to_string()], &[]);
    let keys: Vec<&String> = kept.keys().collect();
    assert_eq!(keys, [&r.loaders["other"].key], "only `at` re-runs");
}

/// A page that needs a capability that isn't active runs nothing and says
/// what it needs, instead of showing nothing.
#[tokio::test]
async fn a_page_whose_needs_are_unmet_says_so_and_runs_nothing() {
    let (_dir, svc) = fixture().await;
    let run_with = |active| {
        let svc = svc.clone();
        async move {
            PageRunner::of(&svc)
                .run(RunRequest {
                    target: RunTarget::Page("acme/needy".into()),
                    params: BTreeMap::new(),
                    ctx: ViewContext {
                        active,
                        ..ViewContext::default()
                    },
                    viewer: Actor::Human,
                })
                .await
                .unwrap()
        }
    };
    let r = run_with(Some(crate::capabilities::Active::default())).await;
    let inactive = r.inactive.expect("unmet");
    assert_eq!(inactive.needs, ["snapshots"]);
    assert!(!inactive.message.is_empty());
    assert!(r.loaders.is_empty());
    // Where nothing says what's active (a check), it runs.
    let r = run_with(None).await;
    assert!(r.inactive.is_none());
    assert_eq!(ints(&r, "q"), [1]);
}

/// A resource page reads the record its URI names as `FROM content`, run
/// before its own loaders; a URI that names nothing gives no rows.
#[tokio::test(flavor = "multi_thread")]
async fn a_resource_page_reads_its_content() {
    let (dir, svc) = fixture().await;
    std::fs::write(dir.path().join("notes.txt"), "0123456789").unwrap();
    let uri = |path: &str| SqlCell::Text(format!("oxplow:oxplow/file?path={path}"));
    let r = run(&svc, "acme/file-look", &[("uri", uri("notes.txt"))]).await;
    for name in ["content", "shown", "bare"] {
        assert_eq!(r.loaders[name].error, None, "{name}");
    }
    assert_eq!(
        r.loaders["shown"].result.rows,
        [[
            SqlCell::Text("notes.txt".into()),
            SqlCell::Text("01234567".into()),
            SqlCell::Int(1)
        ]]
    );
    let r = run(&svc, "acme/file-look", &[("uri", uri("gone.txt"))]).await;
    assert_eq!(r.loaders["shown"].error, None);
    assert!(r.loaders["shown"].result.rows.is_empty());
    assert_eq!(ints(&r, "bare"), [0]);
    // Opened with no URI there is nothing to read, but `content` keeps the
    // columns a file's would have, so a loader naming one still runs.
    let r = run(&svc, "acme/file-look", &[]).await;
    assert_eq!(r.loaders["content"].error, None);
    assert!(r.loaders["content"].result.rows.is_empty());
    assert!(
        r.loaders["content"]
            .result
            .columns
            .iter()
            .any(|c| c == "is_text")
            && r.loaders["content"]
                .result
                .columns
                .iter()
                .any(|c| c == "text"),
        "{:?}",
        r.loaders["content"].result.columns
    );
    assert_eq!(r.loaders["shown"].error, None);
    assert_eq!(ints(&r, "bare"), [0]);
}

#[tokio::test]
async fn an_unknown_param_is_refused() {
    let (_dir, svc) = fixture().await;
    let err = PageRunner::of(&svc)
        .run(RunRequest {
            target: RunTarget::Page("acme/numbers".into()),
            params: BTreeMap::from([("nope".to_string(), SqlCell::Int(1))]),
            ctx: ViewContext::default(),
            viewer: Actor::Human,
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("nope"), "{err}");
}

/// What a change makes run again: the loaders that read a changed dataset
/// or bind a changed param, and every loader downstream of them.
#[tokio::test]
async fn a_change_dirties_what_reads_it_and_what_follows() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/numbers", &[]).await;
    let page = &r.page;
    let none: [String; 0] = [];
    assert_eq!(
        dirty_loaders(page, &r, &none, &["n".to_string()]),
        ["big", "count"]
    );
    assert!(dirty_loaders(page, &r, &["v_commit".to_string()], &none).is_empty());
    let r = run(&svc, "acme/queried", &[]).await;
    assert_eq!(
        dirty_loaders(&r.page, &r, &["v_dataset".to_string()], &none),
        ["q"]
    );
}

/// A page loader reads what its loader's chain on the other page read: a
/// borrowed loader over a temp table still follows the dataset behind it,
/// so an open run re-runs it (a worktree's Branch part borrows
/// `branch-status`'s `facts`, which reads `v_branch_divergence` through
/// `status` and `marks`).
#[tokio::test]
async fn a_page_loader_follows_what_its_borrowed_chain_read() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/borrows-after", &[]).await;
    assert_eq!(r.loaders["borrowed"].error, None);
    let none: [String; 0] = [];
    assert_eq!(
        dirty_loaders(&r.page, &r, &["v_dataset".to_string()], &none),
        ["borrowed"]
    );
    assert!(unreached(&r, &["v_dataset".to_string()], &none).is_empty());
}

#[tokio::test]
async fn a_query_binds_an_earlier_loaders_column_by_name() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/bound", &[]).await;
    assert_eq!(r.loaders["echo"].error, None);
    assert_eq!(ints(&r, "echo"), [42]);
}

/// Another extension's pages mounted at a slot run as embeds there, given
/// the host's params by name; `at: start` puts one first among the slot's
/// siblings.
#[tokio::test]
async fn a_slot_runs_the_pages_mounted_at_it() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/slotted", &[]).await;
    let ids: Vec<&str> = r.tree.children.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        ["beta.early", "first", "sections", "last"],
        "{:?}",
        r.tree
    );
    let slot = &r.tree.children[2];
    let mounted: Vec<&str> = slot.children.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(mounted, ["beta.extra"]);
    let extra = slot.children[0].embed.as_ref().expect("it ran");
    assert_eq!(extra.page.id, "beta/extra");
    assert_eq!(ints(extra, "echo"), [4], "`n` flowed from the host");
}

fn budget_page(slug: &str, yaml: &str) -> super::schema::Page {
    super::schema::parse_page(
        "acme",
        "acme",
        slug,
        "budget-test.yaml",
        yaml,
        super::schema::PageKind::Page,
    )
    .unwrap()
}

fn result_bytes(run: &PageRun) -> usize {
    fn nodes(node: &RunNode) -> usize {
        node.embed.as_deref().map(result_bytes).unwrap_or(0)
            + node.children.iter().map(nodes).sum::<usize>()
    }
    run.loaders
        .values()
        // Every admitted result is bounded, so this test-only serialization
        // cannot allocate an arbitrary loader's original output.
        .map(|loader| serde_json::to_vec(&loader.result).unwrap().len())
        .sum::<usize>()
        + nodes(&run.tree)
        + run.rail.as_ref().map(nodes).unwrap_or(0)
}

#[tokio::test]
async fn the_page_result_budget_omits_an_oversized_single_cell_and_marks_truncated() {
    let (_dir, svc) = fixture().await;
    let page = budget_page(
        "huge-cell",
        "title: Huge cell\nloaders:\n  huge: { sql: \"SELECT hex(zeroblob(3000000)) AS payload\" }\nview: { viz: table, from: huge }\n",
    );
    let run = PageRunner::of(&svc)
        .run(RunRequest {
            target: RunTarget::Spec(std::sync::Arc::new(page)),
            params: BTreeMap::new(),
            ctx: ViewContext::default(),
            viewer: Actor::Human,
        })
        .await
        .unwrap();
    let loader = &run.loaders["huge"];
    assert!(loader.error.is_none(), "{:?}", loader.error);
    assert_eq!(loader.result.columns, ["payload"]);
    assert!(loader.result.rows.is_empty());
    assert!(loader.result.truncated);
    assert!(result_bytes(&run) <= MAX_RESULT_BYTES);
}

#[tokio::test]
async fn downstream_loaders_read_only_rows_admitted_to_the_page_result_budget() {
    let (_dir, svc) = fixture().await;
    let page = budget_page(
        "cropped-input",
        "title: Cropped input\nloaders:\n  huge:\n    sql: \"WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x < 8) SELECT x, hex(zeroblob(500000)) AS payload FROM n\"\n  count: { sql: \"SELECT count(*) AS n FROM huge\" }\nview: { viz: number, from: count }\n",
    );
    let run = PageRunner::of(&svc)
        .run(RunRequest {
            target: RunTarget::Spec(std::sync::Arc::new(page)),
            params: BTreeMap::new(),
            ctx: ViewContext::default(),
            viewer: Actor::Human,
        })
        .await
        .unwrap();
    assert!(run.loaders["huge"].error.is_none());
    assert!(run.loaders["count"].error.is_none());
    assert!(run.loaders["huge"].result.truncated);
    assert_eq!(run.loaders["huge"].result.rows.len(), 5);
    assert_eq!(ints(&run, "count"), [5]);
    assert!(result_bytes(&run) <= MAX_RESULT_BYTES);
}

#[tokio::test]
async fn the_page_result_budget_is_shared_by_embeds_including_memo_copies_on_rerun() {
    let (dir, svc) = fixture().await;
    let child = budget_page(
        "large-child",
        "title: Large child\nloaders:\n  payload: { sql: \"SELECT hex(zeroblob(1500000)) AS payload\" }\nview: { viz: table, from: payload }\n",
    );
    let page = budget_page(
        "repeated-embeds",
        "title: Repeated embeds\nview:\n  stack:\n  - { id: first, embed: { page: acme/large-child } }\n  - { id: second, embed: { page: acme/large-child } }\nrail: { id: rail-copy, embed: { page: acme/large-child } }\n",
    );
    let mut runner = PageRunner::of(&svc);
    runner.draft = Some(Draft {
        extension: "acme".into(),
        checkout: dir.path().to_path_buf(),
        pages: vec![child],
        grant: Default::default(),
        broken: Vec::new(),
    });
    let request = RunRequest {
        target: RunTarget::Spec(std::sync::Arc::new(page)),
        params: BTreeMap::new(),
        ctx: ViewContext::default(),
        viewer: Actor::Human,
    };
    let run = runner.run(request.clone()).await.unwrap();
    let first = run.tree.children[0].embed.as_ref().unwrap();
    let second = run.tree.children[1].embed.as_ref().unwrap();
    let rail = run.rail.as_ref().unwrap().embed.as_ref().unwrap();
    assert_eq!(first.loaders["payload"].result.rows.len(), 1);
    assert!(!first.loaders["payload"].result.truncated);
    assert!(second.loaders["payload"].result.rows.is_empty());
    assert!(second.loaders["payload"].result.truncated);
    assert!(rail.loaders["payload"].result.rows.is_empty());
    assert!(rail.loaders["payload"].result.truncated);
    assert_ne!(first.loaders["payload"].key, second.loaders["payload"].key);
    assert!(result_bytes(&run) <= MAX_RESULT_BYTES);
    let seed = unreached(&run, &[], &[]);
    let rerun = runner.run_seeded(request, seed).await.unwrap();
    assert_eq!(run, rerun);
    assert!(result_bytes(&rerun) <= MAX_RESULT_BYTES);
}

#[tokio::test]
async fn a_page_loader_does_not_double_charge_its_transient_source_page_results() {
    let (dir, svc) = fixture().await;
    let child = budget_page(
        "large-source",
        "title: Large source\nloaders:\n  payload: { sql: \"SELECT hex(zeroblob(2000000)) AS payload\" }\nview: { viz: table, from: payload }\n",
    );
    let page = budget_page(
        "borrow-large",
        "title: Borrow large\nloaders:\n  borrowed: { page: acme/large-source, loader: payload }\nview: { viz: table, from: borrowed }\n",
    );
    let mut runner = PageRunner::of(&svc);
    runner.draft = Some(Draft {
        extension: "acme".into(),
        checkout: dir.path().to_path_buf(),
        pages: vec![child],
        grant: Default::default(),
        broken: Vec::new(),
    });
    let run = runner
        .run(RunRequest {
            target: RunTarget::Spec(std::sync::Arc::new(page)),
            params: BTreeMap::new(),
            ctx: ViewContext::default(),
            viewer: Actor::Human,
        })
        .await
        .unwrap();
    let borrowed = &run.loaders["borrowed"];
    assert!(borrowed.error.is_none(), "{:?}", borrowed.error);
    assert_eq!(borrowed.result.rows.len(), 1);
    assert!(!borrowed.result.truncated);
    assert!(result_bytes(&run) <= MAX_RESULT_BYTES);
}

/// A page loader runs only the borrowed loader and the loaders it reads,
/// never the source page's other loaders or its view: four panel parts
/// borrowing one loader each from a page with four ran that page whole
/// four times on every change. Here the source's other loader would use
/// up the transient budget the borrowed one is charged against.
#[tokio::test]
async fn a_page_loader_runs_only_the_borrowed_loaders_chain() {
    let (dir, svc) = fixture().await;
    let child = budget_page(
        "two-loaders",
        "title: Two loaders\nloaders:\n  other: { sql: \"SELECT hex(zeroblob(1500000)) AS payload\" }\n  base: { sql: \"SELECT 1500000 AS n\" }\n  wanted: { sql: \"SELECT hex(zeroblob(n)) AS payload FROM base\" }\nview: { viz: table, from: other }\n",
    );
    let page = budget_page(
        "borrow-one",
        "title: Borrow one\nloaders:\n  borrowed: { page: acme/two-loaders, loader: wanted }\nview: { viz: table, from: borrowed }\n",
    );
    let mut runner = PageRunner::of(&svc);
    runner.draft = Some(Draft {
        extension: "acme".into(),
        checkout: dir.path().to_path_buf(),
        pages: vec![child],
        grant: Default::default(),
        broken: Vec::new(),
    });
    let run = runner
        .run(RunRequest {
            target: RunTarget::Spec(std::sync::Arc::new(page)),
            params: BTreeMap::new(),
            ctx: ViewContext::default(),
            viewer: Actor::Human,
        })
        .await
        .unwrap();
    let borrowed = &run.loaders["borrowed"];
    assert!(borrowed.error.is_none(), "{:?}", borrowed.error);
    assert!(
        !borrowed.result.truncated,
        "the other loader ran and took the budget"
    );
    assert_eq!(borrowed.result.rows.len(), 1);
}

/// A `replaceable:` node runs the page that stands in for it — the only
/// extension replacing an unbound target, here — as an embed, given the
/// target's props by name from the host's params, and says whose it is;
/// the person choosing `oxplow` keeps the node's own content.
#[tokio::test]
async fn a_replaceable_node_runs_the_replacement_that_stands_in_for_it() {
    let dir = tempfile::tempdir().unwrap();
    crate::test_fixtures::init_git_repo(dir.path());
    let write = |rel: &str, body: &str| {
        let p = dir.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    };
    write(
        ".oxplow/extensions/acme/extension.yaml",
        "manifest: 2\nname: acme\nintent:\n  purpose: test\n",
    );
    write(
        ".oxplow/extensions/acme/pages/board.yaml",
        "title: Board\nparams: [{ name: scope, default: all }, { name: thread_id }]\nloaders:\n  own: { sql: \"SELECT 1 AS n\" }\nview: { id: cards, viz: table, from: own, replaceable: task.board }\n",
    );
    write(
        ".oxplow/extensions/beta/extension.yaml",
        "manifest: 2\nname: beta\nintent:\n  purpose: test\nui:\n  mounts:\n    - { page: lanes, at: task.board }\n",
    );
    write(
        ".oxplow/extensions/beta/pages/lanes.yaml",
        "title: Lanes\nparams: [{ name: scope }, { name: thread_id }]\nloaders:\n  echo: { sql: \"SELECT :scope AS scope\" }\nview: { viz: table, from: echo }\n",
    );
    let svc = crate::Services::in_memory(dir.path()).await.unwrap();
    let problems = crate::test_fixtures::activate_with_problems(&svc).await;
    assert!(problems.is_empty(), "{problems:?}");

    let r = run(&svc, "acme/board", &[]).await;
    assert_eq!(r.tree.id, "cards");
    assert_eq!(r.tree.replaced_by.as_deref(), Some("beta"));
    let lanes = r.tree.embed.as_ref().expect("the replacement ran");
    assert_eq!(lanes.page.id, "beta/lanes");
    assert_eq!(
        lanes.loaders["echo"].result.rows,
        [[SqlCell::Text("all".into())]],
        "`scope` flowed from the host"
    );

    svc.config
        .write()
        .unwrap()
        .replacements
        .insert("task.board".into(), "oxplow".into());
    let own = run(&svc, "acme/board", &[]).await;
    assert_eq!(own.tree.replaced_by, None);
    assert!(own.tree.embed.is_none(), "{:?}", own.tree);
}

/// A replaceable target of a shared model's items, bound to the item's store
/// (`task.detail.state`): the extension that fills the model as the store the
/// item's `provider` names replaces it, and no other store's item takes it.
#[tokio::test]
async fn a_model_bound_target_is_replaced_by_the_items_own_store() {
    let dir = tempfile::tempdir().unwrap();
    crate::test_fixtures::init_git_repo(dir.path());
    let write = |rel: &str, body: &str| {
        let p = dir.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    };
    write(
        ".oxplow/extensions/acme/extension.yaml",
        "manifest: 2\nname: acme\nintent:\n  purpose: test\n",
    );
    write(
        ".oxplow/extensions/acme/pages/host.yaml",
        "title: Host\nparams: [{ name: uri }]\nloaders:\n  own: { sql: \"SELECT 1 AS n\" }\nview: { id: state, viz: table, from: own, replaceable: task.detail.state }\n",
    );
    // A second store of the task model, replacing the state control.
    write(
        ".oxplow/extensions/beta/extension.yaml",
        "manifest: 2\nname: beta\nrequires: [oxplow-bundled]\nintent:\n  purpose: test\nfills:\n  - model: oxplow/task_record\n    stores: [beta]\n    stages:\n      - { id: open, title: Open, bucket: todo }\n      - { id: doing, title: Doing, bucket: in_progress }\n      - { id: shut, title: Shut, bucket: done }\nui:\n  mounts:\n    - { page: state, at: task.detail.state }\n",
    );
    write(
        ".oxplow/extensions/beta/pages/state.yaml",
        "title: State\nparams: [{ name: uri }]\nloaders:\n  echo: { sql: \"SELECT :uri AS uri\" }\nview: { viz: table, from: echo }\n",
    );
    let svc = crate::Services::in_memory(dir.path()).await.unwrap();
    let problems = crate::test_fixtures::activate_with_problems(&svc).await;
    assert!(problems.is_empty(), "{problems:?}");

    let beta = "oxplow:oxplow/task?id=b1&provider=beta";
    let r = run(&svc, "acme/host", &[("uri", SqlCell::Text(beta.into()))]).await;
    assert_eq!(r.tree.replaced_by.as_deref(), Some("beta"));

    let oxtask = "oxplow:oxplow/task?id=tsk1&provider=oxtask";
    let r = run(&svc, "acme/host", &[("uri", SqlCell::Text(oxtask.into()))]).await;
    assert_eq!(r.tree.replaced_by, None, "oxtask's items keep oxplow's own");
}

/// A knowledge page's body (`knowledge.detail.body`) is bound to the page's
/// store, which its URI names as `store` (a task's names `provider`): the
/// extension that fills the knowledge model as that store replaces it, and
/// another store's page keeps oxplow's own.
#[tokio::test]
async fn a_knowledge_body_is_replaced_by_the_pages_own_store() {
    let dir = tempfile::tempdir().unwrap();
    crate::test_fixtures::init_git_repo(dir.path());
    let write = |rel: &str, body: &str| {
        let p = dir.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    };
    write(
        ".oxplow/extensions/acme/extension.yaml",
        "manifest: 2\nname: acme\nintent:\n  purpose: test\n",
    );
    write(
        ".oxplow/extensions/acme/pages/host.yaml",
        "title: Host\nparams: [{ name: uri }]\nloaders:\n  own: { sql: \"SELECT 1 AS n\" }\nview: { id: body, viz: table, from: own, replaceable: knowledge.detail.body }\n",
    );
    write(
        ".oxplow/extensions/beta/extension.yaml",
        "manifest: 2\nname: beta\nrequires: [oxplow-bundled]\nintent:\n  purpose: test\nfills:\n  - model: oxplow/knowledge_record\n    stores: [beta]\nui:\n  mounts:\n    - { page: body, at: knowledge.detail.body }\n",
    );
    write(
        ".oxplow/extensions/beta/pages/body.yaml",
        "title: Body\nparams: [{ name: uri }]\nloaders:\n  echo: { sql: \"SELECT :uri AS uri\" }\nview: { viz: table, from: echo }\n",
    );
    let svc = crate::Services::in_memory(dir.path()).await.unwrap();
    let problems = crate::test_fixtures::activate_with_problems(&svc).await;
    assert!(problems.is_empty(), "{problems:?}");

    let beta = "oxplow:oxplow/knowledge?id=p1&store=beta";
    let r = run(&svc, "acme/host", &[("uri", SqlCell::Text(beta.into()))]).await;
    assert_eq!(r.tree.replaced_by.as_deref(), Some("beta"));

    let other = "oxplow:oxplow/knowledge?id=p1&store=elsewhere";
    let r = run(&svc, "acme/host", &[("uri", SqlCell::Text(other.into()))]).await;
    assert_eq!(
        r.tree.replaced_by, None,
        "another store's page keeps oxplow's own"
    );
}

/// A loader with no columns (nothing came back, or it failed) is not a
/// table SQLite can hold: what reads it yields no rows, or says what it
/// read failed, never a syntax error.
#[tokio::test]
async fn a_loader_that_reads_one_with_no_columns_does_not_fail_in_sql() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/emptied", &[]).await;
    assert_eq!(r.loaders["none"].error, None);
    assert_eq!(r.loaders["after_none"].error, None);
    assert!(r.loaders["after_none"].result.rows.is_empty());
    let err = r.loaders["after_broken"]
        .error
        .as_deref()
        .unwrap_or_default();
    assert!(
        err.contains("`broken`") && err.contains("returned no `nope`"),
        "{err}"
    );
    assert!(!err.contains("syntax"), "{err}");
}

fn texts(run: &PageRun, loader: &str, column: &str) -> Vec<Option<String>> {
    let result = &run.loaders[loader].result;
    let at = result
        .columns
        .iter()
        .position(|c| c == column)
        .unwrap_or_else(|| panic!("no column `{column}` in {:?}", result.columns));
    result
        .rows
        .iter()
        .map(|r| match &r[at] {
            SqlCell::Null(()) => None,
            SqlCell::Text(t) => Some(t.clone()),
            SqlCell::Int(i) => Some(i.to_string()),
            other => panic!("{other:?}"),
        })
        .collect()
}

/// A `parse` loader's rows: a CSV's header names the columns and every
/// cell is text (a short row is padded with nulls, a blank or repeated
/// header gets a name); a TSV reads the same way on tabs.
#[tokio::test]
async fn a_parse_loader_reads_a_csv_or_tsv_as_a_table() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/parsed_sheet", &[]).await;
    assert_eq!(r.loaders["csv"].error, None);
    assert_eq!(
        r.loaders["csv"].result.columns,
        ["name", "column_2", "n", "n_2"]
    );
    assert_eq!(
        texts(&r, "csv", "name"),
        [Some("ant".into()), Some("bee, the".into())]
    );
    assert_eq!(texts(&r, "csv", "n_2"), [Some("x".into()), None]);
    assert_eq!(r.loaders["tsv"].result.columns, ["a", "b"]);
    assert_eq!(texts(&r, "tsv", "b"), [Some("2".into()), Some("4".into())]);
    // Nothing to read: no rows, no error.
    assert_eq!(r.loaders["blank"].error, None);
    assert!(r.loaders["blank"].result.rows.is_empty());
}

/// A JSON or YAML document is a tree: a row per value with its path as
/// `id`, its parent's as `parent` (a top-level value has none), its key or
/// index as `name`, its `kind`, a scalar's `value` and a container's
/// `count` of children. A document that doesn't parse is the loader's error.
#[tokio::test]
async fn a_parse_loader_reads_json_or_yaml_as_a_tree() {
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/parsed_tree", &[]).await;
    assert_eq!(r.loaders["yaml"].error, None);
    assert_eq!(
        r.loaders["yaml"].result.columns,
        ["id", "parent", "name", "kind", "value", "count"]
    );
    assert_eq!(
        texts(&r, "yaml", "id"),
        ["/name", "/items", "/items/0", "/items/1", "/items/1/deep"].map(|s| Some(s.into()))
    );
    assert_eq!(
        texts(&r, "yaml", "parent"),
        [
            None,
            None,
            Some("/items".into()),
            Some("/items".into()),
            Some("/items/1".into())
        ]
    );
    assert_eq!(
        texts(&r, "yaml", "name"),
        ["name", "items", "0", "1", "deep"].map(|s| Some(s.into()))
    );
    assert_eq!(
        texts(&r, "yaml", "kind"),
        ["string", "array", "number", "object", "boolean"].map(|s| Some(s.into()))
    );
    assert_eq!(
        texts(&r, "yaml", "value"),
        [
            Some("k".into()),
            None,
            Some("1".into()),
            None,
            Some("true".into())
        ]
    );
    assert_eq!(
        texts(&r, "yaml", "count"),
        [None, Some("2".into()), None, Some("1".into()), None]
    );
    // JSON reads the same way; a scalar document is one unnamed row.
    assert_eq!(
        texts(&r, "json", "name"),
        [Some("a".into()), Some("0".into())]
    );
    assert_eq!(texts(&r, "scalar", "value"), [Some("7".into())]);
    let err = r.loaders["bad"].error.as_deref().unwrap_or_default();
    assert!(err.contains("isn't json"), "{err}");
    // Nothing to read (a file that isn't there): no rows, no error, the
    // tree's columns — never a null value at the root.
    for name in ["blank_yaml", "blank_json"] {
        assert_eq!(r.loaders[name].error, None, "{name}");
        assert!(r.loaders[name].result.rows.is_empty(), "{name}");
        assert_eq!(r.loaders[name].result.columns[0], "id", "{name}");
    }
}

/// A wide view inside an embed makes the embedding page full width: the
/// layout is derived where the embed is resolved, with the same rule.
#[tokio::test]
async fn a_wide_view_inside_an_embed_makes_the_page_full_width() {
    use crate::pages::schema::Width;
    let (_dir, svc) = fixture().await;
    let r = run(&svc, "acme/narrow-host", &[]).await;
    assert_eq!(r.page.wide_by(), None, "its own views are narrow");
    assert_eq!(r.page.layout, Width::Full);
    assert_eq!(r.wide_by().as_deref(), Some("matrix, in embed inside"));
}

/// A query over a loader sees all the loader's rows, not the first ones a
/// table of it draws; past what a query can hold it says so.
#[tokio::test]
async fn a_loader_reads_every_row_of_an_earlier_one() {
    let (_dir, svc) = fixture().await;
    let counted = |rows: usize| {
        budget_page(
            "counted",
            &format!(
                "title: Counted\nloaders:\n  runs: {{ sql: \"WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x < {rows}) SELECT x FROM n\" }}\n  count: {{ sql: \"SELECT count(*) AS n FROM runs\" }}\nview: {{ viz: number, from: count }}\n"
            ),
        )
    };
    for (rows, read, says) in [(1200, 1200, false), (20_000, 10_000, true)] {
        let run = PageRunner::of(&svc)
            .run(RunRequest {
                target: RunTarget::Spec(std::sync::Arc::new(counted(rows))),
                params: BTreeMap::new(),
                ctx: ViewContext::default(),
                viewer: Actor::Human,
            })
            .await
            .unwrap();
        assert_eq!(ints(&run, "count"), [read]);
        let notes = &run.loaders["count"].result.notes;
        assert_eq!(notes.len(), usize::from(says), "{notes:?}");
        // The loader's own rows are as many as any table gets.
        assert_eq!(run.loaders["runs"].result.rows.len(), 500);
        assert!(run.loaders["runs"].result.truncated);
    }
}

/// `rows` numbers, from 1.
fn numbers(rows: usize) -> String {
    format!("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x < {rows})")
}

/// A change that reaches a loader and not the one it reads runs it again
/// over every row of that one, not over the rows that were shown.
#[tokio::test]
async fn a_re_run_reads_every_row_of_a_loader_it_keeps() {
    let (_dir, svc) = fixture().await;
    let page = budget_page(
        "kept",
        &format!(
            "title: Kept\nloaders:\n  runs: {{ sql: \"{} SELECT x FROM n\" }}\n  count: {{ sql: \"SELECT (SELECT count(*) FROM runs) AS n WHERE EXISTS (SELECT 1 FROM v_dataset)\" }}\nview: {{ viz: number, from: count }}\n",
            numbers(1200)
        ),
    );
    let request = RunRequest {
        target: RunTarget::Spec(std::sync::Arc::new(page)),
        params: BTreeMap::new(),
        ctx: ViewContext::default(),
        viewer: Actor::Human,
    };
    let runner = PageRunner::of(&svc);
    let run = runner.run(request.clone()).await.unwrap();
    assert_eq!(ints(&run, "count"), [1200]);
    let seed = unreached(&run, &["v_dataset".to_string()], &[]);
    assert_eq!(seed.len(), 1, "`runs` is kept");
    let rerun = runner.run_seeded(request, seed).await.unwrap();
    assert_eq!(ints(&rerun, "count"), [1200]);
    assert!(rerun.loaders["count"].result.notes.is_empty());
}

/// The rows read only for another loader's query don't spend the page's
/// budget: the loaders after it have theirs.
#[tokio::test]
async fn rows_read_for_a_query_leave_the_page_its_budget() {
    let (_dir, svc) = fixture().await;
    let page = budget_page(
        "long-rows",
        &format!(
            "title: Long rows\nloaders:\n  runs: {{ sql: \"{} SELECT x, hex(zeroblob(1000)) AS text FROM n\" }}\n  count: {{ sql: \"SELECT count(*) AS n FROM runs\" }}\n  after: {{ sql: \"SELECT hex(zeroblob(20000)) AS text\" }}\nview: {{ viz: table, from: after }}\n",
            numbers(5000)
        ),
    );
    let run = PageRunner::of(&svc)
        .run(RunRequest {
            target: RunTarget::Spec(std::sync::Arc::new(page)),
            params: BTreeMap::new(),
            ctx: ViewContext::default(),
            viewer: Actor::Human,
        })
        .await
        .unwrap();
    assert_eq!(run.loaders["after"].result.rows.len(), 1);
    assert_eq!(run.loaders["runs"].result.rows.len(), 500);
    // As many rows as the budget of one result holds.
    assert!(ints(&run, "count")[0] > 2000, "{:?}", ints(&run, "count"));
    assert_eq!(run.loaders["count"].result.notes.len(), 1);
}

/// A loader borrowed from another page is read whole for a query too, and
/// one that isn't a query's keeps all it found.
#[tokio::test]
async fn a_borrowed_loader_is_read_whole_for_a_query() {
    let (dir, svc) = fixture().await;
    let rows = (0..600)
        .map(|n| format!("{{ n: {n} }}"))
        .collect::<Vec<_>>();
    let source = budget_page(
        "many",
        &format!(
            "title: Many\nloaders:\n  runs: {{ sql: \"{} SELECT x FROM n\" }}\n  given: {{ rows: [{}] }}\nview: {{ viz: table, from: runs }}\n",
            numbers(1200),
            rows.join(", ")
        ),
    );
    let page = budget_page(
        "borrows",
        "title: Borrows\nloaders:\n  runs: { page: acme/many, loader: runs }\n  given: { page: acme/many, loader: given }\n  count: { sql: \"SELECT count(*) AS n FROM runs\" }\nview: { viz: number, from: count }\n",
    );
    let mut runner = PageRunner::of(&svc);
    runner.draft = Some(Draft {
        extension: "acme".into(),
        checkout: dir.path().to_path_buf(),
        pages: vec![source],
        grant: Default::default(),
        broken: Vec::new(),
    });
    let run = runner
        .run(RunRequest {
            target: RunTarget::Spec(std::sync::Arc::new(page)),
            params: BTreeMap::new(),
            ctx: ViewContext::default(),
            viewer: Actor::Human,
        })
        .await
        .unwrap();
    assert_eq!(ints(&run, "count"), [1200]);
    assert_eq!(run.loaders["runs"].result.rows.len(), 500);
    assert_eq!(run.loaders["given"].result.rows.len(), 600);
    assert!(!run.loaders["given"].result.truncated);
}
