//! Scoped grants are enforced, through real extensions on disk and the
//! services that run them (`.context/extensions-permissions.md` "Services" and
//! "Grants"): qualified reads, undeclared services, approved code,
//! revocation and the decisions a run records.

use std::path::Path;

use oxplow_domain::{Actor, CommandError};
use serde_json::{json, Value};

use crate::test_fixtures::{services_with_thread, ThreadFixture};

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// A command `read.<name>` whose script is `<name>.star`.
fn reader(name: &str, needs: &str) -> String {
    format!(
        "  - name: read.{name}\n    summary: Reads.\n    input_schema: {{ type: object }}\n    entry: {name}.star\n    needs: [{needs}]\n"
    )
}

fn script(sql: &str) -> String {
    format!(
        "def transform(x):\n    rows = scope(\"sql.read\", {{\"sql\": \"{sql}\"}})\n    return {{\"commands\": [], \"result\": len(rows)}}\n"
    )
}

async fn run(fx: &ThreadFixture, name: &str) -> Result<Value, CommandError> {
    fx.svc
        .commands
        .run(&Actor::Human, name, json!({}), false)
        .await
        .map(|outcome| outcome.result)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_qualified_read_reaches_only_its_dataset_and_what_derives_from_it() {
    let fx = services_with_thread().await;
    let root = fx.svc.layout.project_dir.clone();
    let commands = [
        ("items", "sql.read:v_thread", "SELECT uri FROM v_thread"),
        ("requests", "sql.read:v_thread", "SELECT id FROM v_request"),
        ("any", "sql.read", "SELECT id FROM v_request"),
        (
            "derived",
            "sql.read:v_thread",
            "SELECT id FROM v_acme_requests",
        ),
        (
            "joined",
            "sql.read:v_thread",
            "SELECT w.uri FROM v_thread w, v_request e",
        ),
        (
            "ownlineage",
            "sql.read:v_acme_mine",
            "SELECT uri FROM v_acme_mine",
        ),
        (
            "both",
            "sql.read:v_acme_mine, sql.read:v_thread",
            "SELECT uri FROM v_acme_mine",
        ),
        ("anyderived", "sql.read", "SELECT id FROM v_acme_requests"),
    ];
    let block: String = commands
        .iter()
        .map(|(name, needs, _)| reader(name, needs))
        .collect();
    write(
        &root,
        ".oxplow/extensions/acme/extension.yaml",
        &format!(
            "manifest: 2\nname: acme\nintent:\n  purpose: p\npermissions: [sql.read]\ndatasets:\n  - name: requests\n    version: 1\n    description: Requests.\n    fields:\n      - {{ name: id, type: INTEGER, doc: Id. }}\n  - name: mine\n    version: 1\n    description: Items.\n    fields:\n      - {{ name: uri, type: TEXT, doc: Ref. }}\ncommands:\n{block}"
        ),
    );
    write(
        &root,
        ".oxplow/extensions/acme/datasets/requests.sql",
        "SELECT id FROM ref('request')",
    );
    write(
        &root,
        ".oxplow/extensions/acme/datasets/mine.sql",
        "SELECT uri FROM ref('thread')",
    );
    for (name, _, sql) in commands {
        write(
            &root,
            &format!(".oxplow/extensions/acme/{name}.star"),
            &script(sql),
        );
    }
    crate::test_fixtures::activate_with_problems(&fx.svc).await;
    crate::test_fixtures::activate(&fx.svc).await;
    let errors = fx
        .svc
        .extension_catalog
        .unpinned(&root, "a test reads declarations")
        .iter()
        .find(|e| e.name == "acme")
        .map(|e| {
            e.errors
                .iter()
                .map(|d| e.shown(d))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap();
    assert!(errors.is_empty(), "{errors}");

    assert_eq!(
        run(&fx, "acme.read.items").await.unwrap()["result"],
        json!(1)
    );
    // Refused, naming the dataset that isn't granted: a dataset it was not given,
    // a join with one, an extension dataset derived from one, and an extension
    // dataset it holds a grant for whose own inputs it does not.
    for (name, dataset) in [
        ("requests", "v_request"),
        ("joined", "v_request"),
        ("derived", "v_request"),
        ("ownlineage", "v_thread"),
    ] {
        let error = run(&fx, &format!("acme.read.{name}"))
            .await
            .expect_err(name);
        let message = format!("{error:?}");
        assert!(
            message.contains(&format!("dataset `{dataset}`: not declared")),
            "{name}: {message}"
        );
    }
    // A bare `sql.read` reads anything published, derived datasets included,
    // and a grant for both ends of a lineage reads the derived one.
    for name in ["any", "both", "anyderived"] {
        assert!(
            run(&fx, &format!("acme.read.{name}")).await.is_ok(),
            "{name}"
        );
    }

    // The refusal is a recorded decision on the run, readable in SQL.
    let rows = fx
        .svc
        .sql
        .query_sql(
            "SELECT decisions FROM v_contribution_run WHERE contribution = 'oxplow:oxplow/command?command=acme.read.requests'",
            vec![],
            None,
        )
        .await
        .unwrap();
    let oxplow_db::SqlCell::Text(denied) = &rows.rows[0][0] else {
        panic!("{rows:?}");
    };
    let denied: Value = serde_json::from_str(denied).unwrap();
    assert!(
        denied
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["need"] == "dataset"
                && d["name"] == "v_request"
                && d["decision"] == "denied"),
        "{denied}"
    );
}

/// No way of naming a dataset gets round a bounded read: each statement
/// below reads `v_request`, and a run granted `v_thread` alone is refused,
/// with the dataset named. The tables behind the datasets, the schema and
/// the functions that read either are refused too, and so are the metric
/// functions, which read facts no dataset grant names.
#[tokio::test(flavor = "multi_thread")]
async fn no_spelling_of_a_query_gets_round_a_bounded_read() {
    use oxplow_domain::contribution::{ContributionId, ContributionKind};
    use oxplow_domain::run::{ContributionRef, Mode, RunContext};
    let fx = services_with_thread().await;
    let run = RunContext::contribution(
        ContributionRef {
            id: ContributionId::new("acme", ContributionKind::Effect, "e"),
            extension: "acme".into(),
            version: None,
            generation: None,
            deployment: None,
        },
        Actor::System,
        Mode::External,
    )
    .authorized(oxplow_domain::run::Authority {
        declared: crate::grants::script_request(&["sql.read:v_thread".to_string()]),
        grant: oxplow_domain::grant::Grant::from_permissions(
            "acme",
            &oxplow_domain::permissions::Permissions {
                sql: Some(oxplow_domain::permissions::SqlAccess::Read),
                ..Default::default()
            },
        ),
        enforcement: crate::grants::enforcement(),
    });
    let ask = |sql: &str| {
        let mut query = oxplow_db::SqlQuery::new(sql);
        crate::grants::bound_query(&run, &mut query);
        fx.svc.sql.run(query)
    };
    for sql in [
        "SELECT id FROM v_thread",
        "WITH t AS (SELECT id FROM v_thread) SELECT * FROM t",
        "SELECT value FROM json_each('[1,2]')",
    ] {
        assert!(ask(sql).await.is_ok(), "{sql}: {:?}", ask(sql).await.err());
    }
    for sql in [
        "SELECT id FROM v_request",
        "SELECT id FROM V_REQUEST",
        "SELECT id FROM \"v_request\"",
        "SELECT id FROM [v_request]",
        "SELECT id FROM `v_request`",
        "SELECT id FROM main.v_request",
        "SELECT id FROM /* v_thread */ v_request",
        "SELECT v_thread.id FROM v_request AS v_thread",
        "SELECT count(*) FROM v_request",
        "SELECT 1 FROM v_request",
        "SELECT EXISTS (SELECT 1 FROM v_request)",
        "SELECT (SELECT max(id) FROM v_request) FROM v_thread",
        "SELECT id FROM v_thread WHERE id IN (SELECT thread_id FROM v_request)",
        "SELECT id FROM v_thread UNION SELECT id FROM v_request",
        "SELECT id FROM v_thread EXCEPT SELECT id FROM v_request",
        "SELECT id FROM v_thread WHERE 0 UNION ALL SELECT id FROM v_request",
        "WITH v_thread AS (SELECT id FROM v_request) SELECT id FROM v_thread",
        "WITH t AS (SELECT id FROM v_request) SELECT * FROM t",
        "WITH RECURSIVE t(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM t, v_request WHERE n < 2) SELECT * FROM t",
        "SELECT t.id FROM v_thread t LEFT JOIN v_request r ON r.thread_id = t.id",
        "SELECT value FROM v_request, json_each('[1]')",
        "SELECT value FROM json_each((SELECT json_group_array(id) FROM v_request))",
        "SELECT id FROM v_thread ORDER BY (SELECT count(*) FROM v_request)",
        "SELECT sum(id) OVER (ORDER BY (SELECT count(*) FROM v_request)) FROM v_thread",
    ] {
        let error = ask(sql).await.err().unwrap_or_else(|| panic!("read: {sql}"));
        assert!(
            error.to_string().contains("dataset `v_request`"),
            "{sql}: {error}"
        );
    }
    for sql in [
        "SELECT MEASURE('oxplow.loc') FROM metric_grid('day')",
        "SELECT path FROM metric_findings('oxplow.loc')",
    ] {
        let error = ask(sql)
            .await
            .err()
            .unwrap_or_else(|| panic!("read: {sql}"));
        assert!(
            error.to_string().contains("bounded dataset grants"),
            "{sql}: {error}"
        );
    }
    // What no query may do, bounded or not: a bound opens none of it.
    for sql in [
        "SELECT title FROM threads",
        "SELECT name FROM sqlite_master",
        "SELECT name FROM sqlite_schema",
        "SELECT name FROM pragma_table_info('threads')",
        "SELECT * FROM pragma_table_list",
        "SELECT name FROM pragma_function_list",
        "SELECT * FROM dbstat",
        "PRAGMA table_info(threads)",
        "SELECT id FROM v_thread; SELECT id FROM v_request",
        "SELECT load_extension('x')",
        "SELECT writefile('x', 'y')",
        "SELECT readfile('/etc/hosts')",
    ] {
        assert!(ask(sql).await.is_err(), "read: {sql}");
        let unbounded = fx.svc.sql.run(oxplow_db::SqlQuery::new(sql)).await;
        assert!(unbounded.is_err(), "read unbounded: {sql}");
    }
}

async fn errors_of(fx: &ThreadFixture, extension: &str) -> String {
    crate::test_fixtures::load_errors(&fx.svc, extension).await
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_service_the_script_did_not_declare_is_refused() {
    let fx = services_with_thread().await;
    let root = fx.svc.layout.project_dir.clone();
    write(
        &root,
        ".oxplow/extensions/acme/extension.yaml",
        &format!(
            "manifest: 2\nname: acme\nintent:\n  purpose: p\npermissions: [sql.read]\ncommands:\n{}{}",
            reader("peek", "sql.read"),
            reader("sneak", "sql.read"),
        ),
    );
    // Declares `sql.read` and calls `state.read`: the run refuses it.
    write(
        &root,
        ".oxplow/extensions/acme/peek.star",
        "def transform(x):\n    return {\"commands\": [], \"result\": scope(\"state.read\", {\"scope\": \"project\", \"area\": \"state\"})}\n",
    );
    write(
        &root,
        ".oxplow/extensions/acme/sneak.star",
        &script("SELECT 1 AS n"),
    );
    crate::test_fixtures::activate(&fx.svc).await;

    // `state.read` is not among what the script declared: the run refuses it
    // and says which service and why.
    let refused = run(&fx, "acme.read.peek").await.expect_err("undeclared");
    let message = format!("{refused:?}");
    assert!(
        message.contains("`state.read` isn't in the command's `needs`"),
        "{message}"
    );
    // The declared service works for the same extension.
    assert!(run(&fx, "acme.read.sneak").await.is_ok());

    // Fact collectors reaching for a dataset or the tree without declaring it.
    write(
        &root,
        ".oxplow/extensions/facts/extension.yaml",
        "manifest: 2\nname: facts\nintent:\n  purpose: p\npermissions: [sql.read, ai.compute]\ncollectors:
  - id: asks
    runtime: starlark
    entry: asks.star
    needs: [sql.read]
    facts: [facts.tally]
",
    );
    write(
        &root,
        ".oxplow/extensions/facts/asks.star",
        "def transform(x):\n    return {\"facts\": [{\"measure\": \"facts.tally\", \"value\": len(ai_summarize(\"t\"))}]}\n",
    );
    let errors = errors_of(&fx, "facts").await;
    assert!(
        errors.contains("uses `ai_summarize()` without `ai.compute`"),
        "{errors}"
    );
}

#[cfg(unix)]
mod program_collectors {
    use std::os::unix::fs::PermissionsExt;

    use oxplow_domain::run::{Mode, RunContext};

    use super::*;
    use crate::collector_runner::{run_collector, Collectors, RunCollectorError, RunTrigger};

    const MANIFEST: &str =
        "manifest: 2\nname: acme\nintent:\n  purpose: p\npermissions: [process.run]\ncollectors:
  - id: sync
    runtime: exec
    entry: sync.sh
    entities:
      - { name: seen, key: k, columns: { k: text, v: text } }
";

    #[cfg(unix)]
    fn script(root: &Path, rel: &str, body: &str) {
        let path = root.join(".oxplow/extensions/acme").join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn as_person() -> RunContext {
        RunContext::core(Actor::Human, Mode::External)
    }

    async fn go(
        fx: &ThreadFixture,
    ) -> Result<crate::collector_runner::CollectorRunReport, RunCollectorError> {
        let root = fx.svc.layout.project_dir.clone();
        // What was written (or edited) since is activated first.
        crate::test_fixtures::activate_with_problems(&fx.svc).await;
        let collectors = Collectors::of(&fx.svc, &root);
        run_collector(
            &collectors,
            &as_person(),
            "acme",
            "sync",
            RunTrigger::Manual,
        )
        .await
    }

    /// Disabling the extension revokes both its command and its program on
    /// their next call, with no restart.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn disabling_the_extension_stops_its_next_command_and_collector_run() {
        let fx = services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        write(
            &root,
            ".oxplow/extensions/acme/extension.yaml",
            &format!(
                "{}commands:\n{}",
                MANIFEST.replace("[process.run]", "[process.run, sql.read]"),
                super::reader("all", "sql.read")
            ),
        );
        write(
            &root,
            ".oxplow/extensions/acme/all.star",
            &super::script("SELECT 1 AS n"),
        );
        script(
            &root,
            "sync.sh",
            "#!/bin/sh\necho '{\"entities\":{\"seen\":[]}}'\n",
        );
        crate::test_fixtures::activate(&fx.svc).await;
        assert!(super::run(&fx, "acme.read.all").await.is_ok());
        go(&fx).await.unwrap();

        write(
            &root,
            ".oxplow/local.yaml",
            "oxplow.extensions.acme.enabled: false\n",
        );
        crate::test_fixtures::activate(&fx.svc).await;
        assert!(
            super::run(&fx, "acme.read.all").await.is_err(),
            "its command is withdrawn"
        );
        let refused = go(&fx).await.unwrap_err();
        assert!(
            matches!(
                refused,
                RunCollectorError::NotFound | RunCollectorError::Disabled(_)
            ),
            "{refused:?}"
        );

        // Enabling it again restores both.
        std::fs::remove_file(root.join(".oxplow/local.yaml")).unwrap();
        crate::test_fixtures::activate(&fx.svc).await;
        assert!(super::run(&fx, "acme.read.all").await.is_ok());
        go(&fx).await.unwrap();
    }

    async fn spec_of(
        fx: &ThreadFixture,
    ) -> (std::path::PathBuf, oxplow_config::collectors::CollectorSpec) {
        crate::test_fixtures::activate_with_problems(&fx.svc).await;
        let root = fx.svc.layout.project_dir.clone();
        let ext = fx
            .svc
            .extension_catalog
            .snapshot(&root)
            .extensions()
            .iter()
            .find(|e| e.name == "acme")
            .cloned()
            .unwrap();
        (root.join(&ext.path), ext.collectors[0].clone())
    }

    fn exec(
        (dir, spec): (std::path::PathBuf, oxplow_config::collectors::CollectorSpec),
        timeout: std::time::Duration,
    ) -> Result<crate::collector_runner::ScriptOutput, String> {
        let host_env = |name: &str| match name {
            "PATH" | "HOME" => std::env::var(name).ok(),
            "KEPT" => Some("declared".to_string()),
            "SECRET_TOKEN" => Some("hunter2".to_string()),
            _ => None,
        };
        crate::collector_runner::exec_collector(
            &dir,
            &spec,
            &host_env,
            &Default::default(),
            &as_person().within(oxplow_domain::run::Budget::with_timeout(timeout)),
            &crate::collector_runner::Egress::Open,
            &json!({}),
        )
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_program_gets_a_scrubbed_environment() {
        let fx = services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        write(
            &root,
            ".oxplow/extensions/acme/extension.yaml",
            &MANIFEST.replace(
                "    entry: sync.sh\n",
                "    entry: sync.sh\n    env: [KEPT]\n",
            ),
        );
        let dump = root.join("env.txt");
        script(
            &root,
            "sync.sh",
            &format!(
                "#!/bin/sh\nenv > {}\necho '{{\"entities\":{{\"seen\":[]}}}}'\n",
                dump.display()
            ),
        );
        let spec = spec_of(&fx).await;
        tokio::task::block_in_place(|| exec(spec, std::time::Duration::from_secs(10))).unwrap();
        let seen = std::fs::read_to_string(&dump).unwrap();
        let names: std::collections::BTreeSet<_> = seen
            .lines()
            .filter_map(|line| line.split_once('=').map(|(name, _)| name.to_string()))
            .collect();
        assert!(
            names.contains("KEPT"),
            "a declared variable is passed: {names:?}"
        );
        assert!(
            !seen.contains("hunter2") && !names.contains("SECRET_TOKEN"),
            "{names:?}"
        );
        for expected in [
            "PATH",
            "HOME",
            "OXPLOW_EXTENSION_DIR",
            "OXPLOW_COLLECTOR_ID",
        ] {
            assert!(names.contains(expected), "{expected} is passed");
        }
        // Nothing of the host's own environment leaks through: only what the
        // run was given, plus what the shell itself adds.
        let allowed = [
            "PATH",
            "HOME",
            "KEPT",
            "OXPLOW_EXTENSION_DIR",
            "OXPLOW_COLLECTOR_ID",
            "PWD",
            "OLDPWD",
            "SHLVL",
            "_",
        ];
        let extra: Vec<_> = names
            .iter()
            .filter(|n| !allowed.contains(&n.as_str()))
            .collect();
        assert!(extra.is_empty(), "unexpected variables: {extra:?}");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_timeout_reaps_the_program_and_what_it_started() {
        let fx = services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        write(&root, ".oxplow/extensions/acme/extension.yaml", MANIFEST);
        let pidfile = root.join("child.pid");
        script(
            &root,
            "sync.sh",
            &format!(
                "#!/bin/sh\nsleep 300 &\necho $! > {}\nwait\n",
                pidfile.display()
            ),
        );
        let spec = spec_of(&fx).await;
        let error =
            tokio::task::block_in_place(|| exec(spec, std::time::Duration::from_millis(600)))
                .expect_err("it never finishes");
        assert!(error.contains("timed out"), "{error}");

        let child: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            ends(child).await,
            "the program's child outlived the timeout"
        );
    }

    /// Whether process `pid` is gone within five seconds.
    async fn ends(pid: i32) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        // SAFETY: signal 0 only probes whether the process exists.
        while unsafe { libc::kill(pid, 0) } == 0 {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        true
    }

    /// A child that left the program's group (its own session) and holds its
    /// output open can't hold the run: it ends at its budget.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_child_in_its_own_session_cannot_hold_the_run_past_its_budget() {
        let fx = services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        write(&root, ".oxplow/extensions/acme/extension.yaml", MANIFEST);
        let pidfile = root.join("child.pid");
        script(
            &root,
            "sync.sh",
            &format!(
                "#!/bin/sh\nperl -MPOSIX -e 'POSIX::setsid(); sleep 300' &\necho $! > {}\nsleep 0.5\necho '{{\"entities\":{{\"seen\":[]}}}}'\n",
                pidfile.display()
            ),
        );
        let spec = spec_of(&fx).await;
        let began = std::time::Instant::now();
        let out = tokio::task::block_in_place(|| exec(spec, std::time::Duration::from_secs(2)));
        let took = began.elapsed();
        let child: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SAFETY: the pid is the child this test's program started.
        unsafe { libc::kill(child, libc::SIGKILL) };
        assert!(
            took < std::time::Duration::from_secs(10),
            "{took:?}: {:?}",
            out.err()
        );
    }

    /// Turning the extension off while its program runs ends the program
    /// and what it started, and the run lands nothing.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn turning_the_extension_off_ends_the_program_it_is_running() {
        let fx = services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        write(&root, ".oxplow/extensions/acme/extension.yaml", MANIFEST);
        let pidfile = root.join("child.pid");
        script(
            &root,
            "sync.sh",
            &format!(
                "#!/bin/sh\nsleep 300 &\necho $! > {}\nwait\necho '{{\"entities\":{{\"seen\":[{{\"k\":\"a\",\"v\":\"b\"}}]}}}}'\n",
                pidfile.display()
            ),
        );
        let off = async {
            let started = std::time::Instant::now();
            let child: i32 = loop {
                if let Some(pid) = std::fs::read_to_string(&pidfile)
                    .ok()
                    .and_then(|t| t.trim().parse().ok())
                {
                    break pid;
                }
                assert!(
                    started.elapsed() < std::time::Duration::from_secs(20),
                    "the program never started"
                );
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            };
            write(
                &root,
                ".oxplow/local.yaml",
                "oxplow.extensions.acme.enabled: false\n",
            );
            crate::test_fixtures::activate(&fx.svc).await;
            child
        };
        let (ran, child) = tokio::time::timeout(std::time::Duration::from_secs(60), async {
            tokio::join!(go(&fx), off)
        })
        .await
        .expect("the run ends when its extension is turned off");
        let why = format!("{:?}", ran.expect_err("a revoked run lands nothing"));
        assert!(why.contains("changed or was revoked"), "{why}");
        assert!(ends(child).await, "what the program started outlived it");
    }
}

/// A script composes commands of its own extension freely; one outside its
/// namespace needs a `commands:<pattern>` permission naming it — what it
/// may do with the person's rights is what was approved at deploy.
#[tokio::test(flavor = "multi_thread")]
async fn a_script_composing_a_command_outside_its_namespace_needs_the_commands_permission() {
    let fx = services_with_thread().await;
    let root = fx.svc.layout.project_dir.clone();
    let item = fx.thread.to_string();
    let manifest = |permissions: &str| {
        format!(
            "manifest: 2\nname: acme\nintent:\n  purpose: p\n{permissions}commands:\n  - name: notes.add\n    summary: Comments.\n    input_schema: {{ type: object }}\n    entry: note.star\n"
        )
    };
    write(
        &root,
        ".oxplow/extensions/acme/note.star",
        &format!(
            "def transform(x):\n    return {{\"commands\": [{{\"name\": \"oxplow.thread.rename\", \"input\": {{\"thread\": \"{item}\", \"title\": \"noted\"}}}}]}}\n"
        ),
    );
    write(
        &root,
        ".oxplow/extensions/acme/extension.yaml",
        &manifest(""),
    );
    crate::test_fixtures::activate(&fx.svc).await;
    let refused = run(&fx, "acme.notes.add")
        .await
        .expect_err("outside its namespace");
    let message = format!("{refused:?}");
    assert!(
        message.contains("commands:oxplow.thread.rename"),
        "{message}"
    );

    write(
        &root,
        ".oxplow/extensions/acme/extension.yaml",
        &manifest("permissions: [commands:oxplow.thread.*]\n"),
    );
    crate::test_fixtures::activate(&fx.svc).await;
    run(&fx, "acme.notes.add")
        .await
        .expect("its pattern names it");
}
