//! The `grep` loader: lines of the files a glob keeps, from the stream's
//! latest snapshot, read under the page's extension's `files.read` — and
//! another extension can't read its rows.

use std::collections::BTreeMap;
use std::sync::Arc;

use oxplow_db::SqlCell;
use oxplow_domain::Actor;

use super::runner::*;
use super::schema::parse_inline_page;
use super::spec::ViewContext;
use super::test_support::write;

const ROUTES: &str = "title: Functions\nloaders:\n  fns: { grep: { files: \"src/**/*.rs\", match: 'fn (?<name>\\w+)\\((?<arg>\\w+)?', max: 2 } }\n  names: { sql: \"SELECT name FROM fns\" }\nview:\n  stack:\n    - { title: Functions, viz: table, from: fns }\n    - { title: Names, viz: table, from: names }\n";

const CFG: &str = "title: Config\nloaders:\n  doc: { parse: json, file: config/app.json }\n  name: { sql: \"SELECT value FROM doc WHERE id = '/name'\" }\nview:\n  stack:\n    - { title: Doc, viz: table, from: doc }\n    - { title: Name, viz: table, from: name }\n";

async fn project() -> (tempfile::TempDir, Arc<crate::Services>) {
    let dir = tempfile::tempdir().unwrap();
    crate::test_fixtures::init_git_repo(dir.path());
    write(
        dir.path(),
        ".oxplow/extensions/codex/extension.yaml",
        "manifest: 2\nname: codex\nintent:\n  purpose: test\npermissions: [files.read]\n",
    );
    write(
        dir.path(),
        ".oxplow/extensions/codex/pages/fns.yaml",
        ROUTES,
    );
    write(
        dir.path(),
        ".oxplow/extensions/codex/pages/mine.yaml",
        "title: Mine\nloaders:\n  got: { page: codex/fns, loader: names }\n  again: { sql: \"SELECT name FROM got\" }\nview:\n  stack:\n    - { title: Got, viz: table, from: got }\n    - { title: Again, viz: table, from: again }\n",
    );
    write(dir.path(), ".oxplow/extensions/codex/pages/cfg.yaml", CFG);
    write(
        dir.path(),
        ".oxplow/extensions/other/extension.yaml",
        "manifest: 2\nname: other\nintent:\n  purpose: test\n",
    );
    write(
        dir.path(),
        ".oxplow/extensions/other/pages/shows.yaml",
        "title: Shows\nview: { id: theirs, embed: { page: codex/fns } }\n",
    );
    let svc = crate::Services::in_memory(dir.path()).await.unwrap();
    let problems = crate::test_fixtures::activate_with_problems(&svc).await;
    assert!(problems.is_empty(), "{problems:?}");
    (dir, svc)
}

/// Take a snapshot of the primary stream holding `files` (path, text).
async fn snapshot(svc: &crate::Services, files: &[(&str, &str)]) {
    use oxplow_db::{FileSnapshot, SnapshotStorage, TakeRecord};
    let stream = svc.streams.ensure_primary().await.unwrap().id;
    let rows = files
        .iter()
        .map(|(path, body)| FileSnapshot {
            id: 0,
            stream_id: stream,
            path: path.to_string(),
            blob_hash: Some(svc.blobs.write(body.as_bytes()).unwrap()),
            size_bytes: body.len() as i64,
            captured_at: oxplow_domain::Timestamp::now(),
            storage: SnapshotStorage::Oxplow,
            snapshot_id: None,
            mtime_ms: Some(1),
            content_hash: None,
        })
        .collect();
    svc.snapshot_store
        .record_take(TakeRecord {
            stream_id: stream,
            rows,
            trigger: oxplow_domain::snapshot::SnapshotTrigger::Manual,
            thread_id: None,
            turn_id: None,
            branch: None,
            revision: None,
            elapsed_ms: 1,
            budget_ms: None,
            source: "test".into(),
            provider: None,
            contents: false,
            handle: None,
            changed_at: Default::default(),
            git_oids: Default::default(),
        })
        .await
        .unwrap();
}

async fn run(runner: &PageRunner<'_>, target: RunTarget) -> PageRun {
    runner
        .run(RunRequest {
            target,
            params: BTreeMap::new(),
            ctx: ViewContext::default(),
            viewer: Actor::Human,
        })
        .await
        .unwrap()
}

fn texts(run: &PageRun, loader: &str, column: &str) -> Vec<String> {
    let l = &run.loaders[loader];
    assert_eq!(l.error, None, "{loader}");
    let column = l
        .result
        .columns
        .iter()
        .position(|c| c == column)
        .unwrap_or_else(|| panic!("{loader} has no column {column}: {:?}", l.result.columns));
    l.result
        .rows
        .iter()
        .map(|r| match &r[column] {
            SqlCell::Text(t) => t.clone(),
            SqlCell::Null(()) => "-".into(),
            other => format!("{other:?}"),
        })
        .collect()
}

const FILES: &[(&str, &str)] = &[
    ("src/b.rs", "fn beta() {}\n  pub fn gamma(x: u8) {}\n"),
    ("src/a.rs", "// none\npub fn alpha() {}\n"),
    ("docs/c.rs", "fn delta() {}\n"),
];

#[tokio::test]
async fn a_grep_loader_reads_the_files_its_glob_keeps_in_the_latest_snapshot() {
    let (_dir, svc) = project().await;
    let runner = PageRunner::of(&svc);
    // Nothing captured yet: no rows, the columns it will have.
    let empty = run(&runner, RunTarget::Page("codex/fns".into())).await;
    assert_eq!(
        empty.loaders["fns"].result.columns,
        [
            "path",
            "line",
            "end_line",
            "text",
            "symbol",
            "symbol_name",
            "name",
            "arg"
        ]
    );
    assert!(empty.loaders["fns"].result.rows.is_empty());
    snapshot(&svc, FILES).await;
    let r = run(&runner, RunTarget::Page("codex/fns".into())).await;
    let fns = &r.loaders["fns"];
    assert_eq!(
        texts(&r, "fns", "path"),
        ["src/a.rs", "src/b.rs"],
        "max 2, path order"
    );
    assert_eq!(fns.result.rows[0][1], SqlCell::Int(2));
    assert_eq!(
        texts(&r, "fns", "text"),
        ["pub fn alpha() {}", "fn beta() {}"]
    );
    assert_eq!(texts(&r, "fns", "name"), ["alpha", "beta"]);
    assert_eq!(texts(&r, "fns", "arg"), ["-", "-"]);
    assert!(fns.result.truncated, "a third line matched");
    assert!(fns.reads_files);
    assert!(fns
        .result
        .reads
        .datasets
        .contains(&"v_snapshot_file".to_string()));
    // A loader that reads it reads files too.
    assert_eq!(texts(&r, "names", "name"), ["alpha", "beta"]);
    assert!(r.loaders["names"].reads_files);
}

/// A file over the size cap is left out of the search, however many lines match.
#[tokio::test]
async fn a_grep_leaves_out_a_file_over_the_size_cap() {
    let (_dir, svc) = project().await;
    let huge = "fn zeta() {}\n".repeat(super::grep::MAX_FILE_BYTES as usize / 13 + 1);
    assert!(huge.len() as u64 > super::grep::MAX_FILE_BYTES);
    snapshot(
        &svc,
        &[("src/a.rs", "fn alpha() {}\n"), ("src/huge.rs", &huge)],
    )
    .await;
    let runner = PageRunner::of(&svc);
    let r = run(&runner, RunTarget::Page("codex/fns".into())).await;
    assert_eq!(texts(&r, "fns", "name"), ["alpha"]);
    assert!(!r.loaders["fns"].result.truncated);
    // The result says which file was left out, not only the log.
    assert_eq!(
        r.loaders["fns"].result.notes,
        ["src/huge.rs is over 2 MiB: not searched"]
    );
}

const BORROW: &str = "title: Borrow\nloaders:\n  got: { page: codex/fns, loader: names }\nview: { viz: table, from: got }\n";

/// Decided: another extension can't read the rows of a loader that read
/// files under this one's grant, but may embed the page; its own pages and
/// an inline page (the viewer's) may read them. Such a page doesn't load
/// (`check_cross_refs`); a draft of one is refused as it runs.
#[tokio::test]
async fn another_extension_cant_read_grep_rows_but_may_embed_the_page() {
    let (_dir, svc) = project().await;
    snapshot(&svc, FILES).await;
    let runner = PageRunner::of(&svc);
    let mine = run(&runner, RunTarget::Page("codex/mine".into())).await;
    assert_eq!(texts(&mine, "got", "name"), ["alpha", "beta"]);
    assert!(mine.loaders["got"].reads_files);

    let mut drafting = PageRunner::of(&svc);
    drafting.draft = Some(Draft {
        extension: "other".into(),
        checkout: _dir.path().to_path_buf(),
        pages: vec![super::schema::parse_page(
            "other",
            "other",
            "borrow",
            "pages/borrow.yaml",
            BORROW,
            super::schema::PageKind::Page,
        )
        .unwrap()],
        grant: Default::default(),
        broken: Vec::new(),
    });
    let borrow = run(&drafting, RunTarget::Page("other/borrow".into())).await;
    let why = borrow.loaders["got"].error.clone().expect("refused");
    assert!(
        why.contains("codex/fns#names") && why.contains("files.read") && why.contains("embed"),
        "{why}"
    );
    assert!(borrow.loaders["got"].result.rows.is_empty());

    let shows = run(&runner, RunTarget::Page("other/shows".into())).await;
    let embed = shows.tree.embed.as_ref().expect("the embed ran");
    assert_eq!(texts(embed, "fns", "name"), ["alpha", "beta"]);

    let inline = parse_inline_page(
        "title: T\nloaders:\n  got: { page: codex/fns, loader: names }\n  own: { grep: { files: \"docs/*.rs\", match: 'fn (?<n>\\w+)' } }\nview:\n  stack:\n    - { title: Got, viz: table, from: got }\n    - { title: Own, viz: table, from: own }\n",
    )
    .unwrap();
    let r = run(&runner, RunTarget::Spec(Arc::new(inline))).await;
    assert_eq!(texts(&r, "got", "name"), ["alpha", "beta"]);
    assert_eq!(texts(&r, "own", "n"), ["delta"]);
}

/// A draft runs under its source's `permissions:`: one without
/// `files.read` is told to add it.
#[tokio::test]
async fn an_extension_page_without_files_read_is_refused() {
    let (dir, svc) = project().await;
    snapshot(&svc, FILES).await;
    let page = super::schema::parse_page(
        "codex",
        "codex",
        "fns",
        "pages/fns.yaml",
        ROUTES,
        super::schema::PageKind::Page,
    )
    .unwrap();
    let mut runner = PageRunner::of(&svc);
    runner.draft = Some(Draft {
        extension: "codex".into(),
        checkout: dir.path().to_path_buf(),
        pages: vec![page],
        grant: Default::default(),
        broken: Vec::new(),
    });
    let r = run(&runner, RunTarget::Page("codex/fns".into())).await;
    let why = r.loaders["fns"].error.clone().expect("refused");
    assert!(
        why.contains("codex") && why.contains("files.read") && why.contains("permissions"),
        "{why}"
    );
}

/// What a loader reads through a `page` loader is file rows too, however
/// it gets there: another extension can't read a `sql` loader of codex's
/// that selects from a borrowed grep (here `mine#again`), and a run that
/// reads the same loader from two extensions doesn't share the answer.
#[tokio::test]
async fn file_rows_stay_file_rows_through_page_loaders_and_the_memo() {
    let (dir, svc) = project().await;
    snapshot(&svc, FILES).await;
    let draft = |slug: &str, text: &str| {
        super::schema::parse_page(
            "other",
            "other",
            slug,
            &format!("pages/{slug}.yaml"),
            text,
            super::schema::PageKind::Page,
        )
        .unwrap()
    };
    let mut runner = PageRunner::of(&svc);
    runner.draft = Some(Draft {
        extension: "other".into(),
        checkout: dir.path().to_path_buf(),
        pages: vec![
            draft(
                "chained",
                "title: C\nloaders:\n  got: { page: codex/mine, loader: again }\nview: { viz: table, from: got }\n",
            ),
            draft("borrow", BORROW),
        ],
        grant: Default::default(),
        broken: Vec::new(),
    });
    let mine = run(&runner, RunTarget::Page("codex/mine".into())).await;
    assert_eq!(texts(&mine, "again", "name"), ["alpha", "beta"]);
    assert!(
        mine.loaders["again"].reads_files,
        "reads `got`, a borrowed grep"
    );
    let chained = run(&runner, RunTarget::Page("other/chained".into())).await;
    let why = chained.loaders["got"].error.clone().expect("refused");
    assert!(why.contains("codex/mine#again"), "{why}");

    // codex's page reads `codex/fns#names` and embeds other's page, which
    // reads the same loader: codex gets the rows, other a refusal.
    let host = super::schema::parse_page(
        "codex",
        "codex",
        "host",
        "pages/host.yaml",
        "title: H\nloaders:\n  got: { page: codex/fns, loader: names }\nview:\n  stack:\n    - { title: Got, viz: table, from: got }\n    - { id: theirs, embed: { page: other/borrow } }\n",
        super::schema::PageKind::Page,
    )
    .unwrap();
    let r = run(&runner, RunTarget::Spec(Arc::new(host))).await;
    assert_eq!(texts(&r, "got", "name"), ["alpha", "beta"]);
    let theirs = r.tree.children[1].embed.as_ref().expect("the embed ran");
    assert!(
        theirs.loaders["got"].error.is_some(),
        "the embed got codex's rows from the memo"
    );
}

/// A list another extension's page reads as its options is refused as it
/// runs, not only when it loads.
#[tokio::test]
async fn another_extensions_options_from_a_grep_are_refused_as_they_run() {
    let (_dir, svc) = project().await;
    snapshot(&svc, FILES).await;
    let ctx = ViewContext::default();
    let own = super::options::source_rows(
        &svc,
        "codex/fns#names",
        &BTreeMap::new(),
        &ctx,
        &Actor::Human,
        Some("codex"),
    )
    .await
    .unwrap();
    assert_eq!(own.rows.len(), 2);
    let e = super::options::source_rows(
        &svc,
        "codex/fns#names",
        &BTreeMap::new(),
        &ctx,
        &Actor::Human,
        Some("other"),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        e.contains("codex/fns#names") && e.contains("files.read"),
        "{e}"
    );
}

/// `*` stays in a folder; `**` crosses them.
#[tokio::test]
async fn a_star_stays_in_its_folder() {
    let (_dir, svc) = project().await;
    let mut files = FILES.to_vec();
    files.push(("src/sub/d.rs", "fn deep() {}\n"));
    snapshot(&svc, &files).await;
    let page = |glob: &str| {
        parse_inline_page(&format!(
            "title: T\nloaders:\n  hits: {{ grep: {{ files: \"{glob}\", match: 'fn (?<n>\\w+)' }} }}\nview: {{ viz: table, from: hits }}\n"
        ))
        .unwrap()
    };
    let runner = PageRunner::of(&svc);
    let flat = run(&runner, RunTarget::Spec(Arc::new(page("src/*.rs")))).await;
    assert_eq!(texts(&flat, "hits", "n"), ["alpha", "beta", "gamma"]);
    let deep = run(&runner, RunTarget::Spec(Arc::new(page("src/**/*.rs")))).await;
    assert_eq!(
        texts(&deep, "hits", "n"),
        ["alpha", "beta", "gamma", "deep"]
    );
}

#[test]
fn a_globs_prefix_is_the_text_before_its_first_wildcard() {
    use super::schema::glob_prefix;
    assert_eq!(glob_prefix("src/**/api/*.clj"), "src/");
    assert_eq!(glob_prefix("src/ap*.rs"), "src/ap");
    assert_eq!(glob_prefix("a.rs"), "a.rs");
    assert_eq!(glob_prefix("**/x"), "");
    assert_eq!(glob_prefix("src/{a,b}/x"), "src/");
    assert_eq!(glob_prefix("src/[ab]/x"), "src/");
    assert_eq!(glob_prefix("src/a?/x"), "src/a");
    assert_eq!(glob_prefix("src/a\\*/x"), "src/a");
}

/// The grep reads the captured files only at the paths its glob keeps, so a
/// capture that changed others leaves an open page alone.
#[tokio::test]
async fn a_grep_reads_the_captured_files_at_its_glob() {
    let (_dir, svc) = project().await;
    snapshot(&svc, FILES).await;
    let runner = PageRunner::of(&svc);
    let r = run(&runner, RunTarget::Page("codex/fns".into())).await;
    let reads = &r.loaders["fns"].result.reads;
    assert_eq!(reads.datasets, ["v_snapshot_file", "v_symbol"]);
    let keyed: Vec<(&str, &str, &[String])> = reads
        .keyed
        .iter()
        .map(|k| (k.dataset.as_str(), k.column.as_str(), k.globs.as_slice()))
        .collect();
    let glob = ["src/**/*.rs".to_string()];
    assert_eq!(
        keyed,
        [
            ("v_snapshot_file", "path", &glob[..]),
            ("v_symbol", "path", &glob[..])
        ]
    );
}

fn ints(run: &PageRun, loader: &str, column: &str) -> Vec<i64> {
    let l = &run.loaders[loader];
    let i = l.result.columns.iter().position(|c| c == column).unwrap();
    l.result
        .rows
        .iter()
        .map(|r| match &r[i] {
            SqlCell::Int(n) => *n,
            other => panic!("{other:?}"),
        })
        .collect()
}

const ROUTES_TS: &str = "export const routes = [\n  {\n    kind: \"get\",\n    path: \"/a\",\n  },\n  { kind: \"post\", path: \"/b\" },\n];\n";

/// `multiline: true` matches the pattern over the whole file: a row per
/// match, from the line it starts on to the line it ends on, its text the
/// lines it spans with each run of white space as one space.
#[tokio::test]
async fn a_multiline_grep_matches_a_block_across_lines() {
    let (_dir, svc) = project().await;
    snapshot(&svc, &[("src/routes.ts", ROUTES_TS)]).await;
    let runner = PageRunner::of(&svc);
    let page = parse_inline_page(
        "title: T\nloaders:\n  routes: { grep: { files: \"src/*.ts\", multiline: true, match: '\\{\\s*kind: \"(?<kind>\\w+)\",\\s*path: \"(?<route>[^\"]+)\",?\\s*\\}' } }\nview: { viz: table, from: routes }\n",
    )
    .unwrap();
    let r = run(&runner, RunTarget::Spec(Arc::new(page))).await;
    assert_eq!(texts(&r, "routes", "kind"), ["get", "post"]);
    assert_eq!(texts(&r, "routes", "route"), ["/a", "/b"]);
    assert_eq!(ints(&r, "routes", "line"), [2, 6]);
    assert_eq!(ints(&r, "routes", "end_line"), [5, 6]);
    assert_eq!(
        texts(&r, "routes", "text"),
        [
            "{ kind: \"get\", path: \"/a\", },",
            "{ kind: \"post\", path: \"/b\" },"
        ]
    );
}

/// Without `multiline`, a pattern still sees one line: a block across lines
/// doesn't match, and each row's `end_line` is its `line`.
#[tokio::test]
async fn a_line_grep_ends_on_its_line() {
    let (_dir, svc) = project().await;
    snapshot(&svc, &[("src/routes.ts", ROUTES_TS)]).await;
    let runner = PageRunner::of(&svc);
    let page = parse_inline_page(
        "title: T\nloaders:\n  routes: { grep: { files: \"src/*.ts\", match: 'kind: \"(?<kind>\\w+)\",\\s*path' } }\nview: { viz: table, from: routes }\n",
    )
    .unwrap();
    let r = run(&runner, RunTarget::Spec(Arc::new(page))).await;
    assert_eq!(texts(&r, "routes", "kind"), ["post"]);
    assert_eq!(ints(&r, "routes", "line"), [6]);
    assert_eq!(ints(&r, "routes", "end_line"), [6]);
}

/// Each row names the narrowest definition its first line is in
/// (`v_symbol`, in the reader's stream), NULL outside any, and the page runs
/// again when the symbols change.
#[tokio::test]
async fn a_grep_row_names_the_symbol_it_is_in() {
    let dir = tempfile::tempdir().unwrap();
    crate::test_fixtures::init_git_repo(dir.path());
    crate::test_fixtures::enable_language_packs(dir.path());
    let svc = crate::Services::in_memory(dir.path()).await.unwrap();
    crate::test_fixtures::activate(&svc).await;
    snapshot(
        &svc,
        &[(
            "src/a.ts",
            "// TODO top\nexport function outer() {\n  const f = () => {\n    return 1; // TODO inner\n  };\n  // TODO middle\n}\n",
        )],
    )
    .await;
    crate::symbol_collector::backfill(&svc).await.unwrap();
    let runner = PageRunner::of(&svc);
    let page = parse_inline_page(
        "title: T\nloaders:\n  todos: { grep: { files: \"src/*.ts\", match: 'TODO (?<what>\\w+)' } }\nview: { viz: table, from: todos }\n",
    )
    .unwrap();
    let r = run(&runner, RunTarget::Spec(Arc::new(page))).await;
    assert_eq!(texts(&r, "todos", "what"), ["top", "inner", "middle"]);
    assert_eq!(texts(&r, "todos", "symbol_name"), ["-", "f", "outer"]);
    let symbols = texts(&r, "todos", "symbol");
    assert_eq!(symbols[0], "-");
    assert!(
        symbols[1].starts_with("oxplow:oxplow/symbol?path=src/a.ts&symbol=outer::f"),
        "{symbols:?}"
    );
    assert!(r.loaders["todos"]
        .result
        .reads
        .datasets
        .contains(&"v_symbol".to_string()));
}

/// However many definitions the files hold, each hit has its own.
#[tokio::test]
async fn a_grep_row_names_its_symbol_among_many() {
    let dir = tempfile::tempdir().unwrap();
    crate::test_fixtures::init_git_repo(dir.path());
    crate::test_fixtures::enable_language_packs(dir.path());
    let svc = crate::Services::in_memory(dir.path()).await.unwrap();
    crate::test_fixtures::activate(&svc).await;
    let file = |prefix: &str| {
        let many = (0..400).map(|i| format!("export function {prefix}{i}() {{}}\n"));
        many.collect::<String>() + &format!("export function {prefix}Last() {{ // TODO here\n}}\n")
    };
    snapshot(&svc, &[("src/a.ts", &file("a")), ("src/b.ts", &file("b"))]).await;
    crate::symbol_collector::backfill(&svc).await.unwrap();
    let page = parse_inline_page(
        "title: T\nloaders:\n  todos: { grep: { files: \"src/*.ts\", match: 'TODO' } }\nview: { viz: table, from: todos }\n",
    )
    .unwrap();
    let r = run(&PageRunner::of(&svc), RunTarget::Spec(Arc::new(page))).await;
    assert_eq!(texts(&r, "todos", "symbol_name"), ["aLast", "bLast"]);
}

const CONFIG: &[(&str, &str)] = &[(
    "config/app.json",
    "{\"name\": \"oxplow\", \"rules\": [1, 2]}",
)];

/// `parse … file:` reads the file from the stream's latest snapshot: no
/// rows before the first capture, an error when the capture lacks the
/// file, and it reads files like a grep does (`reads_files`, keyed on the path).
#[tokio::test]
async fn a_parse_loader_reads_a_file_of_the_latest_snapshot() {
    let (_dir, svc) = project().await;
    let runner = PageRunner::of(&svc);
    let none = run(&runner, RunTarget::Page("codex/cfg".into())).await;
    assert!(
        none.loaders["doc"].result.rows.is_empty(),
        "nothing captured"
    );
    snapshot(&svc, FILES).await;
    let missing = run(&runner, RunTarget::Page("codex/cfg".into())).await;
    let why = missing.loaders["doc"].error.clone().expect("no such file");
    assert!(why.contains("config/app.json"), "{why}");
    snapshot(&svc, &[FILES, CONFIG].concat()).await;
    let r = run(&runner, RunTarget::Page("codex/cfg".into())).await;
    assert_eq!(texts(&r, "name", "value"), ["oxplow"]);
    let doc = &r.loaders["doc"];
    assert!(doc.reads_files);
    assert_eq!(doc.result.rows.len(), 4, "name, rules and its two items");
    assert_eq!(
        doc.result.reads.keyed[0].keys,
        ["config/app.json"],
        "a capture that changes the file runs it again"
    );
    assert!(r.loaders["name"].reads_files);
}

/// The same refusals as a grep: another extension can't read the rows,
/// an inline page may, and an extension page needs `files.read`.
#[tokio::test]
async fn a_parse_file_loader_has_a_greps_refusals() {
    let (dir, svc) = project().await;
    snapshot(&svc, &[FILES, CONFIG].concat()).await;
    let draft = |extension: &str, slug: &str, text: &str, grant| Draft {
        extension: extension.into(),
        checkout: dir.path().to_path_buf(),
        pages: vec![super::schema::parse_page(
            extension,
            extension,
            slug,
            &format!("pages/{slug}.yaml"),
            text,
            super::schema::PageKind::Page,
        )
        .unwrap()],
        grant,
        broken: Vec::new(),
    };
    let mut runner = PageRunner::of(&svc);
    runner.draft = Some(draft(
        "other",
        "borrow",
        "title: B\nloaders:\n  got: { page: codex/cfg, loader: name }\nview: { viz: table, from: got }\n",
        Default::default(),
    ));
    let borrow = run(&runner, RunTarget::Page("other/borrow".into())).await;
    let why = borrow.loaders["got"].error.clone().expect("refused");
    assert!(
        why.contains("codex/cfg#name") && why.contains("embed"),
        "{why}"
    );

    runner.draft = Some(draft("codex", "cfg", CFG, Default::default()));
    let bare = run(&runner, RunTarget::Page("codex/cfg".into())).await;
    let why = bare.loaders["doc"].error.clone().expect("no grant");
    assert!(
        why.contains("files.read") && why.contains("permissions"),
        "{why}"
    );

    let runner = PageRunner::of(&svc);
    let inline = parse_inline_page(
        "title: T\nloaders:\n  doc: { parse: json, file: config/app.json }\nview: { viz: table, from: doc }\n",
    )
    .unwrap();
    let r = run(&runner, RunTarget::Spec(Arc::new(inline))).await;
    assert_eq!(r.loaders["doc"].result.rows.len(), 4);
}

/// A `parse` loader has one text source, and `file` is a path inside the project.
#[test]
fn a_parse_loader_names_one_text_source_and_a_project_path() {
    let page = |loader: &str| {
        parse_inline_page(&format!(
            "title: T\nloaders:\n  doc: {{ {loader} }}\nview: {{ viz: table, from: doc }}\n"
        ))
    };
    assert!(page("parse: json, file: a.json").is_ok());
    for bad in [
        "parse: json, file: a.json, text: x",
        "parse: json, file: /etc/a.json",
        "parse: json, file: ../a.json",
        "parse: json, file: ''",
        "parse: json, file: 'src/*.json'",
    ] {
        assert!(page(bad).is_err(), "{bad}");
    }
}
