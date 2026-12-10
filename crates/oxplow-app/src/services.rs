//! The services a script's run is given (`.context/extensions-permissions.md`
//! "Services"): each service its script uses decided on its run — its mode,
//! what it declares, its authority — and the hosts built for those it may
//! use. Every host that runs an extension's script prepares it here:
//! collectors (entity and fact), commands, effects. None builds its own.

use std::collections::HashMap;
use std::sync::Arc;

use oxplow_domain::events::Anchors;
use oxplow_domain::grant::Decision;
use oxplow_domain::run::RunContext;
use oxplow_script::workers::{ScriptRun, Serve};

/// A captured tree: repo-relative path → its text.
pub type Tree = Arc<HashMap<String, String>>;

/// Where a run's tree is read from.
#[async_trait::async_trait]
pub trait TreeSource: Send + Sync {
    /// The tree of the snapshot `anchors` names, else of its stream's
    /// latest snapshot, else of the primary stream's.
    async fn tree(&self, anchors: &Anchors) -> Result<Tree, String>;
}

/// Where a caller's run gets its tree.
#[derive(Clone)]
pub enum Trees {
    /// The run's anchors say which, read when the script uses it.
    From(Arc<dyn TreeSource>),
    /// This one: a fact collector's sweep, or an example's fixture.
    Fixed(Tree),
}

/// What a caller can give its scripts: each service a script may be
/// allowed is built from these.
#[derive(Clone)]
pub struct Sources {
    pub tree: Option<Trees>,
    /// A model, asked as the caller named here (`oxplow:oxplow/collector?collector=<owner>/<id>`),
    /// each answer recorded on the run.
    pub ai: Option<(Arc<crate::ai_compute::AiCompute>, String)>,
    /// Where `change_diff` (`tree.read`) reads a change's lines.
    pub changes: Option<Arc<dyn oxplow_script::ChangeDiffSource>>,
    /// The languages the enabled extensions declare: what the parsing
    /// builtins (`ast_query`, `code_metrics`, `source_files`, …) parse
    /// with. Not a permission: every run is given them, so a caller names
    /// the set when it makes its sources ([`Sources::new`]).
    pub languages: Arc<oxplow_code_metrics::Languages>,
}

impl Sources {
    /// Sources with nothing to give but the language `languages` (the
    /// active set, `svc.languages.current()`), which every run gets.
    pub fn new(languages: Arc<oxplow_code_metrics::Languages>) -> Self {
        Self {
            tree: None,
            ai: None,
            changes: None,
            languages,
        }
    }

    pub fn with_tree(mut self, tree: Trees) -> Self {
        self.tree = Some(tree);
        self
    }

    pub fn with_changes(mut self, changes: Arc<dyn oxplow_script::ChangeDiffSource>) -> Self {
        self.changes = Some(changes);
        self
    }

    pub fn with_ai(mut self, ai: Arc<crate::ai_compute::AiCompute>, caller: String) -> Self {
        self.ai = Some((ai, caller));
        self
    }
}

/// What a script's run was given.
pub struct Given {
    pub tree: Option<Tree>,
    pub ai: Option<Arc<dyn oxplow_script::AiOracle>>,
    /// `change_diff`, read through the run's path bounds.
    pub changes: Option<Arc<dyn oxplow_script::ChangeDiffSource>>,
    /// Its `scope(…)` calls are served, each decided as it
    /// is called against `needs` (`scope_calls::Calls`).
    pub scopes: bool,
    /// What the script declares, and its kind implies.
    pub needs: Vec<String>,
    /// What the parsing builtins parse with ([`Sources::languages`]).
    pub languages: Arc<oxplow_code_metrics::Languages>,
}

impl std::fmt::Debug for Given {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Given")
            .field("tree", &self.tree.as_ref().map(|t| t.len()))
            .field("ai", &self.ai.is_some())
            .field("changes", &self.changes.is_some())
            .field("scopes", &self.scopes)
            .field("needs", &self.needs)
            .finish()
    }
}

impl Given {
    /// `script_run` with these services, its scope calls answered by
    /// `serve` (a caller that serves none has none to give).
    pub fn onto<'a>(
        self,
        mut script_run: ScriptRun<'a>,
        serve: Option<&'a mut Serve<'a>>,
    ) -> ScriptRun<'a> {
        if let Some(tree) = self.tree {
            script_run = script_run.with_tree(tree);
        }
        if let Some(ai) = self.ai {
            script_run = script_run.with_ai(ai);
        }
        if let Some(changes) = self.changes {
            script_run = script_run.with_change_diff(changes);
        }
        script_run = script_run.with_languages(self.languages);
        if let Some(serve) = serve.filter(|_| self.scopes) {
            script_run = script_run.with_scope(serve);
        }
        script_run
    }
}

/// The services a script may be given, decided ([`decide`]) and not yet
/// built.
#[derive(Debug, Default)]
pub struct Wanted {
    /// The builtin that wants the tree, a model.
    tree: Option<&'static str>,
    /// `change_diff`, which `tree.read` allows and reads a change, not the tree.
    changes: Option<&'static str>,
    ai: Option<&'static str>,
    ai_discover: Option<&'static str>,
    scopes: bool,
    needs: Vec<String>,
}

/// Decide each service Starlark `script` uses on `run`: refused when the
/// run's mode can't use it, when `needs` (what it declares, and what its
/// kind implies) doesn't name it, or when its authority denies it. A
/// Callable scope services are decided as each call is made (`scope_calls::Calls`); the
/// others here, recorded on the run either way.
pub fn decide(run: &RunContext, script: &str, needs: &[String]) -> Result<Wanted, String> {
    let mut wanted = Wanted {
        needs: needs.to_vec(),
        ..Wanted::default()
    };
    for builtin in oxplow_script::uses::builtins_used(script) {
        let service =
            oxplow_domain::service::service_of_builtin(builtin).expect("a service builtin");
        let scope = service.scope;
        let declared = oxplow_domain::service::declares(needs, scope);
        if builtin == "scope" {
            if !oxplow_domain::service::CALLABLE
                .iter()
                .any(|scope| oxplow_domain::service::declares(needs, scope))
            {
                return Err(oxplow_domain::service::undeclared(builtin));
            }
            wanted.scopes = true;
            continue;
        }
        let slot = match scope {
            "tree.read" if builtin == "change_diff" => &mut wanted.changes,
            "tree.read" => &mut wanted.tree,
            "ai.compute" => &mut wanted.ai,
            "ai.discover" => &mut wanted.ai_discover,
            other => unreachable!("a service without a host: {other}"),
        };
        if slot.is_some() {
            continue;
        }
        let decision = run.decide_service(scope);
        if !service.modes.contains(&run.mode()) {
            let Decision::Denied(why) = decision else {
                unreachable!("a mode that can't use it is denied")
            };
            return Err(format!("`{builtin}()`: {why}"));
        }
        if !declared {
            return Err(oxplow_domain::service::undeclared(builtin));
        }
        if let Decision::Denied(why) = decision {
            return Err(format!("`{builtin}()` was refused `{scope}`: {why}"));
        }
        *slot = Some(builtin);
    }
    Ok(wanted)
}

impl Wanted {
    /// The hosts for what it may use, built from `sources` for `run`.
    pub async fn build(self, run: &RunContext, sources: &Sources) -> Result<Given, String> {
        run.check_authority()?;
        let tree = match (self.tree, &sources.tree) {
            (None, _) => None,
            (Some(_), Some(Trees::Fixed(tree))) => Some(tree.clone()),
            (Some(_), Some(Trees::From(source))) => Some(source.tree(run.anchors()).await?),
            (Some(builtin), None) => return Err(unavailable(builtin, "tree.read")),
        };
        let tree = tree.map(|tree| {
            if run.has_path_bounds() {
                Arc::new(
                    tree.iter()
                        .filter(|(path, _)| run.permits_path(path))
                        .map(|(path, text)| (path.clone(), text.clone()))
                        .collect(),
                )
            } else {
                tree
            }
        });
        let changes: Option<Arc<dyn oxplow_script::ChangeDiffSource>> =
            match (self.changes, &sources.changes) {
                (None, _) => None,
                (Some(_), Some(source)) => Some(if run.has_path_bounds() {
                    Arc::new(crate::change_diff::Bounded {
                        inner: source.clone(),
                        run: run.clone(),
                    })
                } else {
                    source.clone()
                }),
                (Some(builtin), None) => return Err(unavailable(builtin, "tree.read")),
            };
        let ai_scope = if self.ai.is_some() {
            "ai.compute"
        } else {
            "ai.discover"
        };
        let ai: Option<Arc<dyn oxplow_script::AiOracle>> =
            match (self.ai.or(self.ai_discover), &sources.ai) {
                (None, _) => None,
                (Some(_), Some((compute, caller))) => {
                    Some(Arc::new(crate::ai_compute::CollectorOracle::new(
                        compute.clone(),
                        caller.clone(),
                        run.clone(),
                    )))
                }
                (Some(builtin), None) => return Err(unavailable(builtin, ai_scope)),
            };
        Ok(Given {
            tree,
            ai,
            changes,
            scopes: self.scopes,
            needs: self.needs,
            languages: sources.languages.clone(),
        })
    }

    /// The hosts for a caller with no tree or model to give: its scopes,
    /// and the language set every run gets.
    pub fn scopes_only(
        self,
        languages: Arc<oxplow_code_metrics::Languages>,
    ) -> Result<Given, String> {
        if let Some(builtin) = self.tree.or(self.changes) {
            return Err(unavailable(builtin, "tree.read"));
        }
        if let Some(builtin) = self.ai {
            return Err(unavailable(builtin, "ai.compute"));
        }
        if let Some(builtin) = self.ai_discover {
            return Err(unavailable(builtin, "ai.discover"));
        }
        Ok(Given {
            tree: None,
            ai: None,
            changes: None,
            scopes: self.scopes,
            needs: self.needs,
            languages,
        })
    }
}

/// [`decide`], then [`Wanted::build`].
pub async fn prepare(
    run: &RunContext,
    script: &str,
    needs: &[String],
    sources: &Sources,
) -> Result<Given, String> {
    decide(run, script, needs)?.build(run, sources).await
}

fn unavailable(builtin: &str, scope: &str) -> String {
    format!("`{builtin}()`: `{scope}` isn't available where this script runs")
}

/// Whether Starlark `script` declares each service it uses: `needs`
/// names it, and `may` (the kind's rule — a composing script never asks a
/// model) allows it. What a loader checks, so a script fails at load
/// rather than on its first call.
pub fn check_uses(
    script: &str,
    needs: &[String],
    may: impl Fn(&str) -> Result<(), String>,
) -> Result<(), String> {
    for builtin in oxplow_script::uses::builtins_used(script) {
        if builtin == "scope" {
            let declared: Vec<_> = oxplow_domain::service::CALLABLE
                .iter()
                .filter(|scope| oxplow_domain::service::declares(needs, scope))
                .collect();
            if !declared.is_empty() {
                for scope in declared {
                    may(scope).map_err(|e| format!("uses `{builtin}()`: {e}"))?;
                }
                continue;
            }
        }
        let scope = oxplow_domain::service::service_of_builtin(builtin)
            .expect("a service builtin")
            .scope;
        may(scope).map_err(|e| format!("uses `{builtin}()`: {e}"))?;
        if !oxplow_domain::service::declares(needs, scope) {
            return Err(format!(
                "uses `{builtin}()` without `{scope}` in its `needs` — fix: add `{scope}` to \
                 `needs`"
            ));
        }
    }
    Ok(())
}

/// One script of an extension and the services it uses or declares:
/// what `oxplow extension check --services` prints.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ScriptServices {
    /// What runs it: `collector \`paths\``, `command \`note.sum\``.
    pub script: String,
    /// Its file, in the extension folder.
    pub entry: String,
    pub services: Vec<ServiceUse>,
}

/// One service of a script.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ServiceUse {
    pub scope: String,
    /// `declared` in its `needs`, `implied` by its kind, or `undeclared`.
    pub declared: Declared,
    /// Its script names one of the service's builtins.
    pub used: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum Declared {
    Declared,
    Implied,
    Undeclared,
}

/// The services each Starlark script of `ext` uses or declares, in
/// manifest order: collectors, commands, effects, policies. `read` gives
/// one of its files by its path in the extension folder (a collector's
/// script isn't kept on its spec): the project's copy, or a candidate's
/// under review.
pub fn of_extension(
    ext: &crate::extension::extensions::Extension,
    read: &dyn Fn(&str) -> Option<String>,
) -> Vec<ScriptServices> {
    use oxplow_config::collectors::CollectorRuntime;
    let mut out = Vec::new();
    let mut push =
        |script: String, entry: &str, text: &str, declared: &[String], needs: &[String]| {
            let mut used = oxplow_script::uses::services_used(text);
            if oxplow_script::uses::builtins_used(text).contains("scope") {
                let declared_callable: Vec<_> = oxplow_domain::service::CALLABLE
                    .iter()
                    .filter(|scope| oxplow_domain::service::declares(needs, scope))
                    .copied()
                    .collect();
                if !declared_callable.is_empty() {
                    used.remove("sql.read");
                    used.extend(declared_callable);
                }
            }
            let services = oxplow_domain::service::SERVICES
                .iter()
                .filter(|s| {
                    used.contains(s.scope) || oxplow_domain::service::declares(needs, s.scope)
                })
                .map(|s| ServiceUse {
                    scope: s.scope.to_string(),
                    declared: if oxplow_domain::service::declares(declared, s.scope) {
                        Declared::Declared
                    } else if oxplow_domain::service::declares(needs, s.scope) {
                        Declared::Implied
                    } else {
                        Declared::Undeclared
                    },
                    used: used.contains(s.scope),
                })
                .collect();
            out.push(ScriptServices {
                script,
                entry: entry.to_string(),
                services,
            });
        };
    for c in &ext.collectors {
        let Some(entry) = c
            .entry
            .as_deref()
            .filter(|_| c.runtime == CollectorRuntime::Starlark)
        else {
            continue;
        };
        let text = read(entry).unwrap_or_default();
        let needs = collector_needs(c, Some(&text));
        push(
            format!("collector `{}`", c.id),
            entry,
            &text,
            &c.needs,
            &needs,
        );
    }
    for c in &ext.commands {
        if let crate::extension::extension_commands::CommandHandler::Script { entry, script } =
            &c.handler
        {
            push(
                format!("command `{}`", c.name),
                entry,
                script,
                &c.needs,
                &c.needs,
            );
        }
    }
    for e in &ext.effects {
        push(
            format!("effect `{}`", e.id),
            &e.entry,
            &e.script,
            &e.needs,
            &e.needs,
        );
    }
    out
}

/// A Starlark collector's needs: what it declares, and what its kind
/// implies — a fact collector reads the tree, an entity collector that
/// asks a model uses `ai.compute`.
pub fn collector_needs(
    spec: &oxplow_config::collectors::CollectorSpec,
    script: Option<&str>,
) -> Vec<String> {
    let mut needs = spec.service_needs();
    if spec.input.is_some() && !oxplow_domain::service::declares(&needs, "sql.read") {
        needs.push("sql.read".into());
    }
    let entity = spec.facts.is_empty()
        && spec.runtime == oxplow_config::collectors::CollectorRuntime::Starlark;
    if entity
        && script.is_some_and(oxplow_script::ai::calls_ai)
        && !needs.iter().any(|n| n == "ai.compute")
    {
        needs.push("ai.compute".into());
    }
    needs
}

/// Read an explicitly configured project input without following links out
/// of its checkout. This is a host input, not a script filesystem service.
pub(crate) fn project_file(root: &std::path::Path, rel: &str) -> Result<Option<String>, String> {
    if !oxplow_domain::service::valid_path(rel) {
        return Err("project file path must be relative without traversal".into());
    }
    let base = root.canonicalize().map_err(|e| e.to_string())?;
    let path = match root.join(rel).canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    if !path.starts_with(base) {
        return Err("project input resolves outside its checkout".into());
    }
    std::fs::read_to_string(path)
        .map(Some)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxplow_domain::grant::{Decided, Enforcement, GrantRequest, Need};
    use oxplow_domain::run::{Authority, Mode};
    use oxplow_domain::Actor;

    /// A run of a contribution that declared `scopes`.
    fn run(mode: Mode, scopes: &[&str]) -> RunContext {
        RunContext::core(Actor::System, mode).authorized(Authority {
            declared: GrantRequest {
                scopes: scopes.iter().map(|s| s.to_string()).collect(),
                ..GrantRequest::default()
            },
            grant: oxplow_domain::grant::Grant::from_permissions(
                "acme",
                &oxplow_domain::permissions::Permissions {
                    sql: Some(oxplow_domain::permissions::SqlAccess::Read),
                    files: Some(oxplow_domain::permissions::FilesAccess::Read),
                    ai: true,
                    ..Default::default()
                },
            ),
            enforcement: Enforcement { hosts: true },
        })
    }

    fn needs(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    const FILES: &str = "def transform(x):\n    return files('**')\n";
    const ASKS: &str = "def transform(x):\n    return ai_summarize('t')\n";

    /// A pure run — a composing script — can't ask a model, declared or
    /// not, and the refusal names the mode and lands on the run.
    #[test]
    fn a_pure_run_cant_ask_a_model() {
        let r = run(Mode::Pure, &["ai.compute"]);
        let err = decide(&r, ASKS, &needs(&["ai.compute"])).unwrap_err();
        assert!(
            err.starts_with("`ai_summarize()`: a pure run can't use `ai.compute`"),
            "{err}"
        );
        assert!(matches!(
            r.decisions().as_slice(),
            [Decided { need: Need::Scope(s), decision: Decision::Denied(_) }] if s == "ai.compute"
        ));
    }

    /// A service the script uses but doesn't declare is refused with the
    /// need it lacks, even on a run with no authority to check it.
    #[test]
    fn a_used_service_must_be_declared() {
        for r in [
            run(Mode::External, &[]),
            RunContext::core(Actor::System, Mode::External),
        ] {
            assert_eq!(
                decide(&r, FILES, &[]).unwrap_err(),
                "`files()` needs `tree.read` in this script's `needs`"
            );
        }
        let sql = "def transform(x):\n    return scope('sql.read', {'sql': 'SELECT 1'})\n";
        assert_eq!(
            decide(&run(Mode::Pure, &[]), sql, &[]).unwrap_err(),
            "`scope()` needs `sql.read` in this script's `needs`"
        );
    }

    /// A declared, allowed service is built from what the caller has; a
    /// caller with none to give says so.
    #[tokio::test]
    async fn an_allowed_service_is_built_from_the_callers_sources() {
        let r = run(Mode::External, &["tree.read"]);
        let tree: Tree = Arc::new([("a.rs".to_string(), "fn a() {}".to_string())].into());
        let given = prepare(
            &r,
            FILES,
            &needs(&["tree.read"]),
            &Sources::new(Default::default()).with_tree(Trees::Fixed(tree.clone())),
        )
        .await
        .unwrap();
        assert_eq!(given.tree, Some(tree));
        assert!(given.ai.is_none() && !given.scopes);
        let err = prepare(
            &r,
            FILES,
            &needs(&["tree.read"]),
            &Sources::new(Default::default()),
        )
        .await
        .unwrap_err();
        assert_eq!(
            err,
            "`files()`: `tree.read` isn't available where this script runs"
        );
        assert_eq!(
            r.decisions()
                .iter()
                .map(|d| d.decision.clone())
                .collect::<Vec<_>>(),
            [Decision::Allowed, Decision::Allowed]
        );
    }

    /// `tree.read:<path>` bounds both what `files()` sees and what
    /// `change_diff` says: no file outside it, not even by name in what the
    /// call left out.
    #[tokio::test]
    async fn a_bounded_tree_read_bounds_the_tree_and_a_changes_diff() {
        struct Change;
        impl oxplow_script::ChangeDiffSource for Change {
            fn change_diff(
                &self,
                _: i64,
                _: Option<Vec<String>>,
            ) -> Result<serde_json::Value, String> {
                Ok(serde_json::json!({
                    "files": [{ "path": "src/a.rs" }, { "path": "src2/b.rs" }],
                    "rest": ["src/c.rs", "secret.txt"],
                    "too_large": ["secret.bin", "src/d.rs"],
                }))
            }
        }
        let tree: Tree = Arc::new(
            ["src/a.rs", "src2/b.rs", "secret.txt", "src/x:y.rs"]
                .map(|p| (p.to_string(), String::new()))
                .into(),
        );
        let given = prepare(
            &run(Mode::External, &["tree.read:src/"]),
            "def transform(x):\n    return [files('**'), change_diff(1)]\n",
            &needs(&["tree.read:src/"]),
            &Sources::new(Default::default())
                .with_tree(Trees::Fixed(tree))
                .with_changes(Arc::new(Change)),
        )
        .await
        .unwrap();
        assert_eq!(
            given.tree.unwrap().keys().collect::<Vec<_>>(),
            ["src/a.rs"],
            "the rest is hidden"
        );
        assert_eq!(
            given.changes.unwrap().change_diff(1, None).unwrap(),
            serde_json::json!({
                "files": [{ "path": "src/a.rs" }],
                "rest": ["src/c.rs"],
                "too_large": ["src/d.rs"],
            })
        );
    }

    /// The reference's Services table, from the services' table: the two
    /// can't drift. `OXPLOW_BLESS=1` rewrites it.
    #[test]
    fn the_reference_lists_every_service() {
        let mut table = String::from(
            "| `needs` | What it gives | Builtins | In a script that composes |\n|---|---|---|---|\n",
        );
        for s in oxplow_domain::service::SERVICES {
            let builtins = s
                .builtins
                .iter()
                .map(|b| format!("`{b}`"))
                .collect::<Vec<_>>()
                .join(", ");
            let who = if s.modes.contains(&Mode::Pure) {
                "yes"
            } else {
                "no"
            };
            table.push_str(&format!(
                "| `{}` | {} | {builtins} | {who} |\n",
                s.scope,
                s.summary.split_whitespace().collect::<Vec<_>>().join(" ")
            ));
        }
        crate::test_fixtures::generated_section("docs/reference/extensions.md", "services", &table);
    }

    /// What the script declares but its grant doesn't cover is refused,
    /// with the grant's reason.
    #[test]
    fn a_service_outside_the_grant_is_refused() {
        let err = decide(&run(Mode::External, &[]), FILES, &needs(&["tree.read"])).unwrap_err();
        assert_eq!(err, "`files()` was refused `tree.read`: not declared");
    }

    /// The script `ast_query`s Rust text and says how many functions it found.
    const PARSES_RUST: &str = "def transform(x):\n    return {\"skip\": str(len(ast_query(\"fn a() {}\\nfn b() {}\\n\", \"rust\", \"(function_item) @f\")))}\n";

    /// Every path that builds a script run's services gives it the language
    /// set: an effect's script (`effects::run_over`) parses Rust when the
    /// set has it, and the same script is refused when the set is empty.
    #[tokio::test]
    async fn a_script_run_parses_with_the_set_its_sources_name() {
        let layer = crate::sql_gateway::SqlGateway::new(oxplow_db::Database::in_memory());
        let run = |languages: std::sync::Arc<oxplow_code_metrics::Languages>| {
            let layer = layer.clone();
            async move {
                crate::effects::run_over(
                    &layer,
                    &crate::run_context::for_dry_run(),
                    &[],
                    PARSES_RUST,
                    serde_json::json!({}),
                    None,
                    &Sources::new(languages),
                )
                .await
            }
        };
        let shipped = std::sync::Arc::new(crate::extension::language_set::shipped());
        assert_eq!(
            run(shipped).await.unwrap(),
            crate::effects::Reaction::Skip("2".into())
        );
        let none = run(Default::default()).await;
        assert!(
            none.as_ref().is_err() || none == Ok(crate::effects::Reaction::Skip("0".into())),
            "no language set parses nothing: {none:?}"
        );
    }

    /// A collector's dry run (a review's) parses with the set it is given.
    #[tokio::test]
    async fn a_collectors_dry_run_parses_with_the_set_it_is_given() {
        let layer = crate::sql_gateway::SqlGateway::new(oxplow_db::Database::in_memory());
        let v: serde_yaml::Value = serde_yaml::from_str(
            "- { id: parse, runtime: starlark, entry: p.star, on: start, sync: replace, entities: [{ name: n, key: k, columns: { k: int } }] }",
        )
        .unwrap();
        let (specs, errors) = oxplow_config::collectors::parse_collectors(
            &oxplow_config::collectors::Declarer::own("x"),
            &v,
            &|_| true,
        );
        assert!(errors.is_empty(), "{errors:?}");
        let script = "def transform(input):\n    return {\"entities\": {\"n\": [{\"k\": len(ast_query(\"fn a() {}\\n\", \"rust\", \"(function_item) @f\"))}]}}\n";
        let shipped = std::sync::Arc::new(crate::extension::language_set::shipped());
        match crate::collector_runner::dry_run_collector(
            &layer,
            &specs[0],
            Some(script.into()),
            None,
            None,
            shipped,
        )
        .await
        {
            crate::collector_runner::DryRun::Output(out) => {
                assert_eq!(out.entities["n"][0]["k"], 1)
            }
            other => panic!("{other:?}"),
        }
    }
}
