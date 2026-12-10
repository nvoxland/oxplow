//! The page file format: what parses, what it loads to, and what each
//! load-time check refuses.

use super::schema::*;
use crate::pages::spec::Viz;

fn page(text: &str) -> Result<Page, String> {
    parse_page(
        "acme",
        "acme",
        "busy",
        "extensions/acme/pages/busy.yaml",
        text,
        PageKind::Page,
    )
}

fn refused(text: &str) -> String {
    page(text).expect_err("refused")
}

/// A page's loaders are under `loaders:`; any other key is refused.
#[test]
fn a_pages_loaders_are_under_loaders_and_data_is_refused_naming_it() {
    let body = "view:\n  viz: table\n  from: q\n";
    let ok = page(&format!(
        "title: T\nloaders:\n  q: {{ rows: [{{ a: 1 }}] }}\n{body}"
    ))
    .expect("loads");
    assert_eq!(ok.loaders.len(), 1);
    let why = refused(&format!(
        "title: T\ndata:\n  q: {{ rows: [{{ a: 1 }}] }}\n{body}"
    ));
    assert!(why.contains("unknown field `data`"), "{why}");
}

/// A section may say what it holds: `description` is a sentence the page
/// shows on hover (the ⓘ after the heading) and an agent reads under it.
/// It is text, nothing else.
#[test]
fn a_section_may_carry_a_description() {
    let head = "title: T\nloaders:\n  q: { rows: [{ a: 1 }] }\n";
    let page = page(&format!(
        "{head}view:\n  stack:\n    - {{ id: facts, title: Facts, description: 'What is known.', viz: table, from: q }}\n    - {{ id: more, title: More, viz: table, from: q }}\n"
    ))
    .expect("loads");
    let kids = page.view.children();
    assert_eq!(kids[0].description.as_deref(), Some("What is known."));
    assert_eq!(kids[1].description, None);
    let why = refused(&format!(
        "{head}view:\n  stack:\n    - {{ id: facts, title: Facts, description: [a], viz: table, from: q }}\n"
    ));
    assert!(
        why.contains("`description`") && why.contains("expected a string"),
        "{why}"
    );
}

/// A section — a child of a `stack`, `grid` or `switch`, in the view or the
/// rail — needs a `title`; a missing one and `''` are refused naming the
/// node and the fix. `hide_title` is how its heading is kept off the page.
#[test]
fn a_section_needs_a_title_and_hide_title_keeps_it_unseen() {
    let head = "title: T\nloaders:\n  q: { rows: [{ a: 1 }] }\n";
    let why = refused(&format!(
        "{head}view:\n  stack:\n    - {{ id: facts, viz: table, from: q }}\n"
    ));
    assert!(why.contains("node `facts`"), "{why}");
    assert!(why.contains("needs a `title`"), "{why}");
    assert!(why.contains("hide_title: true"), "{why}");
    let why = refused(&format!(
        "{head}view:\n  stack:\n    - {{ id: facts, title: '', viz: table, from: q }}\n"
    ));
    assert!(why.contains("node `facts`"), "{why}");
    let why = refused(&format!(
        "{head}view: {{ viz: table, from: q }}\nrail:\n  stack:\n    - {{ id: side, markdown: hi }}\n"
    ));
    assert!(why.contains("node `side`"), "{why}");
    let why = refused(&format!(
        "{head}view:\n  stack:\n    - title: One\n      grid:\n        - {{ id: tile, viz: table, from: q }}\n"
    ));
    assert!(why.contains("node `tile`"), "{why}");
    // A page whose view is one node, and an embed or a slot (titled by the
    // page it shows), need none.
    page(&format!("{head}view: {{ viz: table, from: q }}\n")).expect("one node");
    page(&format!(
        "{head}view:\n  stack:\n    - {{ slot: after }}\n    - {{ embed: {{ page: acme/other }} }}\n"
    ))
    .expect("slot and embed");
    let ok = page(&format!(
        "{head}view:\n  stack:\n    - {{ id: facts, title: Facts, hide_title: true, viz: table, from: q }}\n    - {{ id: more, title: More, viz: table, from: q }}\n"
    ))
    .expect("loads");
    let by_id = |id: &str| {
        ok.nodes()
            .into_iter()
            .find(|n| n.id == id)
            .unwrap()
            .hide_title
    };
    assert!(by_id("facts"));
    assert!(!by_id("more"));
}

/// A node may be shown only while params are empty (`when: { empty: [..] }`)
/// or only while one of them is set (`not_empty`, its opposite). It names
/// the page's own params, one key, a list that isn't empty.
#[test]
fn a_node_when_names_params_that_are_empty_or_not() {
    let head = "title: T\nparams: [{ name: q, role: filter, default: '' }, { name: who, role: filter, default: '' }]\nloaders:\n  a: { rows: [{ x: 1 }] }\n";
    let ok = page(&format!(
        "{head}view:\n  stack:\n    - {{ id: all, title: All, hide_title: true, when: {{ empty: [q, who] }}, viz: table, from: a }}\n    - {{ id: found, title: Found, hide_title: true, when: {{ not_empty: [q, who] }}, viz: table, from: a }}\n"
    ))
    .expect("loads");
    let kids = ok.view.children();
    assert_eq!(
        kids[0].when,
        Some(NodeWhen::Empty(vec!["q".into(), "who".into()]))
    );
    assert_eq!(
        kids[1].when,
        Some(NodeWhen::NotEmpty(vec!["q".into(), "who".into()]))
    );
    let refuses = |when: &str, says: &str| {
        let why = refused(&format!(
            "{head}view:\n  stack:\n    - {{ id: all, title: All, when: {when}, viz: table, from: a }}\n"
        ));
        assert!(why.contains(says), "{when}: {why}");
        assert!(why.contains("node `all`"), "{when}: {why}");
    };
    refuses("{ empty: [gone] }", "`gone` isn't a param of this page");
    refuses(
        "{ set: [q] }",
        "`when` is `{ empty: [params] }` or `{ not_empty: [params] }`",
    );
    refuses(
        "{ empty: [q], not_empty: [who] }",
        "`when` is `{ empty: [params] }`",
    );
    refuses("{ empty: [] }", "names at least one param");
    refuses("q", "`when` is `{ empty: [params] }`");
}

/// A `lanes` column draws a DAG's lanes from its row's id (`key`) and the
/// column `parents` names; one needs the other. It draws the rows in the
/// order given, so it is only for a `table` that keeps that order (no
/// `group`, no `depth`).
#[test]
fn a_lanes_column_names_its_parents_on_a_table_in_order() {
    let head = "title: T\nloaders:\n  q: { rows: [{ id: a, parents: '[]' }] }\n";
    let ok = page(&format!(
        "{head}view:\n  viz: table\n  from: q\n  columns:\n    - {{ key: id, format: lanes, parents: parents }}\n"
    ))
    .expect("loads");
    let crate::pages::schema::NodeKind::Viz { config, .. } = &ok.view.kind else {
        panic!("a viz");
    };
    assert_eq!(config.columns[0].parents.as_deref(), Some("parents"));
    let refuses = |view: &str, says: &str| {
        let why = refused(&format!("{head}view:\n{view}"));
        assert!(why.contains(says), "{view}: {why}");
    };
    refuses(
        "  viz: table\n  from: q\n  columns:\n    - { key: id, format: lanes }\n",
        "column `id`: `format: lanes` needs `parents: <column>`",
    );
    refuses(
        "  viz: table\n  from: q\n  columns:\n    - { key: id, parents: parents }\n",
        "column `id`: `parents` is for a `format: lanes` column",
    );
    refuses(
        "  viz: table\n  from: q\n  group: { by: id }\n  columns:\n    - { key: id, format: lanes, parents: parents }\n",
        "`format: lanes` draws the rows in their order: not with `group` or `depth`",
    );
    refuses(
        "  viz: board\n  from: q\n  columns:\n    - { key: id, format: lanes, parents: parents }\n",
        "`format: lanes` is only for `table`, not `board`",
    );
}

/// `reveal: <column>` marks the row whose column is truthy and brings it
/// into view; it is for a `list`, `table` or `tree` (where the revealed
/// branches open too).
#[test]
fn reveal_names_a_column_on_a_list_table_or_tree() {
    let head = "title: T\nloaders:\n  q: { rows: [{ id: a, shown: 1 }] }\n";
    let ok = page(&format!(
        "{head}view: {{ viz: table, from: q, reveal: shown }}\n"
    ))
    .expect("loads");
    let crate::pages::schema::NodeKind::Viz { config, .. } = &ok.view.kind else {
        panic!("a viz");
    };
    assert_eq!(config.reveal.as_deref(), Some("shown"));
    page(&format!(
        "{head}view: {{ viz: tree, from: q, reveal: shown, tree: {{ id: id, parent: id, label: id }} }}\n"
    ))
    .expect("a tree reveals");
    let why = refused(&format!(
        "{head}view: {{ viz: board, from: q, reveal: shown }}\n"
    ));
    assert!(
        why.contains("`reveal` is only for `list`, `table` and `tree`, not `board`"),
        "{why}"
    );
}

/// A loader's SQL is read with the one SQL tokenizer: an apostrophe in a
/// comment doesn't hide the loaders and params after it, a word or
/// `:param` in a comment or a string isn't read, and a quoted identifier
/// names its loader.
#[test]
fn a_loaders_sql_is_read_with_the_one_sql_tokenizer() {
    let p = page(
        "title: T\nloaders:\n  a: { rows: [{ x: 1 }] }\n  b: { rows: [{ y: 1 }] }\n  q:\n    sql: |\n      -- the block's fields, not b or :gone\n      SELECT x FROM \"a\" /* nor b's */\n      WHERE x = :kept AND 'b :not' <> x\nview: { viz: table, from: q }\n",
    )
    .expect("loads");
    let q = p.loader("q").unwrap();
    assert_eq!(q.reads_loaders, ["a"]);
    assert_eq!(q.reads_params, ["kept"]);
}

/// Only a name in table position reads a loader: an alias, a column, a
/// qualified column or a comment that spells another loader's name doesn't
/// (and so doesn't order against it), while a real read still does.
#[test]
fn a_name_that_is_not_a_table_does_not_read_the_loader() {
    let p = page(
        "title: T\nloaders:\n  files: { rows: [{ x: 1 }] }\n  q:\n    sql: |\n      -- not files\n      SELECT x AS files, t.files, files_total FROM (SELECT 1 AS x, 2 AS files) t\nview: { viz: table, from: q }\n",
    )
    .expect("loads");
    assert_eq!(p.loader("q").unwrap().reads_loaders, Vec::<String>::new());
    // Declared before `files` it still loads: nothing is read.
    page(
        "title: T\nloaders:\n  q:\n    sql: SELECT 1 AS files\n  files: { rows: [{ x: 1 }] }\nview: { viz: table, from: q }\n",
    )
    .expect("an alias is not a read of a later loader");
    let read = page(
        "title: T\nloaders:\n  files: { rows: [{ x: 1 }] }\n  q: { sql: \"SELECT x FROM files\" }\nview: { viz: table, from: q }\n",
    )
    .expect("loads");
    assert_eq!(read.loader("q").unwrap().reads_loaders, ["files"]);
    let why = page(
        "title: T\nloaders:\n  q: { sql: \"SELECT x FROM files\" }\n  files: { rows: [{ x: 1 }] }\nview: { viz: table, from: q }\n",
    )
    .unwrap_err();
    assert!(why.contains("declared after"), "{why}");
}

/// A loader isn't named for a SQL keyword SQLite won't take as a table
/// name (`order`, not `row`): the SQL that reads it couldn't name it, and
/// a later loader's `ORDER BY` would read as reading it.
#[test]
fn a_loader_named_for_a_sql_keyword_is_refused() {
    let why = refused(
        "title: T\nloaders:\n  order: { rows: [{ a: 1 }] }\nview: { viz: table, from: order }\n",
    );
    assert!(why.contains("loader `order`"), "{why}");
    assert!(why.contains("SQL keyword"), "{why}");
    page(
        "title: T\nloaders:\n  orders: { rows: [{ a: 1 }] }\nview: { viz: table, from: orders }\n",
    )
    .expect("a name that only starts like one is fine");
}

/// A page that shows one query: one loader, one viz node bound to it.
#[test]
fn a_one_to_one_page_is_a_loader_and_a_viz_node() {
    let p = page(
        r#"
title: Problems
icon: triangle-alert
category: Code
params:
  - { name: stream_id }
  - name: severity
    role: filter
    default: all
    options: [{ value: all, label: All }, { value: error, label: Errors }]
loaders:
  problems:
    sql: SELECT path, message FROM v_diagnostic WHERE stream_id = :stream_id
view:
  viz: table
  from: problems
  columns: [{ key: path }, { key: message, label: Problem }]
  empty: No problems.
"#,
    )
    .unwrap();
    assert_eq!(p.id, "acme/busy");
    assert_eq!(p.title, "Problems");
    assert_eq!(p.loaders.len(), 1);
    assert_eq!(p.loaders[0].name, "problems");
    assert!(
        matches!(&p.loaders[0].loader, Loader::Sql { sql, .. } if sql.contains("v_diagnostic"))
    );
    let NodeKind::Viz { from, config } = &p.view.kind else {
        panic!("{:?}", p.view)
    };
    assert_eq!(from.as_deref(), Some("problems"));
    assert_eq!(config.viz, Viz::Table);
    assert_eq!(config.columns.len(), 2);
    assert_eq!(config.empty.as_deref(), Some("No problems."));
    // A viz node's id defaults to the loader it shows.
    assert_eq!(p.view.id, "problems");
    // Its params are the page's, typed.
    assert_eq!(config.params.len(), 2);
}

/// An `action_point` node names a point and binds its context like an
/// embed's params; a point id that isn't one is refused.
#[test]
fn an_action_point_node_names_a_point_and_binds_its_context() {
    let p = page(
        r#"
title: Tasks
params: [{ name: parent }]
loaders:
  a: { sql: "SELECT 1 AS n" }
view:
  stack:
    - { action_point: oxplow/task.new, context: { parent: { param: parent }, n: { from: a.n }, k: 3 } }
"#,
    )
    .unwrap();
    let NodeKind::Stack { children } = &p.view.kind else {
        panic!()
    };
    let NodeKind::ActionPoint { point, context } = &children[0].kind else {
        panic!()
    };
    assert_eq!(point, "oxplow/task.new");
    assert_eq!(
        context.get("parent"),
        Some(&ArgSource::Param {
            param: "parent".into()
        })
    );
    assert_eq!(context.len(), 3);
    assert!(page(
        "title: T\nloaders:\n  a: { sql: \"SELECT 1 AS n\" }\nview:\n  stack:\n    - { action_point: nope }\n"
    )
    .is_err());
}

/// Later loaders read earlier ones as tables; a stack holds nodes, an
/// embed and a slot; ids are unique across the tree.
#[test]
fn a_composite_page_shares_its_loaders() {
    let p = page(
        r#"
title: Commit
label: "{{param.sha|short}}"
for: oxplow/commit
default: true
params: [{ name: uri }, { name: sha }, { name: stream_id }]
loaders:
  change:
    sql: SELECT id AS change_id, base_revision FROM v_change WHERE target = :sha
    columns: [{ key: change_id }, { key: base_revision }]
  files:
    sql: SELECT f.path, c.base_revision FROM v_commit_file f, change c WHERE f.sha = :sha
view:
  stack:
    - { id: files, title: Files, viz: tree, from: files, tree: { id: path, parent: path, label: path } }
    - { embed: { page: other/review, params: { change: { from: change.change_id } } } }
    - { slot: sections }
    - { title: Notes, markdown: "Some *notes*." , id: notes }
"#,
    )
    .unwrap();
    assert_eq!(p.renders, vec!["oxplow/commit".to_string()]);
    assert!(p.default);
    // The system's `content` comes first; the author's follow.
    assert_eq!(p.loaders[0].name, "content");
    let Loader::Sql { .. } = &p.loaders[2].loader else {
        panic!()
    };
    assert_eq!(p.loaders[2].reads_loaders, vec!["change".to_string()]);
    let NodeKind::Stack { children } = &p.view.kind else {
        panic!()
    };
    assert_eq!(children.len(), 4);
    let NodeKind::Embed { page, params } = &children[1].kind else {
        panic!()
    };
    assert_eq!(page, "other/review");
    assert_eq!(
        params.get("change"),
        Some(&ArgSource::Column {
            from: "change.change_id".into()
        })
    );
    assert_eq!(children[1].id, "review");
    assert!(matches!(&children[2].kind, NodeKind::Slot { name } if name == "sections"));
    assert_eq!(children[2].id, "sections");
    assert!(matches!(&children[3].kind, NodeKind::Markdown { text } if text.contains("notes")));
}

#[test]
fn command_and_rows_loaders_and_a_component_node() {
    let p = page(
        r#"
title: PR
params: [{ name: number }]
loaders:
  checks:
    command: acme.ci.checks
    args: { pr: { param: number }, limit: 5 }
    reads: [v_acme_check]
  colors:
    rows: [{ state: failed, tone: danger }, { state: passed, tone: success }]
view:
  stack:
    - { id: timeline, title: Timeline, component: { id: pr-timeline, props: { compact: true } } }
    - { title: Colors, viz: list, from: colors }
badge: { loader: checks }
answers:
  - { question: "Which checks failed on this PR?", params: { number: 12 } }
"#,
    )
    .unwrap();
    let Loader::Command { command, args, .. } = &p.loaders[0].loader else {
        panic!()
    };
    assert_eq!(command, "acme.ci.checks");
    assert_eq!(
        args.get("pr"),
        Some(&ArgSource::Param {
            param: "number".into()
        })
    );
    assert_eq!(
        args.get("limit"),
        Some(&ArgSource::Literal(serde_json::json!(5)))
    );
    assert_eq!(p.loaders[0].reads, vec!["v_acme_check".to_string()]);
    let Loader::Rows { columns, rows } = &p.loaders[1].loader else {
        panic!()
    };
    assert_eq!(columns, &vec!["state".to_string(), "tone".to_string()]);
    assert_eq!(rows.len(), 2);
    assert_eq!(p.badge.as_ref().map(|b| b.loader.as_str()), Some("checks"));
    assert_eq!(p.answers.len(), 1);
}

#[test]
fn a_switch_shows_one_child_by_a_filter_param() {
    let p = page(
        r#"
title: Settings
params:
  - { name: area, role: filter, default: agents }
loaders:
  agents: { sql: SELECT 1 AS n }
  ai: { sql: SELECT 2 AS n }
view:
  switch:
    param: area
    children:
      - { id: agents, title: Agents, viz: number, from: agents }
      - { id: ai, title: AI, viz: number, from: ai }
"#,
    )
    .unwrap();
    let NodeKind::Switch { param, children } = &p.view.kind else {
        panic!()
    };
    assert_eq!(param, "area");
    assert_eq!(children.len(), 2);
}

// --- what is refused ---------------------------------------------------

/// What a page's load-time checks refuse, one row per case: the case, the
/// page, and what the refusal must say. A failure names the case.
#[test]
fn the_load_checks_refuse_each_case_naming_what_is_wrong() {
    let q = "title: T\nloaders:\n  a: { sql: SELECT 1 }\n";
    let cases: Vec<(&str, String, Vec<&str>)> = vec![
        (
            "a loader with a sql and rows",
            "title: T\nloaders:\n  x: { sql: SELECT 1, rows: [] }\nview: { viz: table, from: x }\n".into(),
            vec!["loader `x`", "exactly one of"],
        ),
        (
            "a loader with no kind",
            "title: T\nloaders:\n  x: {}\nview: { viz: table, from: x }\n".into(),
            vec!["exactly one of"],
        ),
        (
            "a loader named for a dataset",
            "title: T\nloaders:\n  v_commit: { sql: SELECT 1 }\nview: { viz: table, from: v_commit }\n".into(),
            vec!["`v_commit`", "dataset"],
        ),
        (
            "a loader named with a dash",
            "title: T\nloaders:\n  Bad-Name: { sql: SELECT 1 }\nview: { viz: table, from: Bad-Name }\n".into(),
            vec!["`Bad-Name`"],
        ),
        (
            "a sql loader reading a later loader",
            "title: T\nloaders:\n  a: { sql: SELECT * FROM b }\n  b: { sql: SELECT 1 AS n }\nview: { viz: table, from: a }\n".into(),
            vec!["loader `a` reads `b`", "before"],
        ),
        (
            "a command loader taking an arg from a later loader",
            "title: T\nloaders:\n  a: { command: acme.ci.x, args: { n: { from: b.n } }, reads: [v_x] }\n  b: { sql: SELECT 1 AS n }\nview: { viz: table, from: a }\n".into(),
            vec!["loader `a`", "`b`"],
        ),
        (
            "a node bound to no loader of the page",
            format!("{q}view: {{ viz: table, from: nope }}\n"),
            vec!["`nope`", "no loader"],
        ),
        (
            "a viz node with no from",
            format!("{q}view: {{ viz: table }}\n"),
            vec!["needs `from`"],
        ),
        (
            "a command loader that says neither what it reads nor what refreshes it",
            "title: T\nloaders:\n  a: { command: acme.ci.x }\nview: { viz: table, from: a }\n".into(),
            vec!["`reads`", "`refresh`"],
        ),
        (
            "an arg from a param the page doesn't declare",
            "title: T\nloaders:\n  a: { command: acme.ci.x, args: { n: { param: nope } }, reads: [v_x] }\nview: { viz: table, from: a }\n".into(),
            vec!["param `nope`"],
        ),
        (
            "two nodes with one id",
            format!("{q}view:\n  stack:\n    - {{ title: A, viz: table, from: a }}\n    - {{ title: B, viz: list, from: a }}\n"),
            vec!["node id `a`", "twice"],
        ),
        (
            "a switch on a param the page doesn't declare",
            format!("{q}view: {{ switch: {{ param: area, children: [{{ id: a, title: A, viz: table, from: a }}] }} }}\n"),
            vec!["param `area`"],
        ),
        (
            "a column selecting a param the page doesn't declare",
            "title: T\nloaders:\n  a: { sql: SELECT 1 AS n }\nview: { viz: table, from: a, columns: [{ key: n, select: nope }] }\n".into(),
            vec!["nope", "select"],
        ),
        (
            "a tree viz missing what it needs",
            format!("{q}view: {{ viz: tree, from: a }}\n"),
            vec!["tree"],
        ),
        (
            "a badge on a loader the page doesn't have",
            format!("{q}view: {{ viz: table, from: a }}\nbadge: {{ loader: nope }}\n"),
            vec!["badge", "`nope`"],
        ),
        (
            "an answer with a param the page doesn't have",
            format!("{q}view: {{ viz: table, from: a }}\nanswers: [{{ question: Why, params: {{ nope: 1 }} }}]\n"),
            vec!["answer", "`nope`"],
        ),
        (
            "a top-level key that isn't one",
            "title: T\nquery: SELECT 1\nview: { markdown: hi, id: m }\n".into(),
            vec!["query"],
        ),
        (
            "a node key that isn't one",
            "title: T\nloaders:\n  a: { sql: SELECT 1 }\nview: { viz: table, from: a, bogus: [] }\n".into(),
            vec!["bogus"],
        ),
        (
            "hidden, which is gone",
            format!("title: T\nhidden: true\n{BODY}"),
            vec![
                "`hidden` is no longer a key",
                "a page with no `category` isn't listed",
                "a part (parts/)",
            ],
        ),
        (
            "hide_empty, which is gone",
            "title: P\nloaders:\n  l: { sql: \"SELECT 1 AS n\" }\nview: { id: v, viz: list, from: l, hide_empty: true }\n".into(),
            vec!["`hide_empty` is no longer a key"],
        ),
        (
            "a sections viz with no sections block",
            "title: T\nloaders:\n  q: { rows: [{ a: 1 }] }\nview: { viz: sections, from: q }\n".into(),
            vec!["viz `sections` needs `sections: { title: <column> }`"],
        ),
        (
            "a sections viz with a block that has no title",
            "title: T\nloaders:\n  q: { rows: [{ a: 1 }] }\nview: { viz: sections, from: q, sections: { body: a } }\n".into(),
            vec!["title: <column>"],
        ),
    ];
    for (case, yaml, needles) in cases {
        let why = page(&yaml).expect_err(&format!("{case}: refused"));
        for needle in needles {
            assert!(why.contains(needle), "{case}: wanted {needle:?} in {why}");
        }
    }
    // A command loader that names its refresh is fine.
    page("title: T\nloaders:\n  a: { command: acme.ci.x, refresh: manual }\nview: { viz: table, from: a }\n")
        .unwrap();
}

/// An inline page (a markdown block's, an agent's one-off) only reads.
#[test]
fn an_inline_page_only_reads() {
    let ok = parse_inline_page(
        "title: T\nloaders:\n  a: { sql: SELECT 1 AS n }\nview: { viz: bar, from: a, chart: { x: n, y: n } }\n",
    )
    .unwrap();
    assert_eq!(ok.id, "inline");
    for (text, why) in [
        (
            "title: T\nloaders:\n  a: { command: acme.ci.x, refresh: manual }\nview: { viz: table, from: a }\n",
            "command",
        ),
        (
            "title: T\nloaders:\n  a: { sql: SELECT 1 }\nview: { viz: table, from: a }\nactions: [{ id: x, label: X, command: acme.ci.x, input: {} }]\n",
            "actions",
        ),
        (
            "title: T\nview: { id: c, component: { id: x } }\n",
            "component",
        ),
        ("title: T\nview: { slot: sections }\n", "slot"),
        (
            "title: T\nview: { viz: form, form: { command: acme.ci.x } }\n",
            "form",
        ),
    ] {
        let e = parse_inline_page(text).expect_err(why);
        assert!(e.contains(why), "{why}: {e}");
    }
    // A command loader's refusal says how to try one: a draft page file.
    let e = parse_inline_page(
        "title: T\nloaders:\n  a: { command: acme.ci.x, refresh: manual }\nview: { viz: table, from: a }\n",
    )
    .unwrap_err();
    assert!(e.contains("draft: true"), "{e}");
}

/// A temp page (an agent's shown view, a file on `oxplow:temp`) has the
/// inline rules, is `temp/<id>`, runs from its temp file, and is never a
/// resource page.
#[test]
fn a_temp_page_is_temp_slash_id_with_the_inline_rules() {
    let ok = parse_temp_page(
        &oxplow_config::layout::Layout::in_checkout("/p"),
        "ab12-cd",
        "title: T\nloaders:\n  a: { sql: SELECT 1 AS n }\nview: { viz: table, from: a }\n",
    )
    .unwrap();
    assert_eq!(ok.id, "temp/ab12-cd");
    assert_eq!(ok.slug, "ab12-cd");
    assert_eq!(ok.origin.extension, "temp");
    assert_eq!(
        ok.origin.running_uri.as_deref(),
        Some("oxplow:oxplow/file?filesystem=oxplow:temp&path=ab12-cd.yaml")
    );
    assert!(
        ok.origin.running.ends_with("ab12-cd.yaml"),
        "{}",
        ok.origin.running
    );
    for (text, why) in [
        (
            "title: T\nloaders:\n  a: { command: acme.ci.x, refresh: manual }\nview: { viz: table, from: a }\n",
            "command",
        ),
        (
            "title: T\nloaders:\n  a: { sql: SELECT 1 }\nview: { viz: table, from: a }\nactions: [{ id: x, label: X, command: acme.ci.x, input: {} }]\n",
            "actions",
        ),
        ("title: T\nview: { slot: sections }\n", "slot"),
        (
            "title: T\nfor: oxplow/file\nparams: [{ name: uri }]\nloaders:\n  q: { rows: [{ a: 1 }] }\nview: { viz: table, from: q }\n",
            "for:",
        ),
    ] {
        let e = parse_temp_page(&oxplow_config::layout::Layout::in_checkout("/p"), "x", text).expect_err(why);
        assert!(e.contains(why), "{why}: {e}");
    }
}

/// An extension's `pages/*.yaml` load as its page files; a broken one is an
/// error naming its file, and the rest still load.
#[test]
fn an_extensions_page_files_load_and_a_broken_one_names_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let ext = dir.path().join("acme");
    std::fs::create_dir_all(ext.join("pages")).unwrap();
    std::fs::write(
        ext.join("extension.yaml"),
        "manifest: 2\nname: acme\nintent:\n  purpose: test\n",
    )
    .unwrap();
    std::fs::write(
        ext.join("pages/busy.yaml"),
        "title: Busy\nloaders:\n  a: { sql: SELECT 1 AS n }\nview: { viz: table, from: a }\n",
    )
    .unwrap();
    std::fs::write(
        ext.join("pages/broken.yaml"),
        "title: Broken\nview: { viz: table }\n",
    )
    .unwrap();
    let loaded = crate::extension::extensions::load_extension_at(&ext, "acme");
    assert_eq!(
        loaded
            .page_files
            .iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>(),
        ["acme/busy"]
    );
    assert!(
        loaded.errors.iter().any(|e| {
            let e = loaded.shown(e);
            e.contains("pages/broken.yaml") && e.contains("needs `from`")
        }),
        "{:?}",
        loaded.errors
    );
}

/// A query binds an earlier loader's column (or a literal) by name, as
/// a composite's row once reached its sections.
#[test]
fn a_sql_loader_binds_named_values_from_earlier_loaders() {
    let p = page(
        "title: T\nloaders:\n  row: { sql: SELECT 'abc' AS head }\n  files:\n    sql: SELECT :head AS h\n    params: { head: { from: row.head } }\nview: { viz: table, from: files }\n",
    )
    .unwrap();
    let Loader::Sql { params, .. } = &p.loaders[1].loader else {
        panic!()
    };
    assert_eq!(
        params.get("head"),
        Some(&ArgSource::Column {
            from: "row.head".into()
        })
    );
    assert_eq!(p.loaders[1].reads_loaders, ["row"]);
    let e = refused(
        "title: T\nloaders:\n  a: { sql: SELECT :x, params: { x: { from: b.x } } }\n  b: { sql: SELECT 1 AS x }\nview: { viz: table, from: a }\n",
    );
    assert!(e.contains("loader `a`") && e.contains("`b`"), "{e}");
}

/// A loader reading a page's `_limit`/`_offset` (a date_range's
/// `_from`/`_to`) reads that param: its rows change with it, so a run
/// keys and re-runs it by the param.
#[test]
fn a_loader_reading_a_params_parts_reads_the_param() {
    let p = page(
        "title: T\nparams:\n- { name: at, type: page }\n- { name: range, type: date_range, default: all }\nloaders:\n  rows: { sql: 'SELECT 1 AS a WHERE :range_from IS NULL LIMIT :at_limit OFFSET :at_offset' }\nview: { viz: table, from: rows }\n",
    )
    .unwrap();
    let reads = &p.loaders[0].reads_params;
    assert!(reads.contains(&"at".to_string()), "{reads:?}");
    assert!(reads.contains(&"range".to_string()), "{reads:?}");
}

/// A panel's parts may be its extension's pages: the body, a badge page
/// that declares a `badge`, a stream panel's pages taking `stream_id`.
#[test]
fn a_panel_names_its_extensions_pages() {
    let dir = tempfile::tempdir().unwrap();
    let ext = dir.path().join("acme");
    std::fs::create_dir_all(ext.join("pages")).unwrap();
    std::fs::write(
        ext.join("extension.yaml"),
        "manifest: 2\nname: acme\nintent:\n  purpose: test\npanels:\n  - { id: work, title: Work, data_scope: stream, body: list, badge: count }\n  - { id: bad, title: Bad, data_scope: project, body: list, badge: list }\n",
    )
    .unwrap();
    std::fs::write(
        ext.join("pages/list.yaml"),
        "title: List\nparams: [{ name: stream_id }]\nloaders:\n  a: { sql: SELECT 1 AS n }\nview: { viz: table, from: a }\n",
    )
    .unwrap();
    std::fs::write(
        ext.join("pages/count.yaml"),
        "title: Count\nparams: [{ name: stream_id }]\nloaders:\n  c: { sql: SELECT 3 AS n }\nview: { viz: number, from: c }\nbadge: { loader: c }\n",
    )
    .unwrap();
    let loaded = crate::extension::extensions::load_extension_at(&ext, "acme");
    let work = loaded
        .panels
        .iter()
        .find(|p| p.id == "acme/work")
        .unwrap_or_else(|| panic!("{:?}", loaded.errors));
    assert_eq!(work.body, "acme/list");
    assert_eq!(work.badge.as_deref(), Some("acme/count"));
    assert!(
        loaded
            .errors
            .iter()
            .any(|e| e.message.contains("panel `bad`")
                && e.message.contains("no `badge` or `alert`")),
        "{:?}",
        loaded.errors
    );
}

/// A param a viz node's column `select:`s is the page's selection: it
/// rides in the URI's `#`, so a pick is a history entry, not a new page.
#[test]
fn a_param_a_column_selects_is_a_selection() {
    let p = page(
        r#"
title: Commits
params:
  - { name: commit }
  - { name: path }
loaders:
  commits:
    sql: SELECT sha FROM v_commit
view:
  stack:
    - id: list
      title: Commits
      viz: table
      from: commits
      columns: [{ key: sha, select: commit }]
"#,
    )
    .unwrap();
    let role = |name: &str| p.params.iter().find(|q| q.name == name).unwrap().role;
    assert_eq!(
        role("commit"),
        Some(crate::pages::spec::ParamRole::Selection)
    );
    assert_eq!(role("path"), None);
}

/// A param the page declares `role: view` stays a view param when a
/// column `select`s it: a walkthrough's `step` is shown and linked to by
/// another node's marks, and every step must not become a history entry
/// or a "Clear" chip in the rail.
#[test]
fn a_view_param_a_column_selects_stays_view() {
    let p = page(
        r#"
title: Walk
params:
  - { name: step, role: view, default: '0' }
loaders:
  steps:
    rows: [{ title: a }]
  runs:
    sql: SELECT 1 AS step
view:
  stack:
    - id: walk
      title: Walk
      viz: walkthrough
      from: steps
      walkthrough: { title: title, step: step }
    - id: runs
      title: Runs
      viz: spans
      from: runs
      spans: { start: step, label: step }
      columns: [{ key: step, select: step }]
"#,
    )
    .unwrap();
    let role = |name: &str| p.params.iter().find(|q| q.name == name).unwrap().role;
    assert_eq!(role("step"), Some(crate::pages::spec::ParamRole::View));
}

/// `role: view` is state the page or the system sets: it rides the `#`
/// like a filter.
#[test]
fn a_view_role_parses_and_rides_the_view() {
    let p = page(
        r#"
title: Shown
params:
  - { name: mode, role: view, default: a }
view: { markdown: Hi }
"#,
    )
    .unwrap();
    let role = p.params[0].role;
    assert_eq!(role, Some(crate::pages::spec::ParamRole::View));
    assert!(role.unwrap().rides_view());
    assert!(!crate::pages::spec::ParamRole::Resource.rides_view());
}

/// A node another extension's page may stand in for names a known target,
/// once per page.
#[test]
fn a_replaceable_node_names_a_known_target_once() {
    let page_with = |a: &str, b: &str| {
        format!(
            "title: T\nloaders:\n  q: {{ sql: \"SELECT 1 AS n\" }}\nview:\n  stack:\n    - {{ id: a, title: A, viz: table, from: q, replaceable: {a} }}\n    - {{ id: b, title: B, viz: table, from: q, replaceable: {b} }}\n"
        )
    };
    assert!(
        refused(&page_with("nope.thing", "task.board")).contains("isn't a replaceable component")
    );
    assert!(refused(&page_with("task.board", "task.board")).contains("placed once"));
}

/// A page's params are checked though no viz node reads them, and an
/// inline page can't open a web page.
#[test]
fn params_are_checked_on_any_page() {
    let why = refused("title: T\nparams:\n  - { name: section }\nview:\n  markdown: hi\n");
    assert!(why.contains("view key"), "{why}");
    // `node` (a link's landing node) and `expand` (the section filling the
    // tab) are the page's keys too: a param of that name would collide.
    for key in ["node", "expand"] {
        let why = refused(&format!(
            "title: T\nparams:\n  - {{ name: {key} }}\nview:\n  markdown: hi\n"
        ));
        assert!(why.contains("view key"), "{key}: {why}");
    }
}

const BODY: &str = "view: { viz: table, from: q }\nloaders:\n  q: { rows: [{ a: 1 }] }\n";

/// A page with `for:` is a resource page: the system declares its
/// `content` loader first, configured by `content:`, reading its `uri`.
#[test]
fn a_resource_page_is_handed_a_content_loader_first() {
    let p = page(&format!(
        "title: T\nfor: oxplow/file\nparams: [{{ name: uri }}]\n{BODY}"
    ))
    .unwrap();
    assert!(p.is_resource_page());
    let names: Vec<&str> = p.loaders.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["content", "q"]);
    assert_eq!(
        p.loaders[0].loader,
        Loader::Content {
            text: false,
            max_bytes: DEFAULT_CONTENT_BYTES
        }
    );
    assert_eq!(p.loaders[0].reads_params, ["uri"]);
    // "The page's row" is its first authored loader's.
    assert_eq!(p.first_loader().unwrap().name, "q");

    let p = page(
        "title: T\nfor: oxplow/file\nparams: [{ name: uri }]\ncontent: { text: true, max_bytes: 4096 }\nview: { viz: table, from: content }\n",
    )
    .unwrap();
    assert_eq!(
        p.loaders[0].loader,
        Loader::Content {
            text: true,
            max_bytes: 4096
        }
    );
    assert_eq!(p.first_loader().unwrap().name, "content");
}

/// A later loader reads `content` as a table or through `from:`.
#[test]
fn a_resource_pages_loaders_read_content() {
    let p = page(
        "title: T\nfor: oxplow/file\nparams: [{ name: uri }]\nloaders:\n  \
         a: { sql: 'SELECT path FROM content' }\n  \
         b: { sql: 'SELECT :p AS p', params: { p: { from: content.path } } }\n\
         view: { viz: table, from: a }\n",
    )
    .unwrap();
    assert_eq!(p.loaders[1].reads_loaders, ["content"]);
    assert_eq!(p.loaders[2].reads_loaders, ["content"]);
}

#[test]
fn a_resource_page_is_never_listed_so_it_takes_no_listing_keys() {
    for (key, line) in [
        ("category", "category: Work"),
        ("keywords", "keywords: a b"),
        ("badge", "badge: { loader: q }"),
    ] {
        let why = refused(&format!(
            "title: T\nfor: oxplow/file\nparams: [{{ name: uri }}]\n{line}\n{BODY}"
        ));
        assert!(why.contains(&format!("takes no `{key}`")), "{why}");
        assert!(why.contains("never listed on its own"), "{why}");
    }
    // The same keys are a standalone page's.
    page(&format!("title: T\ncategory: Work\nkeywords: a\n{BODY}")).unwrap();
}

fn of_kind(kind: PageKind, text: &str) -> Result<Page, String> {
    parse_page(
        "acme",
        "acme",
        "busy",
        &format!("extensions/acme/{}/busy.yaml", kind.folder()),
        text,
        kind,
    )
}

/// A part is drawn only inside a host page: it has no tab, no launcher
/// entry and no agent-facing identity of its own, so the keys that give a
/// page those are refused, each naming what a part is.
#[test]
fn a_part_takes_no_listing_or_tab_keys() {
    for (key, line) in [
        ("category", "category: Work"),
        ("keywords", "keywords: a b"),
        ("label", "label: '{{param.x}}'"),
        ("icon", "icon: git-branch"),
        ("for", "for: oxplow/file"),
        ("accepts", "accepts: { path: present }"),
        ("default", "default: true"),
        ("pinned", "pinned: true"),
        ("answers", "answers: [{ question: q, params: {} }]"),
        ("tool", "tool: busy"),
        ("see_also", "see_also: [{ page: other }]"),
        ("rail", "rail: { viz: table, from: q }"),
        ("refresh", "refresh: true"),
    ] {
        let why = of_kind(
            PageKind::Part,
            &format!("title: T\nparams: [{{ name: x }}]\n{line}\n{BODY}"),
        )
        .expect_err(key);
        assert!(why.contains(&format!("takes no `{key}`")), "{key}: {why}");
        assert!(why.contains("is a part"), "{key}: {why}");
    }
    // What a part keeps: a title, params, loaders, a view, actions, an
    // alert, a badge and needs.
    let part = of_kind(
        PageKind::Part,
        &format!(
            "title: T\nneeds: [vcs]\nbadge: {{ loader: q }}\nalert: {{ min_rows: 1 }}\nactions: [{{ id: go, label: Go, command: oxplow.x.y }}]\n{BODY}"
        ),
    )
    .expect("a part loads");
    assert_eq!(part.kind, PageKind::Part);
    assert_eq!(part.file(), "parts/busy.yaml");
}

/// A query is rows only: its loaders and params, no view and nothing a
/// person looks at. Its default loader is the last one declared, and the
/// loaded page carries a synthesized table over it so the runner, the text
/// rendering and the fixtures need no case of their own.
#[test]
fn a_query_is_rows_only_and_has_no_view() {
    let why = of_kind(PageKind::Query, &format!("title: T\n{BODY}")).expect_err("a view");
    assert!(why.contains("a query has no `view:`"), "{why}");
    let why = of_kind(PageKind::Query, "title: T\n").expect_err("no loaders");
    assert!(why.contains("a query needs `loaders:`"), "{why}");
    for (key, line) in [
        (
            "actions",
            "actions: [{ id: go, label: Go, command: oxplow.x.y }]",
        ),
        ("badge", "badge: { loader: q }"),
        ("alert", "alert: { min_rows: 1 }"),
        ("category", "category: Work"),
        ("answers", "answers: [{ question: q, params: {} }]"),
    ] {
        let why = of_kind(
            PageKind::Query,
            &format!("title: T\n{line}\nloaders:\n  q: {{ rows: [{{ a: 1 }}] }}\n"),
        )
        .expect_err(key);
        assert!(why.contains(&format!("takes no `{key}`")), "{key}: {why}");
        assert!(why.contains("is a query"), "{key}: {why}");
    }
    let query = of_kind(
        PageKind::Query,
        "title: T\ntool: busy\nneeds: [vcs]\nparams: [{ name: x }]\nloaders:\n  first: { rows: [{ a: 1 }] }\n  last: { sql: 'SELECT a AS value, a AS label FROM first WHERE :x IS NULL' }\n",
    )
    .expect("a query loads");
    assert_eq!(query.kind, PageKind::Query);
    assert_eq!(query.file(), "queries/busy.yaml");
    assert_eq!(
        query.default_loader().map(|l| l.name.as_str()),
        Some("last")
    );
    assert_eq!(query.first_loader().map(|l| l.name.as_str()), Some("first"));
    assert_eq!(query.tool.as_deref(), Some("acme_busy"));
    match &query.view.kind {
        NodeKind::Viz { config, from, .. } => {
            assert_eq!(config.viz, Viz::Table);
            assert_eq!(from.as_deref(), Some("last"));
        }
        other => panic!("a query's view is a table over its last loader: {other:?}"),
    }
    // A page's default loader is its first.
    let page = page(
        "title: T\nview: { viz: table, from: a }\nloaders:\n  a: { rows: [{ a: 1 }] }\n  b: { rows: [{ b: 1 }] }\n",
    )
    .unwrap();
    assert_eq!(page.kind, PageKind::Page);
    assert_eq!(page.file(), "pages/busy.yaml");
    assert_eq!(page.default_loader().map(|l| l.name.as_str()), Some("a"));
}

/// A page and a part show something, so each needs a `view:`.
#[test]
fn a_page_and_a_part_need_a_view() {
    for kind in [PageKind::Page, PageKind::Part] {
        let why =
            of_kind(kind, "title: T\nloaders:\n  q: { rows: [{ a: 1 }] }\n").expect_err("view");
        assert!(why.contains("needs a `view:`"), "{kind:?}: {why}");
    }
}

#[test]
fn a_resource_page_declares_the_uri_it_is_given() {
    let why = refused(&format!("title: T\nfor: oxplow/file\n{BODY}"));
    assert!(why.contains("declare `params: [{ name: uri }]`"), "{why}");
    let why = refused(&format!(
        "title: T\nfor: oxplow/file\nparams: [{{ name: path }}]\n{BODY}"
    ));
    assert!(why.contains("declare `params: [{ name: uri }]`"), "{why}");
}

#[test]
fn content_is_the_systems_name() {
    let why = refused(
        "title: T\nfor: oxplow/file\nparams: [{ name: uri }]\nview: { viz: table, from: content }\nloaders:\n  content: { rows: [{ a: 1 }] }\n",
    );
    assert!(
        why.contains("loader `content`") && why.contains("name it something else"),
        "{why}"
    );
    let why = refused(&format!("title: T\nparams: [{{ name: content }}]\n{BODY}"));
    assert!(why.contains("param `content`"), "{why}");
    let why = refused(&format!(
        "title: T\nfor: oxplow/file\nparams: [{{ name: uri }}, {{ name: content }}]\n{BODY}"
    ));
    assert!(why.contains("param `content`"), "{why}");
}

#[test]
fn a_standalone_page_has_no_content() {
    let why = refused("title: T\ncontent: { text: true }\nview: { viz: table, from: q }\nloaders:\n  q: { rows: [{ a: 1 }] }\n");
    assert!(why.contains("this page has no `for:`"), "{why}");
    let why = refused("title: T\nloaders:\n  q: { sql: 'SELECT * FROM content' }\nview: { viz: table, from: q }\n");
    assert!(why.contains("a page with no `for:` has none"), "{why}");
    let why = refused(
        "title: T\nloaders:\n  q: { sql: 'SELECT 1 AS a' }\n  r: { sql: 'SELECT :a AS a', params: { a: { from: content.path } } }\nview: { viz: table, from: q }\n",
    );
    assert!(why.contains("a page with no `for:` has none"), "{why}");
    // A column that happens to be called `content` is not the loader.
    page("title: T\nloaders:\n  q: { sql: 'SELECT content FROM v_thing' }\nview: { viz: table, from: q }\n").unwrap();
}

#[test]
fn content_asks_for_a_sane_size() {
    for bad in ["0", "4194305"] {
        let why = refused(&format!(
            "title: T\nfor: oxplow/file\nparams: [{{ name: uri }}]\ncontent: {{ max_bytes: {bad} }}\n{BODY}"
        ));
        assert!(why.contains("must be between 1 and"), "{why}");
    }
    page(&format!(
        "title: T\nfor: oxplow/file\nparams: [{{ name: uri }}]\ncontent: {{ text: true, max_bytes: 4194304 }}\n{BODY}"
    ))
    .unwrap();
}

#[test]
fn a_tab_says_its_label_filled_from_params_and_its_row() {
    use super::label::tab_label;
    use oxplow_db::SqlCell;
    use std::collections::BTreeMap;
    let p = page(&format!(
        "title: Thing\nlabel: '{{{{param.path|basename}}}} {{{{row.n}}}}'\nparams: [{{ name: path }}]\n{BODY}"
    ))
    .unwrap();
    let params = BTreeMap::from([("path".to_string(), SqlCell::Text("src/a/b.rs".into()))]);
    let row = BTreeMap::from([("n".to_string(), SqlCell::Int(3))]);
    assert_eq!(tab_label(&p, &params, Some(&row)), "b.rs 3");
    // It names the row before there is one: the title.
    assert_eq!(tab_label(&p, &params, None), "Thing");
    let p = page(&format!(
        "title: Thing\nlabel: '{{{{param.sha|short}}}}'\nparams: [{{ name: sha }}]\n{BODY}"
    ))
    .unwrap();
    let params = BTreeMap::from([("sha".to_string(), SqlCell::Text("abcdef0123".into()))]);
    assert_eq!(tab_label(&p, &params, None), "abcdef0");
    assert_eq!(tab_label(&p, &BTreeMap::new(), None), "Thing");
    let p = page(&format!(
        "title: Web\nlabel: '{{{{param.u|url}}}}'\nparams: [{{ name: u }}]\n{BODY}"
    ))
    .unwrap();
    let params = BTreeMap::from([(
        "u".to_string(),
        SqlCell::Text("https://example.com/a/b".into()),
    )]);
    assert_eq!(tab_label(&p, &params, None), "example.com/a/b");
}

/// `accepts: { content: <loader> }` names one of the page's own loaders;
/// the page is offered only when that loader has a row. It is a key of
/// `accepts` that is not a URI param, so it is kept apart.
#[test]
fn accepts_content_names_a_loader_of_the_page() {
    let p = page(
        "title: T\nfor: oxplow/file\nparams: [{ name: uri }]\naccepts: { path: '^[a-z]+\\.yaml$', content: yes }\n\
         loaders:\n  yes: { sql: \"SELECT 1 AS n FROM content\" }\nview: { viz: table, from: yes }\n",
    )
    .unwrap();
    assert_eq!(p.accepts_content.as_deref(), Some("yes"));
    // The other `accepts` keys stay URI params.
    assert_eq!(p.accepts.keys().collect::<Vec<_>>(), ["path"]);
    // The system's own loader is one of the page's.
    let p = page(&format!(
        "title: T\nfor: oxplow/file\nparams: [{{ name: uri }}]\naccepts: {{ content: content }}\n{BODY}"
    ))
    .unwrap();
    assert_eq!(p.accepts_content.as_deref(), Some("content"));
}

#[test]
fn accepts_content_refuses_what_cannot_be_asked_cheaply() {
    let with = |accepts: &str, loaders: &str| {
        format!(
            "title: T\nfor: oxplow/file\nparams: [{{ name: uri }}]\naccepts: {{ {accepts} }}\nloaders:\n{loaders}view: {{ viz: table, from: content }}\n"
        )
    };
    let why = refused(&with("content: nope", "  a: { rows: [{ n: 1 }] }\n"));
    assert!(
        why.contains("`accepts: content: nope`") && why.contains("isn't a loader"),
        "{why}"
    );
    let why = refused(&with(
        "content: borrowed",
        "  borrowed: { page: acme/other, loader: q }\n",
    ));
    assert!(why.contains("`page` loader"), "{why}");
    // The chain it reads is checked too.
    let why = refused(&with(
        "content: after",
        "  borrowed: { page: acme/other, loader: q }\n  after: { sql: \"SELECT * FROM borrowed\" }\n",
    ));
    assert!(
        why.contains("`page` loader") && why.contains("borrowed"),
        "{why}"
    );
    // A standalone page has no resource to look at.
    let why = refused(
        "title: T\naccepts: { content: q }\nloaders:\n  q: { rows: [{ n: 1 }] }\nview: { viz: table, from: q }\n",
    );
    assert!(
        why.contains("accepts: content") && why.contains("for:"),
        "{why}"
    );
}

/// A loader's dependency chain: itself and everything it reads, declared order.
#[test]
fn a_loaders_chain_is_what_it_reads_and_nothing_else() {
    let p = page(
        "title: T\nfor: oxplow/file\nparams: [{ name: uri }]\nloaders:\n  a: { sql: \"SELECT 1 AS n FROM content\" }\n  b: { sql: \"SELECT n FROM a\" }\n  c: { rows: [{ x: 1 }] }\n  d: { sql: \"SELECT n FROM b\" }\nview: { viz: table, from: d }\n",
    )
    .unwrap();
    assert_eq!(p.loader_chain("d"), ["content", "a", "b", "d"]);
    assert_eq!(p.loader_chain("c"), ["c"]);
}

/// A `sections` viz parses its role block beside `columns` and `empty`; it
/// is a row viz, so a whole-node action can't name it.
#[test]
fn a_sections_viz_parses_its_role_block() {
    let p = page(
        "title: T\nloaders:\n  q: { rows: [{ id: a, name: A }] }\nview:\n  viz: sections\n  from: q\n  sections: { title: name, id: id, link: uri, body: note }\n  columns: [{ key: kind }]\n  empty: Nothing here\n",
    )
    .expect("loads");
    let crate::pages::schema::NodeKind::Viz { config, .. } = &p.view.kind else {
        panic!("a viz")
    };
    assert_eq!(config.viz, Viz::Sections);
    let s = config.sections.clone().unwrap();
    assert_eq!(s.title.as_deref(), Some("name"));
    assert_eq!(s.id.as_deref(), Some("id"));
    assert_eq!(s.link.as_deref(), Some("uri"));
    assert_eq!(s.body.as_deref(), Some("note"));
    assert_eq!(config.empty.as_deref(), Some("Nothing here"));
    assert_eq!(
        config
            .role_columns()
            .iter()
            .map(|(b, k)| format!("{b}:{k}"))
            .collect::<Vec<_>>(),
        [
            "sections:name",
            "sections:id",
            "sections:uri",
            "sections:note"
        ]
    );
}

/// A `matrix` viz parses its role block; its columns are checked against the
/// query's, and a missing role is named.
#[test]
fn a_matrix_viz_parses_its_role_block() {
    let p = page(
        "title: T\nloaders:\n  q: { rows: [{ r: a, c: b, v: 1, l: one }] }\nview:\n  viz: matrix\n  from: q\n  matrix: { row: r, column: c, value: v, label: l }\n",
    )
    .expect("loads");
    let crate::pages::schema::NodeKind::Viz { config, .. } = &p.view.kind else {
        panic!("a viz")
    };
    assert_eq!(config.viz, Viz::Matrix);
    let m = config.matrix.clone().unwrap();
    assert_eq!(m.row.as_deref(), Some("r"));
    assert_eq!(m.label.as_deref(), Some("l"));
    assert_eq!(
        config
            .role_columns()
            .iter()
            .map(|(b, k)| format!("{b}:{k}"))
            .collect::<Vec<_>>(),
        ["matrix:r", "matrix:c", "matrix:v", "matrix:l"]
    );
    assert!(!m.square);
    let sq = page(
        "title: T\nloaders:\n  q: { rows: [{ r: a, c: b, v: 1 }] }\nview:\n  viz: matrix\n  from: q\n  matrix: { row: r, column: c, value: v, square: true }\n",
    )
    .expect("loads");
    let crate::pages::schema::NodeKind::Viz { config, .. } = &sq.view.kind else {
        panic!("a viz")
    };
    assert!(config.matrix.clone().unwrap().square);
    let err = refused(
        "title: T\nloaders:\n  q: { rows: [{ r: a, c: b }] }\nview:\n  viz: matrix\n  from: q\n  matrix: { row: r, column: c }\n",
    );
    assert!(
        err.contains("viz `matrix` needs `matrix: { value: <column> }`"),
        "{err}"
    );
}

/// A column's `format: items` says its value is a list of items; it loads on
/// a table, a list, a detail and a sections viz, and a made-up format is
/// refused.
#[test]
fn a_column_can_hold_a_list_of_items() {
    for viz in [
        "table",
        "list",
        "detail",
        "sections, sections: { title: a }",
    ] {
        let text = format!(
            "title: T\nloaders:\n  q: {{ rows: [{{ a: 1, p: '[]' }}] }}\nview: {{ viz: {viz}, from: q, columns: [{{ key: p, format: items }}] }}\n"
        );
        let ok = page(&text);
        assert!(ok.is_ok(), "{viz}: {ok:?}");
    }
    let why = refused(
        "title: T\nloaders:\n  q: { rows: [{ a: 1 }] }\nview: { viz: table, from: q, columns: [{ key: a, format: itemz }] }\n",
    );
    assert!(why.contains("itemz"), "{why}");
}

/// `sections` takes a `group` column and a `group_link` column (checked
/// against the loader's columns with the other role columns, at load).
#[test]
fn a_sections_viz_can_group_its_rows() {
    let p = page(
        "title: T\nloaders:\n  q: { rows: [{ name: A, ext: x, ext_uri: u }] }\nview: { viz: sections, from: q, sections: { title: name, group: ext, group_link: ext_uri } }\n",
    )
    .expect("loads");
    let crate::pages::schema::NodeKind::Viz { config, .. } = &p.view.kind else {
        panic!("a viz")
    };
    let s = config.sections.clone().unwrap();
    assert_eq!(s.group.as_deref(), Some("ext"));
    assert_eq!(s.group_link.as_deref(), Some("ext_uri"));
}

/// A table whose columns explain themselves can leave its header out.
#[test]
fn a_table_may_hide_its_header() {
    let view = |extra: &str| {
        let p = page(&format!(
            "title: P\nloaders:\n  l: {{ sql: \"SELECT 1 AS n\" }}\nview: {{ id: v, viz: table, from: l{extra} }}\n"
        ))
        .expect("loads");
        serde_json::to_string(&p.view).unwrap()
    };
    assert!(view(", hide_header: true").contains("\"hideHeader\":true"));
    assert!(view("").contains("\"hideHeader\":false"));
}

/// `fold: true` starts a viz's rows closed under their count.
#[test]
fn fold_is_read_into_the_viz_config() {
    let p = page("title: P\nloaders:\n  l: { sql: \"SELECT 1 AS n\" }\nview: { id: v, viz: list, from: l, fold: true }\n")
        .expect("loads");
    let crate::pages::schema::NodeKind::Viz { config, .. } = &p.view.kind else {
        panic!("a viz");
    };
    assert!(config.fold);
}

/// `see_also:` is a list of `{ page, params? }` and `{ from }` entries; an
/// entry that is neither, both, or names a loader or a param that is not
/// there is refused saying so.
#[test]
fn see_also_entries_parse_and_are_checked() {
    let ok = page(
        "title: T\nparams: [{ name: n }]\nloaders:\n  q: { rows: [{ title: A, uri: 'oxplow:oxplow/page?page=x' }] }\nview: { viz: table, from: q }\nsee_also:\n  - { page: other, params: { n: { param: n } } }\n  - { from: q }\n",
    )
    .expect("loads");
    assert_eq!(ok.see_also.len(), 2);
    assert!(matches!(&ok.see_also[0], SeeAlsoDecl::Page { page, .. } if page == "other"));
    assert!(matches!(&ok.see_also[1], SeeAlsoDecl::Rows { from } if from == "q"));
    let base = "title: T\nloaders:\n  q: { rows: [{ a: 1 }] }\nview: { viz: table, from: q }\n";
    for (entry, want) in [
        ("{ page: a, from: q }", "an entry is"),
        ("{}", "an entry is"),
        ("{ from: nope }", "no loader `nope`"),
        ("{ from: q, params: { n: 1 } }", "`params` go with `page:`"),
        (
            "{ page: a, params: { n: { param: ghost } } }",
            "isn't one of the page's params",
        ),
        (
            "{ page: a, params: { n: { from: ghost.col } } }",
            "no loader `ghost`",
        ),
    ] {
        let why = refused(&format!("{base}see_also:\n  - {entry}\n"));
        assert!(why.contains(want), "{entry}: {why}");
    }
}

/// `lead: <column>` on a viz node is kept; its column must be in the loader.
#[test]
fn a_viz_keeps_its_lead_column() {
    let p = page(
        "title: T\nloaders:\n  q: { rows: [{ d: x }] }\nview: { viz: detail, from: q, lead: d }\n",
    )
    .expect("loads");
    let crate::pages::schema::NodeKind::Viz { config, .. } = &p.view.kind else {
        panic!("a viz");
    };
    assert_eq!(config.lead.as_deref(), Some("d"));
    assert_eq!(config.lead_format, None, "unset: Markdown");
    assert_eq!(
        config
            .role_columns()
            .iter()
            .filter(|(b, k)| *b == "lead" && *k == "d")
            .count(),
        1
    );
}

/// A lead reads as Markdown unless it says `format: text` (a log line, a
/// command: text whose `*` and `_` are meant as written).
#[test]
fn a_lead_names_its_format_in_its_long_form() {
    let p = page(
        "title: T\nloaders:\n  q: { rows: [{ d: x }] }\nview: { viz: detail, from: q, lead: { column: d, format: text } }\n",
    )
    .expect("loads");
    let crate::pages::schema::NodeKind::Viz { config, .. } = &p.view.kind else {
        panic!("a viz");
    };
    assert_eq!(config.lead.as_deref(), Some("d"));
    assert_eq!(
        config.lead_format,
        Some(crate::pages::spec::TextFormat::Text)
    );
    assert!(page(
        "title: T\nloaders:\n  q: { rows: [{ d: x }] }\nview: { viz: detail, from: q, lead: { column: d, format: html } }\n",
    )
    .is_err());
}

// --- the parse loader ---------------------------------------------------

/// `parse` turns one text into rows: a CSV or TSV as a table, a JSON or
/// YAML document as a tree. It reads the text as an arg does, so it reads
/// the loader it names.
#[test]
fn a_parse_loader_takes_a_format_and_a_text_source() {
    let p = parse_page(
        "acme",
        "acme",
        "sheet",
        "extensions/acme/pages/sheet.yaml",
        "title: T\nfor: oxplow/file\ncontent: { text: true }\nparams: [{ name: uri }]\nloaders:\n  rows: { parse: csv, text: { from: content.text } }\nview: { viz: table, from: rows }\n",
        PageKind::Page,
    )
    .unwrap();
    let decl = p.loader("rows").unwrap();
    assert_eq!(
        decl.loader,
        Loader::Parse {
            format: ParseFormat::Csv,
            text: ParseText::Arg {
                arg: ArgSource::Column {
                    from: "content.text".into()
                }
            },
        }
    );
    assert_eq!(decl.reads_loaders, ["content"]);
    assert_eq!(p.loader_chain("rows"), ["content", "rows"]);
    for format in ["tsv", "json", "yaml"] {
        page(&format!(
            "title: T\nloaders:\n  rows: {{ parse: {format}, text: \"a\" }}\nview: {{ viz: table, from: rows }}\n"
        ))
        .unwrap_or_else(|e| panic!("{format}: {e}"));
    }
}

#[test]
fn a_parse_loader_needs_a_known_format_and_a_text() {
    let e = refused(
        "title: T\nloaders:\n  rows: { parse: xml, text: \"a\" }\nview: { viz: table, from: rows }\n",
    );
    assert!(
        e.contains("loader `rows`")
            && e.contains("`parse: xml`")
            && e.contains("csv, tsv, json or yaml"),
        "{e}"
    );
    let e =
        refused("title: T\nloaders:\n  rows: { parse: csv }\nview: { viz: table, from: rows }\n");
    assert!(e.contains("loader `rows`") && e.contains("`text`"), "{e}");
    let e = refused(
        "title: T\nloaders:\n  rows: { parse: csv, text: \"a\", sql: SELECT 1 }\nview: { viz: table, from: rows }\n",
    );
    assert!(e.contains("exactly one of") && e.contains("`parse`"), "{e}");
}

/// `markdown: { text, base }`: `base` is a column holding the URI the text
/// came from (a file's), so the desktop resolves the text's relative links
/// and images against that file's folder. Both are role columns the dry
/// run checks.
#[test]
fn a_markdown_viz_may_name_the_file_its_text_came_from() {
    let p = page(
        "title: T\nloaders:\n  d: { sql: \"SELECT 'hi' AS body, 'oxplow:oxplow/file?path=README.md' AS u\" }\nview: { viz: markdown, from: d, markdown: { text: body, base: u } }\n",
    )
    .expect("loads");
    let crate::pages::schema::NodeKind::Viz { config, .. } = &p.view.kind else {
        panic!("a viz")
    };
    let m = config.markdown.clone().unwrap();
    assert_eq!(m.text.as_deref(), Some("body"));
    assert_eq!(m.base.as_deref(), Some("u"));
    assert_eq!(
        config
            .role_columns()
            .iter()
            .map(|(b, k)| format!("{b}:{k}"))
            .collect::<Vec<_>>(),
        ["markdown:body", "markdown:u"]
    );
}

/// A section may be a callout, may fold, and may link its heading to a page.
#[test]
fn a_section_says_callout_collapsible_and_link() {
    let head = "title: T\nloaders:\n  q: { sql: \"SELECT 1 AS id\" }\n";
    let ok = page(&format!(
        "{head}view:\n  stack:\n    - {{ id: a, title: A, callout: true, viz: detail, from: q }}\n    - {{ id: b, title: B, collapsible: true, link: other, viz: table, from: q }}\n"
    ))
    .expect("loads");
    let nodes = ok.nodes();
    let by_id = |id: &str| nodes.iter().find(|n| n.id == id).unwrap();
    assert!(by_id("a").callout);
    assert!(!by_id("a").collapsible);
    assert!(by_id("b").collapsible);
    assert_eq!(by_id("b").link.as_deref(), Some("other"));
    assert!(!by_id("b").collapsed, "open until it says closed");
    // `collapsed` starts it folded, and folds it at its heading.
    let folded = page(&format!(
        "{head}view:\n  stack:\n    - {{ id: c, title: C, collapsed: true, viz: table, from: q }}\n"
    ))
    .expect("loads");
    let c = folded.nodes().into_iter().find(|n| n.id == "c").unwrap();
    assert!(c.collapsed && c.collapsible);
    let why = page(&format!(
        "{head}view:\n  stack:\n    - {{ id: a, title: A, callout: yes please, viz: detail, from: q }}\n"
    ))
    .unwrap_err();
    assert!(
        why.contains("`callout`") && why.contains("expected a boolean"),
        "{why}"
    );
}

/// A callout may name an icon oxplow draws; other sections don't take one.
#[test]
fn a_callout_may_have_an_icon() {
    let head = "title: T\nloaders:\n  q: { sql: \"SELECT 1 AS id\" }\n";
    let with = |node: &str| {
        page(&format!(
            "{head}view:\n  stack:\n    - {{ id: a, title: A, {node}viz: detail, from: q }}\n"
        ))
    };
    let ok = with("callout: true, icon: git-branch, ").expect("loads");
    assert_eq!(
        ok.nodes()
            .iter()
            .find(|n| n.id == "a")
            .unwrap()
            .icon
            .as_deref(),
        Some("git-branch")
    );
    let why = with("callout: true, icon: no-such-icon, ").unwrap_err();
    assert!(why.contains("no-such-icon"), "{why}");
    let why = with("icon: git-branch, ").unwrap_err();
    assert!(why.contains("`icon`") && why.contains("callout"), "{why}");
}

/// A button may sit on one fact's line of a detail: the fact must be a
/// column there, and a row action or a viz of many rows has no such line.
#[test]
fn a_button_may_name_the_fact_it_goes_with() {
    let head = "title: T\nloaders:\n  q: { sql: \"SELECT 1 AS id\" }\n";
    let with = |viz: &str, fact: &str| {
        page(&format!(
            "{head}view:\n  viz: {viz}\n  from: q\n  columns: [{{ key: id }}]\n  actions:\n    - {{ id: a, label: A, command: oxplow.task.create, fact: {fact} }}\n"
        ))
    };
    assert!(with("detail", "id").is_ok());
    let why = with("detail", "nope").unwrap_err();
    assert!(why.contains("`fact: nope`"), "{why}");
    let why = with("table", "id").unwrap_err();
    assert!(why.contains("`fact`"), "{why}");
}

/// A button's hover is the page's own words for a person (`help:`), for a
/// page's actions and a viz's alike; never its command's summary, which
/// is written for agents. No `help`, no hover.
#[test]
fn an_actions_hover_is_the_pages_help_only() {
    let head = "title: T\nloaders:\n  q: { sql: \"SELECT 1 AS id, 'x' AS uri\" }\n";
    let p = page(&format!(
        "{head}actions:\n  - {{ id: top, label: Top, command: oxplow.a.top, help: Starts over }}\nview:\n  stack:\n    - {{ id: n, title: N, viz: detail, from: q, actions: [ {{ id: inner, label: Inner, command: oxplow.a.inner, help: ' Does it ' }}, {{ id: go, label: Go, open: uri }} ] }}\n"
    ))
    .expect("loads");
    assert_eq!(p.actions[0].help.as_deref(), Some("Starts over"));
    let node = p.nodes().into_iter().find(|n| n.id == "n").unwrap().clone();
    let NodeKind::Viz { config, .. } = &node.kind else {
        panic!("a viz")
    };
    assert_eq!(config.actions[0].help.as_deref(), Some("Does it"));
    assert_eq!(config.actions[1].help, None);
}

/// A section may take its title from a column of its row; the file's title
/// stays, for when there is no row.
#[test]
fn a_section_may_take_its_title_from_its_row() {
    let head = "title: T\nloaders:\n  q: { sql: \"SELECT 1 AS id, 'N' AS heading\" }\n";
    let ok = page(&format!(
        "{head}view:\n  stack:\n    - {{ id: a, title: A, title_from: heading, viz: detail, from: q }}\n"
    ))
    .expect("loads");
    let nodes = ok.nodes();
    let a = nodes.iter().find(|n| n.id == "a").unwrap();
    assert_eq!(a.title_from.as_deref(), Some("heading"));
    assert_eq!(a.title.as_deref(), Some("A"));
}

/// A column alias or a plain column named like a later loader is no read
/// of that loader: only a table position (`FROM`, `JOIN`) is.
#[test]
fn a_column_alias_named_like_a_later_loader_is_not_a_read_of_it() {
    let p = page(
        "title: T\nloaders:\n  by_extension:\n    sql: \"SELECT extension, count(*) AS rules FROM v_file_kind_rule GROUP BY extension\"\n  rules:\n    sql: \"SELECT extension AS source FROM v_file_kind_rule\"\nview: { viz: table, from: rules }\n",
    )
    .expect("loads");
    assert!(p.loaders[0].reads_loaders.is_empty());
}

/// Reading a later loader as a table is still refused, in a join or a
/// comma list too.
#[test]
fn a_later_loader_read_as_a_table_is_still_refused() {
    for sql in [
        "SELECT * FROM rules",
        "SELECT * FROM v_file_kind_rule a JOIN rules b ON a.id = b.id",
        "SELECT * FROM v_file_kind_rule a, rules b",
    ] {
        let why = refused(&format!(
            "title: T\nloaders:\n  first:\n    sql: \"{sql}\"\n  rules:\n    sql: \"SELECT 1 AS n\"\nview: {{ viz: table, from: rules }}\n"
        ));
        assert!(why.contains("declared after it"), "{sql}: {why}");
    }
}

fn first_reading(sql: &str) -> String {
    format!(
        "title: T\nloaders:\n  first:\n    sql: \"{sql}\"\n  rules:\n    sql: \"SELECT 1 AS n\"\nview: {{ viz: table, from: rules }}\n"
    )
}

/// Every form that puts a table in a table position is a read of it: a
/// comma list after a subquery or a join condition, `IN <table>`, a
/// parenthesised name.
#[test]
fn every_table_position_of_a_later_loader_is_a_read() {
    for sql in [
        "SELECT * FROM v_a a, (SELECT 1 AS n) x, rules",
        "SELECT * FROM v_a a JOIN v_b b ON a.x = b.x, rules",
        "SELECT * FROM v_a WHERE id IN rules",
        "SELECT * FROM v_a WHERE id NOT IN rules",
        "SELECT * FROM (rules)",
        "SELECT * FROM v_a WHERE EXISTS (SELECT 1 FROM v_b, rules)",
    ] {
        let why = refused(&first_reading(sql));
        assert!(why.contains("declared after it"), "{sql}: {why}");
    }
}

/// A column, a call's argument or an alias list is no table position, even
/// when named like a later loader.
#[test]
fn a_name_outside_a_table_position_is_no_read_of_a_later_loader() {
    for sql in [
        "SELECT (SELECT max(n) FROM v_b) AS m, rules FROM v_a",
        "SELECT * FROM v_a AS t(x, rules)",
        "SELECT * FROM v_a, json_each(:x, rules)",
        "SELECT * FROM v_a WHERE x IS DISTINCT FROM rules",
        "SELECT * FROM v_a WHERE x IS NOT DISTINCT FROM rules",
        "SELECT * FROM v_a WHERE x IN (1, rules)",
        "SELECT * FROM v_a JOIN v_b ON v_a.x = v_b.x WHERE rules > 1",
    ] {
        let p = page(&first_reading(sql)).unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert!(p.loaders[0].reads_loaders.is_empty(), "{sql}");
    }
}

/// An earlier loader read in those positions is recorded as read, so its
/// rows reach this loader and a change to it reruns this one.
#[test]
fn an_earlier_loader_in_a_later_table_position_is_recorded_as_read() {
    let p = page(
        "title: T\nloaders:\n  rules:\n    sql: \"SELECT 1 AS n\"\n  q:\n    sql: \"SELECT * FROM v_a a JOIN v_b b ON a.x = b.x, rules\"\nview: { viz: table, from: q }\n",
    )
    .expect("loads");
    assert_eq!(p.loaders[1].reads_loaders, vec!["rules".to_string()]);
}

/// A page's width comes from its views: a grid or a wide viz (a matrix, a
/// graph, a walkthrough, spans, a treemap, a flame graph, code, a board)
/// anywhere in its view makes it full width; a page of tables and text
/// reads as a column. `width:` overrides it either way. One rule, here:
/// the window draws the result (`Page::layout`).
#[test]
fn a_page_is_as_wide_as_its_views_and_width_overrides_it() {
    let head = "title: T\nloaders:\n  q: { rows: [{ r: a, c: b, v: 1 }] }\n";
    let table = page(&format!("{head}view: {{ viz: table, from: q }}\n")).unwrap();
    assert_eq!(table.layout, Width::Reading);
    assert_eq!(table.wide_by(), None);
    for (viz, extra) in [
        ("matrix", "matrix: { row: r, column: c, value: v }"),
        ("board", "group: { by: r }"),
    ] {
        let wide = page(&format!(
            "{head}view:\n  stack:\n    - {{ id: a, title: A, viz: table, from: q }}\n    - {{ id: b, title: B, viz: {viz}, from: q, {extra} }}\n"
        ))
        .unwrap();
        assert_eq!(wide.layout, Width::Full, "{viz}");
        assert_eq!(wide.wide_by().as_deref(), Some(viz), "{viz}");
    }
    let grid = page(&format!(
        "{head}view:\n  grid:\n    - {{ id: a, title: A, viz: table, from: q }}\n"
    ))
    .unwrap();
    assert_eq!(grid.layout, Width::Full);
    assert_eq!(grid.wide_by().as_deref(), Some("grid"));
    // The override wins either way.
    let full = page(&format!(
        "width: full\n{head}view: {{ viz: table, from: q }}\n"
    ))
    .unwrap();
    assert_eq!((full.width, full.layout), (Some(Width::Full), Width::Full));
    let reading = page(&format!(
        "width: reading\n{head}view: {{ viz: matrix, from: q, matrix: {{ row: r, column: c, value: v }} }}\n"
    ))
    .unwrap();
    assert_eq!(
        (reading.width, reading.layout),
        (Some(Width::Reading), Width::Reading)
    );
    assert_eq!(reading.wide_by().as_deref(), Some("matrix"));
    // A page that is one component is full width, and `width: reading`
    // still wins over it: one rule, here, for the window to draw.
    let one = page("title: T\nview: { id: c, component: { id: x } }\n").unwrap();
    assert_eq!(one.layout, Width::Full);
    assert_eq!(one.wide_by().as_deref(), Some("component"));
    let narrow = page("title: T\nwidth: reading\nview: { id: c, component: { id: x } }\n").unwrap();
    assert_eq!(narrow.layout, Width::Reading);
    // A component inside a stack is as wide as the column.
    let inner =
        page("title: T\nview:\n  stack:\n    - { id: c, title: C, component: { id: x } }\n")
            .unwrap();
    assert_eq!(inner.layout, Width::Reading);
    // The vizzes that fill the page make it wide, and `width: reading`
    // wins over them too.
    for viz in ["code", "diff", "editor", "terminal"] {
        let fills = page(&format!("{head}view: {{ viz: {viz}, from: q }}\n"));
        if let Ok(fills) = fills {
            assert_eq!(fills.layout, Width::Full, "{viz}");
        }
    }
    // Anything else is refused, naming the words.
    let why = refused(&format!(
        "width: huge\n{head}view: {{ viz: table, from: q }}\n"
    ));
    assert!(why.contains("full") && why.contains("reading"), "{why}");
}

/// A part is drawn inside its host: it has no width of its own.
#[test]
fn a_part_takes_no_width() {
    let why = of_kind(
        PageKind::Part,
        "title: T\nwidth: full\nloaders:\n  q: { rows: [{ a: 1 }] }\nview: { viz: table, from: q }\n",
    )
    .expect_err("width");
    assert!(why.contains("takes no `width`"), "{why}");
}

// --- the grep loader ----------------------------------------------------

/// `grep` searches the files a glob keeps, a line at a time: its rows are
/// `path`, `line`, `text` and the pattern's named captures. A loader that
/// reads one reads files too.
#[test]
fn a_grep_loader_takes_a_glob_and_a_pattern_and_marks_what_reads_it() {
    let p = page(
        "title: T\nloaders:\n  routes:\n    grep:\n      files: \"src/**/*.clj\"\n      match: '\\(defendpoint\\s+:(?<method>\\w+)\\s+\"(?<route>[^\"]+)\"'\n      max: 500\n  gets: { sql: \"SELECT route FROM routes WHERE method = 'get'\" }\n  other: { rows: [{ a: 1 }] }\nview: { viz: table, from: gets }\n",
    )
    .unwrap();
    let decl = p.loader("routes").unwrap();
    assert_eq!(
        decl.loader,
        Loader::Grep {
            files: "src/**/*.clj".into(),
            pattern: r#"\(defendpoint\s+:(?<method>\w+)\s+"(?<route>[^"]+)""#.into(),
            max: 500,
            multiline: false,
            captures: vec!["method".into(), "route".into()],
        }
    );
    assert!(decl.reads_files);
    assert!(p.loader("gets").unwrap().reads_files, "reads routes");
    assert!(!p.loader("other").unwrap().reads_files);
    let plain = page("title: T\nloaders:\n  hits: { grep: { files: \"*.md\", match: TODO } }\nview: { viz: table, from: hits }\n").unwrap();
    assert!(matches!(
        plain.loader("hits").unwrap().loader,
        Loader::Grep { max: 1000, .. }
    ));
    let spans = page("title: T\nloaders:\n  hits: { grep: { files: \"*.md\", match: TODO, multiline: true } }\nview: { viz: table, from: hits }\n").unwrap();
    assert!(matches!(
        spans.loader("hits").unwrap().loader,
        Loader::Grep {
            multiline: true,
            ..
        }
    ));
    let taken = page("title: T\nloaders:\n  hits: { grep: { files: \"*.md\", match: '(?<end_line>x)' } }\nview: { viz: table, from: hits }\n").unwrap_err();
    assert!(
        taken.contains("`end_line` is one of the columns"),
        "{taken}"
    );
}

#[test]
fn a_grep_loader_refuses_a_bad_pattern_glob_capture_or_max() {
    let cases = [
        ("{ files: \"*.rs\", match: \"(\" }", "`match`"),
        ("{ files: \"/etc/*\", match: a }", "`files`"),
        ("{ files: \"../x/*.rs\", match: a }", "`files`"),
        ("{ files: \"src/[a\", match: a }", "`files`"),
        ("{ files: \"*.rs\", match: \"(?<path>a)\" }", "`path`"),
        ("{ files: \"*.rs\", match: a, max: 0 }", "`max`"),
        ("{ files: \"*.rs\", match: a, max: 1001 }", "`max`"),
        ("{ files: \"*.rs\" }", "match"),
        ("{ files: \"*.rs\", match: a, regex: true }", "regex"),
    ];
    for (grep, says) in cases {
        let e = refused(&format!(
            "title: T\nloaders:\n  hits: {{ grep: {grep} }}\nview: {{ viz: table, from: hits }}\n"
        ));
        assert!(
            e.contains("loader `hits`") && e.contains(says),
            "{grep}: {e}"
        );
    }
    let e = refused(
        "title: T\nloaders:\n  hits: { grep: { files: \"*.rs\", match: a }, sql: SELECT 1 }\nview: { viz: table, from: hits }\n",
    );
    assert!(e.contains("`grep`"), "{e}");
}
