//! The programming languages the enabled extensions declare
//! (`languages:`, `.context/language-support.md`), as one set: what code
//! analysis, symbols, imports, duplication, merges, the script builtins
//! and the language-server suggestions parse and name files with. Core
//! names no language; a project's set is the packs it turned on.
//!
//! Built from the extensions of the generation at each activation and swapped
//! whole (`extension_activation`, beside the model registry), so a reader
//! holds one consistent set for as long as it works.

use std::sync::{Arc, RwLock};

use oxplow_code_metrics::{LanguageProblem, Languages};

use crate::extension::extensions::Extension;

/// The order a set is built in: foundation, the extensions that ship with
/// oxplow in their order, then the rest by name. The first to claim a name
/// or a file extension keeps it.
pub fn of(extensions: &[Extension]) -> (Languages, Vec<LanguageProblem>) {
    of_without(extensions, &Default::default())
}

/// The language contributions turned off on this machine (`contribution_health`
/// rows of kind `language`), by (namespace, language id).
pub type DisabledLanguages = std::collections::BTreeSet<(String, String)>;

/// The languages turned off on this machine, from `db`'s contribution health.
pub async fn turned_off(
    db: &oxplow_db::Database,
) -> Result<DisabledLanguages, oxplow_domain::DomainError> {
    Ok(oxplow_db::SqliteContributionHealthStore::new(db.clone())
        .list()
        .await?
        .into_iter()
        .filter(|r| r.kind == "language" && r.state == "disabled")
        .map(|r| (r.namespace, r.contribution))
        .collect())
}

/// [`of`] without the languages `disabled` names: turning one language
/// contribution off drops it from the set as turning its extension off would.
pub fn of_without(
    extensions: &[Extension],
    disabled: &DisabledLanguages,
) -> (Languages, Vec<LanguageProblem>) {
    let mut enabled: Vec<&Extension> = extensions
        .iter()
        .filter(|e| e.enabled && !e.languages.is_empty())
        .collect();
    let rank = |e: &Extension| {
        crate::bundled_extensions::BUNDLED
            .iter()
            .position(|b| b.name == e.name)
            .unwrap_or(usize::MAX)
    };
    enabled.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.name.cmp(&b.name)));
    let sources: Vec<_> = enabled
        .into_iter()
        .flat_map(|e| {
            e.languages
                .iter()
                .filter(|l| !disabled.contains(&(e.namespace.clone(), l.decl.id.clone())))
                .cloned()
                .collect::<Vec<_>>()
        })
        .collect();
    Languages::build(&sources)
}

/// The extensions an activation holds for their languages: one whose
/// language claims a name, alias, LSP id or file extension an earlier
/// extension's language holds (the order of [`of`]), by name, with a
/// `language.conflict` error naming the earlier. A language turned off on
/// this machine (`disabled`) holds nothing, so turning it off frees its
/// names. A language that doesn't build is its own extension's error at load.
pub(crate) fn conflicts(
    extensions: &[Extension],
    disabled: &DisabledLanguages,
) -> std::collections::BTreeMap<String, Vec<oxplow_domain::diagnostic::Diagnostic>> {
    let mut out: std::collections::BTreeMap<String, Vec<_>> = Default::default();
    let (_, problems) = of_without(extensions, disabled);
    for p in problems
        .into_iter()
        .filter(|p| p.message.contains("already belongs to another language"))
    {
        let Some(ext) = extensions.iter().find(|e| e.name == p.extension) else {
            continue;
        };
        out.entry(ext.name.clone()).or_default().push(
            oxplow_domain::diagnostic::Diagnostic::error(
                "language.conflict",
                format!(
                    "language `{}` can't be declared: {}",
                    p.language, p.message
                ),
            )
            .at("extension.yaml", None)
            .contribution(format!("{}/{}", ext.namespace, p.language))
            .fix("give it another id, alias or file extension, or turn off the language or the extension that holds them"),
        );
    }
    out
}

/// Every language the extensions that ship with oxplow declare, enabled or
/// not, read from their embedded files: what the SDK offers offline (the
/// metric scaffold's starters) when no project is running.
pub fn shipped() -> Languages {
    shipped_once().as_ref().clone()
}

/// [`shipped`], built once per process: the embedded files never change.
pub fn shipped_once() -> Arc<Languages> {
    static SET: std::sync::OnceLock<Arc<Languages>> = std::sync::OnceLock::new();
    SET.get_or_init(|| Arc::new(build_shipped())).clone()
}

fn build_shipped() -> Languages {
    let mut sources = Vec::new();
    for b in crate::bundled_extensions::BUNDLED {
        let Some(manifest) = b.file("extension.yaml") else {
            continue;
        };
        let Some(list) = serde_yaml::from_str::<serde_yaml::Value>(manifest)
            .ok()
            .and_then(|v| v.get("languages").cloned())
        else {
            continue;
        };
        let decls: Vec<oxplow_code_metrics::LanguageDecl> =
            serde_yaml::from_value(list).unwrap_or_default();
        for decl in decls {
            if let Ok(source) =
                oxplow_code_metrics::LanguageSource::read(b.name, true, decl, &|rel| {
                    b.bytes(rel).map(<[u8]>::to_vec)
                })
            {
                sources.push(source);
            }
        }
    }
    Languages::build(&sources).0
}

/// The project settings that turn on every shipped language pack (an
/// extension that ships with oxplow, may be turned off, and declares
/// languages), as `project.yaml` lines: for a test that parses code.
#[doc(hidden)]
pub fn every_pack_on_yaml() -> String {
    crate::bundled_extensions::BUNDLED
        .iter()
        .filter(|b| {
            !b.required
                && b.file("extension.yaml")
                    .is_some_and(|m| m.lines().any(|l| l.starts_with("languages:")))
        })
        .map(|b| format!("oxplow.extensions.{}.enabled: true\n", b.name))
        .collect()
}

/// Apply the file kinds as `v_file_kind_rule` has them now (the
/// foundation's, each enabled extension's, the project's own
/// `oxplow.files.kinds`): a `build-output` file is not tracked (the workspace
/// filter; when that moved, each stream's watch looks again, and its rescan
/// records what is now out as gone and what is back as there), and a
/// `build-output`, `generated`, `vendored` or `lockfile` one is out of the language set's
/// corpus.
pub async fn refresh_file_kinds(svc: &crate::Services) {
    // One at a time: a read of the rules and their setting run together, so
    // an older read can't be applied after a newer one (an activation and a
    // project restate at once).
    static REFRESHING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one_at_a_time = REFRESHING.lock().await;
    let rows = svc
        .db
        .read(|c| {
            let mut st = c
                .prepare(
                    "SELECT kind, glob, beside FROM v_file_kind_rule WHERE kind IN ('build-output', 'generated', 'vendored', 'lockfile') ORDER BY glob, beside",
                )
                .map_err(oxplow_db::map_sql_err)?;
            let rows = st
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })
                .map_err(oxplow_db::map_sql_err)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(oxplow_db::map_sql_err)
        })
        .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "reading the file kinds failed");
            return;
        }
    };
    let build_output = rows
        .iter()
        .filter(|(kind, _, _)| kind == "build-output")
        .map(|(_, glob, beside)| (glob.clone(), beside.clone()));
    if svc.build_output.set(build_output) {
        svc.snapshot_captures.refilter();
    }
    // A corpus matches paths by glob alone, with no look at the disk, so a
    // rule that needs a file beside what it names is left to the filter
    // above: what it names is not tracked, so no corpus holds it.
    svc.languages.set_excluded(
        rows.into_iter()
            .filter(|(_, _, beside)| beside.is_none())
            .map(|(_, glob, _)| glob)
            .collect(),
    );
}

/// The set the app reads, swapped whole when what runs changes.
#[derive(Clone, Default)]
pub struct LanguagesHandle(
    Arc<RwLock<Arc<Languages>>>,
    Arc<std::sync::atomic::AtomicBool>,
    /// The globs of the file kinds a corpus leaves out, kept
    /// across swaps of the set ([`LanguagesHandle::set_excluded`]).
    Arc<RwLock<Vec<String>>>,
);

impl LanguagesHandle {
    pub fn current(&self) -> Arc<Languages> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The editor's language id for `path`: its declaring language's
    /// `editor.monaco` when a language claims the extension, else core's
    /// highlighting fallback for undeclared ones.
    pub fn editor_language(&self, path: &str) -> Option<String> {
        self.current()
            .editor_id_for_path(path)
            .map(str::to_string)
            .or_else(|| {
                oxplow_domain::language_id::highlighting_fallback_for_path(path).map(str::to_string)
            })
    }

    /// oxplow's shipped packs' languages, for a test.
    #[cfg(test)]
    pub fn shipped() -> Self {
        let handle = Self::default();
        handle.swap(oxplow_code_metrics::for_tests::shipped());
        handle
    }

    pub fn swap(&self, languages: Languages) {
        // The set's lock first, then the globs': `set_excluded` takes them in
        // the same order, so neither overwrites the other's half.
        let mut current = self.0.write().unwrap_or_else(|e| e.into_inner());
        let excluded = self.2.read().unwrap_or_else(|e| e.into_inner()).clone();
        *current = Arc::new(languages.with_excluded(excluded));
    }

    /// The files a corpus leaves out (the `build-output`, `generated`,
    /// `vendored` and `lockfile` file kinds' globs): carried by the set, so a script worker is told them with it.
    pub fn set_excluded(&self, globs: Vec<String>) {
        let mut current = self.0.write().unwrap_or_else(|e| e.into_inner());
        if current.excluded_globs() == globs.as_slice() {
            return;
        }
        *self.2.write().unwrap_or_else(|e| e.into_inner()) = globs.clone();
        *current = Arc::new(current.with_excluded(globs));
    }

    /// [`swap`](Self::swap), saying whether what is indexed by the set needs
    /// restating: its first activation, or a set whose fingerprint moved.
    pub fn activate(&self, languages: Languages) -> bool {
        let moved = self.current().fingerprint() != languages.fingerprint();
        let first = !self.1.swap(true, std::sync::atomic::Ordering::SeqCst);
        self.swap(languages);
        first || moved
    }
}

#[cfg(test)]
mod tests {
    /// A language whose file extension an earlier extension's language holds
    /// holds the later extension back, naming the earlier; the set keeps the
    /// earlier's, and the later's other contributions stay inactive.
    #[tokio::test]
    async fn a_language_conflict_holds_the_later_extension() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let dir = svc.layout.project_dir.join(".oxplow/extensions/zeta-rust");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("extension.yaml"),
            "manifest: 2\nname: zeta-rust\nintent: { purpose: t, origin: null, examples: [] }\nlanguages:\n  - { id: zeta, title: Zeta, extensions: [rs] }\n",
        )
        .unwrap();
        let problems = crate::test_fixtures::activate_with_problems(svc).await;
        let held = problems
            .get("zeta-rust")
            .expect("the later extension is held");
        let conflict = held
            .iter()
            .find(|d| d.code == "language.conflict")
            .unwrap_or_else(|| panic!("{held:?}"));
        assert!(
            conflict.message.contains("files `.rs`") && conflict.message.contains("oxplow-rust"),
            "{}",
            conflict.message
        );
        let set = svc.languages.current();
        assert_eq!(
            set.for_path("src/a.rs").map(|l| l.name().to_string()),
            Some("rust".to_string()),
            "the earlier keeps `.rs`"
        );
        assert!(set.by_name("zeta").is_none());
    }

    /// A language turned off on this machine frees its names at the next
    /// activation: the later extension that claims one of them is no longer
    /// held, and its language takes the files.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_language_turned_off_frees_its_names_for_a_later_extension() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let dir = svc.layout.project_dir.join(".oxplow/extensions/zeta-rust");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("extension.yaml"),
            "manifest: 2\nname: zeta-rust\nintent: { purpose: t, origin: null, examples: [] }\nlanguages:\n  - { id: zeta, title: Zeta, extensions: [rs] }\n",
        )
        .unwrap();
        svc.commands
            .run(
                &oxplow_domain::Actor::Human,
                "oxplow.contribution.disable",
                serde_json::json!({ "namespace": "oxplow", "kind": "language", "contribution": "rust" }),
                false,
            )
            .await
            .unwrap();
        let problems = crate::test_fixtures::activate_with_problems(svc).await;
        assert!(
            !problems.contains_key("zeta-rust"),
            "nothing holds `.rs` now: {problems:?}"
        );
        assert_eq!(
            svc.languages
                .current()
                .declared_for_path("src/a.rs")
                .map(|l| l.name().to_string()),
            Some("zeta".to_string())
        );
    }

    /// `v_language` lists every language every loaded extension declares,
    /// on or off, with what oxplow knows about each.
    #[tokio::test]
    async fn v_language_lists_every_declared_language_on_or_off() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        svc.commands
            .run(
                &oxplow_domain::Actor::Human,
                "oxplow.extension.disable",
                serde_json::json!({ "name": "oxplow-go" }),
                true,
            )
            .await
            .unwrap();
        let rows = |sql: &str| {
            let sql = sql.to_string();
            async move {
                serde_json::to_value(svc.sql.query_sql(&sql, vec![], None).await.unwrap().rows)
                    .unwrap()
            }
        };
        assert_eq!(
            rows("SELECT id, extension, enabled, analyzable, lsp_package FROM v_language WHERE id IN ('go', 'rust', 'lua') ORDER BY id")
                .await,
            serde_json::json!([
                ["go", "oxplow-go", 0, 1, "gopls"],
                ["lua", "oxplow-lua", 1, 0, "lua-language-server"],
                ["rust", "oxplow-rust", 1, 1, "rust-analyzer"]
            ])
        );
        assert_eq!(
            rows("SELECT extensions, aliases, lsp_ids, facets FROM v_language WHERE id = 'tsx'")
                .await,
            serde_json::json!([[
                "[\"tsx\"]",
                "[]",
                "[\"typescriptreact\"]",
                "{\"imports\":1,\"merge\":1,\"duplication\":1,\"starter\":0}"
            ]])
        );
    }

    /// A language is a contribution: it is listed with its URI, and turning
    /// one off (its health row, as a failing contribution's) drops just it
    /// from the set at the next activation, as turning its extension off
    /// would drop them all; turning it on brings it back.
    #[tokio::test]
    async fn a_disabled_language_contribution_leaves_the_set() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let uris = serde_json::to_value(
            svc.sql
                .query_sql(
                    "SELECT uri FROM v_contribution WHERE kind = 'language' AND extension = 'oxplow-rust'",
                    vec![],
                    None,
                )
                .await
                .unwrap()
                .rows,
        )
        .unwrap();
        assert_eq!(
            uris,
            serde_json::json!([["oxplow:oxplow/language?language=oxplow/rust"]])
        );
        assert!(svc.languages.current().by_name("rust").is_some());
        let health = crate::contribution_health::ContributionHealth::new(
            svc.db.clone(),
            svc.vocabulary.clone(),
        );
        let key = oxplow_db::ContributionKey {
            namespace: "oxplow".into(),
            contribution: "rust".into(),
            kind: "language",
        };
        health.disable(&key, "off for the test").await.unwrap();
        crate::test_fixtures::activate_with_problems(svc).await;
        let set = svc.languages.current();
        assert!(set.by_name("rust").is_none(), "rust is off");
        assert!(set.by_name("python").is_some(), "the rest stay");
        health.enable(&key, "human").await.unwrap();
        crate::test_fixtures::activate_with_problems(svc).await;
        assert!(svc.languages.current().by_name("rust").is_some(), "back on");
    }

    /// The editor draws a file as its declaring language says (`editor:
    /// { monaco }`), which wins over core's fallback table for the same
    /// extension; an undeclared extension still highlights by the table.
    #[test]
    fn a_declared_editor_id_wins_over_the_fallback() {
        let source = |id: &str, ext: &str, monaco: &str| {
            let decl: oxplow_code_metrics::LanguageDecl = serde_yaml::from_str(&format!(
                "{{ id: {id}, title: {id}, extensions: [{ext}], editor: {{ monaco: {monaco} }} }}"
            ))
            .unwrap();
            oxplow_code_metrics::LanguageSource {
                extension: format!("{id}-pack"),
                shipped: false,
                decl,
                analysis: None,
                symbols: None,
                symbols_yaml: None,
                wasm: None,
            }
        };
        let handle = super::LanguagesHandle::default();
        let (set, problems) = oxplow_code_metrics::Languages::build(&[
            source("zeta", "zz", "zeta-mono"),
            source("kotlin2", "kt", "kotlin-pack"),
        ]);
        assert!(problems.is_empty(), "{problems:?}");
        handle.swap(set);
        assert_eq!(
            handle.editor_language("lib/a.zz").as_deref(),
            Some("zeta-mono")
        );
        assert_eq!(
            handle.editor_language("src/a.kt").as_deref(),
            Some("kotlin-pack")
        );
        assert_eq!(
            handle.editor_language("src/a.rs").as_deref(),
            Some("rust"),
            "the fallback"
        );
        assert_eq!(handle.editor_language("Makefile"), None);
    }

    /// A person turns one language off with the command: it leaves the set
    /// at the next activation, `v_language` says it is off while its
    /// extension is on, and undoing the command turns it back on.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_person_turns_one_language_off_and_undoing_turns_it_on() {
        use oxplow_domain::Actor;
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let off = svc
            .commands
            .run(
                &Actor::Human,
                "oxplow.contribution.disable",
                serde_json::json!({ "namespace": "oxplow", "kind": "language", "contribution": "rust" }),
                false,
            )
            .await
            .unwrap();
        crate::test_fixtures::activate_with_problems(svc).await;
        assert!(
            svc.languages.current().by_name("rust").is_none(),
            "rust is off"
        );
        assert!(
            svc.languages.current().by_name("python").is_some(),
            "the rest stay"
        );
        let enabled = |name: &'static str| async move {
            svc.sql
                .query_sql(
                    &format!("SELECT enabled FROM v_language WHERE id = '{name}' AND extension = 'oxplow-{name}'"),
                    vec![],
                    None,
                )
                .await
                .unwrap()
                .rows
        };
        let rows = serde_json::to_value(enabled("rust").await).unwrap();
        assert_eq!(
            rows,
            serde_json::json!([[0]]),
            "off, its extension still on"
        );
        assert_eq!(
            serde_json::to_value(enabled("python").await).unwrap(),
            serde_json::json!([[1]])
        );
        svc.commands
            .undo(&Actor::Human, off.command_run_id.unwrap(), false)
            .await
            .unwrap();
        crate::test_fixtures::activate_with_problems(svc).await;
        assert!(svc.languages.current().by_name("rust").is_some(), "back on");
        assert_eq!(
            serde_json::to_value(enabled("rust").await).unwrap(),
            serde_json::json!([[1]])
        );
        // A provider instance is turned off in Settings.
        let refused = svc
            .commands
            .run(
                &Actor::Human,
                "oxplow.contribution.disable",
                serde_json::json!({ "namespace": "x", "kind": "provider", "contribution": "y" }),
                false,
            )
            .await;
        assert!(refused.is_err());
    }
}
