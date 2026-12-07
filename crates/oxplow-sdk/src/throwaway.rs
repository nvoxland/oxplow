//! A throwaway oxplow (P7.C6): in memory, over a copy of a project's
//! extension sources and which of them are on (the one under test always
//! is), deployed and activated as boot does it — the same staged generation, registries and declared
//! entities (empty, as before any collector ran) a running oxplow has. What
//! `extension test` runs everything on, and what
//! `check` asks for a command registry when no oxplow is running.
//!
//! It never touches the project's own data: its database is in memory, its
//! keychain is in memory, its global config is under its own folder, its
//! harnesses' saved conversations are only those a fixture gives
//! (`observe: { conversation }`), and the environment its programs see is
//! the one it is given. Model calls go
//! to a fixture model answering from the example's replies — never a
//! provider, never a paid call.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use oxplow_ai::config::{BuiltinRole, ProviderConfig, RoleBinding};
use oxplow_app::extension::extensions::EXTENSIONS_DIR;
use oxplow_app::providers::host::HostEnv;
use oxplow_config::layout::Layout;
use oxplow_domain::diagnostic::Diagnostic;

/// The fixture model's provider instance, which every role is bound to.
const FIXTURE_INSTANCE: &str = "fixture";

pub(crate) struct Host {
    _dir: tempfile::TempDir,
    pub(crate) root: PathBuf,
    /// The project checkout it was made from, where sources are found.
    pub(crate) checkout: PathBuf,
    pub(crate) svc: Arc<oxplow_app::Services>,
    /// What its activation held back, and why (`<extension>: <reason>`).
    /// What activation held back, by the extension it is about, and the
    /// deploys that failed.
    pub(crate) problems: Vec<(String, Diagnostic)>,
    /// How it was made, for [`Host::fork`]: the extensions on, where each
    /// copied source is (relative to `root`), its programs' environment,
    /// and whether built sources were deployed.
    on: Vec<String>,
    copied: std::collections::BTreeMap<String, PathBuf>,
    pub(crate) env: HostEnv,
    pub(crate) builds: bool,
    /// Its database as the deploys left it, before anything ran: what a
    /// fork starts from.
    deployed: oxplow_db::Database,
    /// A fork copies files only between fixture-model settings updates. Atomic
    /// writers create and rename sibling temp files; copying mid-write can
    /// otherwise enumerate a source file that is gone before it is opened.
    files: std::sync::Mutex<()>,
    /// A step changed something its materialized datasets haven't caught up
    /// with yet.
    stale: std::sync::atomic::AtomicBool,
}

/// The namespace a manifest's text names its contributions in: its
/// `namespace:`, else its name's.
fn manifest_namespace(name: &str, manifest: &[u8]) -> String {
    #[derive(serde::Deserialize)]
    struct Manifest {
        #[serde(default)]
        namespace: Option<String>,
    }
    serde_yaml::from_slice::<Manifest>(manifest)
        .ok()
        .and_then(|m| m.namespace)
        .unwrap_or_else(|| oxplow_domain::contribution::extension_namespace(name))
}

/// The extension in `checkout` (a source, or one that ships) whose
/// contributions are named in `namespace`: the producer an import names.
fn producer_named(
    checkout: &Path,
    settings: &oxplow_config::ExtensionSettings,
    namespace: &str,
) -> Option<String> {
    let listed = std::fs::read_dir(checkout.join(oxplow_config::EXTENSION_SOURCES_DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok());
    let sources: std::collections::BTreeSet<String> =
        settings.sources.keys().cloned().chain(listed).collect();
    sources
        .into_iter()
        .find(|name| {
            std::fs::read(settings.source(checkout, name).join("extension.yaml"))
                .is_ok_and(|m| manifest_namespace(name, &m) == namespace)
        })
        .or_else(|| {
            oxplow_app::bundled_extensions::BUNDLED
                .iter()
                .find(|b| {
                    b.bytes("extension.yaml")
                        .is_some_and(|m| manifest_namespace(b.name, m) == namespace)
                })
                .map(|b| b.name.to_string())
        })
}

/// What a shipped extension's manifest `requires:`.
fn shipped_requires(shipped: &oxplow_app::bundled_extensions::BundledExtension) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct Manifest {
        #[serde(default)]
        requires: Vec<String>,
    }
    let manifest = shipped
        .bytes("extension.yaml")
        .unwrap_or_else(|| panic!("{} ships a manifest", shipped.name));
    serde_yaml::from_slice::<Manifest>(manifest)
        .unwrap_or_else(|e| panic!("{}'s manifest: {e}", shipped.name))
        .requires
}

/// A throwaway ends with the example it ran: what its runtime started stops,
/// so its services — its database copy, its connection pool's threads — are
/// freed. A run of every fixture forks hundreds.
impl Drop for Host {
    fn drop(&mut self) {
        self.svc.stop();
    }
}

impl Host {
    /// The namespace extension `name` names its contributions in here (its
    /// own name's, `-` read as `_`, when it isn't loaded).
    pub(crate) fn namespace_of(&self, name: &str) -> String {
        oxplow_app::extension::extensions::owner(&self.svc.extension_catalog.get(&self.root), name)
            .map_or_else(
                || oxplow_domain::contribution::extension_namespace(name),
                |e| e.namespace.clone(),
            )
    }

    /// A throwaway over the extensions in `checkout` (the project's main
    /// checkout, or a worktree holding drafts) with `testing` on too,
    /// activated. Which are on: the required foundation, `testing` and what
    /// each of those requires or imports — never the default extensions, the
    /// project's, global or local `oxplow.extensions.<name>.enabled` settings, so a test runs the same for everyone, and oxplow's
    /// own pages run as they do with nothing added to them; where their sources are is the
    /// project's settings (its main checkout's), read in `checkout`. Its
    /// programs see `env`, and `extra` are more extensions to turn on (a
    /// fixture's `requires`). With `builds`, a copied source with a `build:` is
    /// built and deployed like the rest; without (a check, which runs no
    /// program), it isn't deployed.
    pub(crate) async fn start(
        checkout: &Path,
        testing: &str,
        extra: &[String],
        env: HostEnv,
        builds: bool,
    ) -> Result<Host, String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let root = dir.path().to_path_buf();
        let project = &oxplow_app::vcs::GitProvider::default()
            .main_checkout(checkout)
            .await
            .unwrap_or_else(|| checkout.to_path_buf());
        let settings =
            oxplow_config::extension_settings(&oxplow_config::layout::Layout::in_checkout(project));
        // Which are on: the required foundation, the one tested, and what
        // each of those `requires:` or imports from, in turn. Not the default
        // extensions: oxplow's own pages run complete without them, and an
        // extension that reads bundled's datasets says `requires:`. Never the project's list or
        // one person's: a test passes or fails on what the extension
        // declares, the same for everyone, and a sibling it doesn't name —
        // broken or not — isn't in it.
        // In the order they deploy: what one requires before it.
        fn visit(
            name: &str,
            checkout: &Path,
            settings: &oxplow_config::ExtensionSettings,
            on: &mut Vec<String>,
            seen: &mut std::collections::BTreeSet<String>,
        ) {
            if !seen.insert(name.to_string()) {
                return;
            }
            let source = settings.source(checkout, name);
            // One with no source here and none shipped isn't here at all:
            // what needs it says so.
            if !source.is_dir() {
                if let Some(shipped) = oxplow_app::bundled_extensions::find(name) {
                    for need in shipped_requires(shipped) {
                        visit(&need, checkout, settings, on, seen);
                    }
                    on.push(name.to_string());
                }
                return;
            }
            let ext = oxplow_app::extension::extensions::load_extension_at(&source, name);
            // An import names its producer by namespace: the extension of
            // this checkout that has it.
            let producers: Vec<String> = ext
                .public_contracts
                .imports
                .iter()
                .filter_map(|i| producer_named(checkout, settings, &i.contribution.namespace))
                .collect();
            let needs = ext.requires.iter().cloned().chain(producers);
            for need in needs.collect::<Vec<_>>() {
                visit(&need, checkout, settings, on, seen);
            }
            on.push(name.to_string());
        }
        let (mut on, mut seen) = (Vec::new(), std::collections::BTreeSet::new());
        let roots = oxplow_app::bundled_extensions::BUNDLED
            .iter()
            .filter(|b| b.required)
            .map(|b| b.name)
            .chain([testing])
            .chain(extra.iter().map(String::as_str));
        for root in roots {
            visit(root, checkout, &settings, &mut on, &mut seen);
        }
        // Each source goes where the checkout keeps it, so a finding names
        // the file the author edits; one kept outside the checkout goes
        // under `.oxplow/extensions/`.
        let mut sources = std::collections::BTreeMap::new();
        let mut copied = std::collections::BTreeMap::new();
        for name in &on {
            let source = settings.source(checkout, name);
            if !source.is_dir() {
                continue;
            }
            let default = Path::new(EXTENSIONS_DIR).join(name);
            let rel = source
                .strip_prefix(checkout)
                .map(Path::to_path_buf)
                .unwrap_or_else(|_| default.clone());
            if rel != default {
                sources.insert(name.clone(), rel.to_string_lossy().into_owned());
            }
            copy_dir(&source, &root.join(&rel))
                .map_err(|e| format!("copying extension source `{}`: {e}", source.display()))?;
            copied.insert(name.clone(), rel);
        }
        let config = root.join(".oxplow/project.yaml");
        std::fs::create_dir_all(config.parent().expect("a folder")).map_err(|e| e.to_string())?;
        // Each copied source is where the checkout keeps it, so a dev build
        // runs oxplow's own extensions the checkout has from those copies,
        // as it does the checkout's (`ExtensionSettings::from_source`).
        let mut project = serde_json::json!({"oxplow.extensionSources": sources});
        for extension in oxplow_app::bundled_extensions::BUNDLED
            .iter()
            .filter(|extension| !extension.required)
        {
            project[format!("oxplow.extensions.{}.enabled", extension.name)] =
                on.contains(&extension.name.to_string()).into();
        }
        for name in &on {
            project[format!("oxplow.extensions.{name}.enabled")] = true.into();
        }
        let yaml = serde_yaml::to_string(&project).map_err(|e| e.to_string())?;
        std::fs::write(config, yaml).map_err(|e| e.to_string())?;
        Self::boot(dir, root, checkout.to_path_buf(), on, copied, env, builds).await
    }

    /// Whether `name` is an extension a throwaway here can turn on: shipped
    /// with oxplow, or a source in the checkout.
    pub(crate) fn knows(checkout: &Path, name: &str) -> bool {
        oxplow_app::bundled_extensions::find(name).is_some()
            || oxplow_config::extension_settings(&oxplow_config::layout::Layout::in_checkout(
                checkout,
            ))
            .source(checkout, name)
            .is_dir()
    }

    /// Another throwaway like this one as it was deployed, before anything
    /// ran in it: its files copied and its database copied, so it boots
    /// what was deployed — nothing is built or deployed again. What one
    /// example makes, the next one's fork doesn't see.
    pub(crate) async fn fork(&self) -> Result<Host, String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let root = dir.path().to_path_buf();
        let store = oxplow_config::layout::Layout::in_checkout(&self.root).deployments();
        {
            let _files = self.files.lock().unwrap_or_else(|error| error.into_inner());
            copy_all(&self.root, &root, &store)
                .map_err(|e| format!("forking throwaway files: {e}"))?;
        }
        oxplow_app::vcs::GitProvider::default()
            .init_repository(&root)
            .await
            .map_err(|e| e.to_string())?;
        hide_scaffolding(&root, &self.copied)?;
        // Off the runtime: forks side by side wait their turn for the
        // snapshot's one connection.
        let deployed = self.deployed.clone();
        let db = tokio::task::spawn_blocking(move || deployed.copy_in_memory())
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        // The copy's streams live in the copy's folder, not the one it was
        // copied from: a stage, a commit or a snapshot runs where its files
        // are. Before boot, which registers each stream's capture and watch
        // where its row says.
        let (from, to) = (
            self.root.to_string_lossy().into_owned(),
            root.to_string_lossy().into_owned(),
        );
        db.transaction(move |tx| {
            tx.execute(
                "UPDATE streams SET worktree_path = ?1 WHERE worktree_path = ?2",
                [&to, &from],
            )
            .map(|_| ())
            .map_err(oxplow_db::map_sql_err)
        })
        .await
        .map_err(|e| e.to_string())?;
        let svc = oxplow_app::Services::on_machine_with_database(
            &root,
            Layout::in_checkout(&root).state_dir().join("global-config"),
            Arc::new(oxplow_ai::secrets::MemorySecrets::default()),
            self.env.clone(),
            db,
        )
        .await
        .map_err(|e| format!("booting throwaway `{}`: {e}", root.display()))?;
        // The machine's saved conversations aren't the test's data.
        svc.saved_conversations.stand_in();
        let host = Host {
            _dir: dir,
            root,
            checkout: self.checkout.clone(),
            problems: problems(&svc, Vec::new()),
            svc,
            on: self.on.clone(),
            copied: self.copied.clone(),
            env: self.env.clone(),
            builds: self.builds,
            deployed: self.deployed.clone(),
            files: Default::default(),
            stale: Default::default(),
        };
        host.start_runtime()?;
        Ok(host)
    }

    /// Open oxplow over `root` (sources copied, settings written) and
    /// deploy what's on, as the author's own run would.
    async fn boot(
        dir: tempfile::TempDir,
        root: PathBuf,
        checkout: PathBuf,
        on: Vec<String>,
        copied: std::collections::BTreeMap<String, PathBuf>,
        env: HostEnv,
        builds: bool,
    ) -> Result<Host, String> {
        oxplow_app::vcs::GitProvider::default()
            .init_repository(&root)
            .await
            .map_err(|e| e.to_string())?;
        hide_scaffolding(&root, &copied)?;
        let svc = oxplow_app::Services::in_memory_on_machine(
            &root,
            Layout::in_checkout(&root).state_dir().join("global-config"),
            Arc::new(oxplow_ai::secrets::MemorySecrets::default()),
            env.clone(),
        )
        .await
        .map_err(|e| format!("booting throwaway `{}`: {e}", root.display()))?;
        // The machine's saved conversations aren't the test's data.
        svc.saved_conversations.stand_in();
        // Boot deploys nothing; the author's own test run deploys what it
        // copied, as they would, confirmed.
        let mut deploys = Vec::new();
        for name in &on {
            let Some(source) = copied.get(name) else {
                continue;
            };
            let built = oxplow_app::extension::extension_store::Inputs::of(&root.join(source))
                .run
                .is_some();
            if builds || !built {
                if let Err(e) =
                    oxplow_app::extension::extension_deploy::deploy(&svc, name, true).await
                {
                    deploys.push((
                        name.clone(),
                        Diagnostic::error(
                            "activation.deploy_failed",
                            format!("deploying it failed: {e}"),
                        )
                        .at("extension.yaml", None),
                    ));
                }
            }
        }
        let db = svc.db.clone();
        let deployed = tokio::task::spawn_blocking(move || db.copy_in_memory())
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        Ok(Host {
            _dir: dir,
            root,
            checkout,
            problems: problems(&svc, deploys),
            svc,
            deployed,
            files: Default::default(),
            on,
            copied,
            env,
            builds,
            stale: Default::default(),
        })
    }

    /// What running an extension's examples needs beyond activation, as
    /// boot starts it: effects, collectors and the symbol index hear the log
    /// (each example delivers its event with `settle`), and the job
    /// scheduler runs.
    pub(crate) fn start_runtime(&self) -> Result<(), String> {
        oxplow_app::effect_triggers::register(&self.svc);
        oxplow_app::collector_triggers::register(&self.svc);
        // The symbol index follows each snapshot, as at boot: a fixture that
        // writes a file reads its definitions in `v_symbol`.
        oxplow_app::symbol_collector::register(&self.svc);
        // A config change reaches what runs, as at boot; what it asks to
        // activate, [`Host::settle`] activates.
        oxplow_app::config_reactors::register(&self.svc);
        // Each request's stored analysis (`v_request_observation`,
        // `v_request_metric_delta`), an asset as at boot: recomputed with
        // the materialized datasets before a read.
        oxplow_app::boot::register_stored_analyses(&self.svc);
        // A settings write reactivates the datasets that read it, and a
        // collector's new entity the ones it lets compile, as at boot.
        oxplow_app::boot::register_extension_datasets(&self.svc);
        // The one change loop, as at boot: materialized datasets refill.
        oxplow_app::datasets_changed::spawn(
            self.svc.db.clone(),
            self.svc.dataset_watermarks.clone(),
            self.svc.events.clone(),
            self.svc.assets.clone(),
            self.svc.event_pump.clone(),
            self.svc.page_runs.clone(),
            self.svc.stopping(),
        );
        self.svc.jobs.spawn(
            self.svc.extension_activation.clone(),
            self.svc.commands.clone(),
        );
        self.answer_with(Vec::new())
    }

    /// Let what the last step set off finish, as a person would wait for
    /// it: every reactor hears its events, and a generation one asked for
    /// is activated. The materialized datasets are refilled before the next
    /// read ([`Host::current`]).
    pub(crate) async fn settle(&self) {
        let wait = std::time::Duration::from_secs(10);
        self.svc.event_pump.settle_all(wait).await;
        if self
            .svc
            .extension_activation
            .serve_pending(self.svc.clone())
            .await
        {
            self.svc.event_pump.settle_all(wait).await;
        }
        self.stale.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Every materialized dataset current, when a step changed anything
    /// since the last read — each refilled whatever its policy (`every 1h`
    /// too: a test has no clock to wait on). Before anything reads datasets.
    pub(crate) async fn current(&self) {
        if self.stale.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let assets = &self.svc.assets;
            // One that didn't register reads empty: the fixture reading it
            // says so.
            let _ = assets.sync_datasets().await;
            assets.recompute_all().await;
        }
    }

    /// Model calls from here on answer with `replies` in turn (the last
    /// repeats; none: an empty answer), every role bound to the fixture
    /// model.
    pub(crate) fn answer_with(
        &self,
        replies: Vec<oxplow_ai::fixture::FixtureReply>,
    ) -> Result<(), String> {
        let _files = self.files.lock().unwrap_or_else(|error| error.into_inner());
        self.svc
            .ai
            .providers()
            .register_host(Arc::new(oxplow_ai::fixture::FixtureModel::new(replies)));
        self.svc
            .ai
            .save_provider(
                ProviderConfig {
                    id: FIXTURE_INSTANCE.into(),
                    kind: oxplow_ai::fixture::KIND.into(),
                    base_url: None,
                },
                None,
            )
            .map_err(|e| e.to_string())?;
        for role in BuiltinRole::ALL {
            self.svc
                .ai
                .set_role(
                    &role.into(),
                    Some(RoleBinding::new(FIXTURE_INSTANCE, FIXTURE_INSTANCE)),
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

/// Copy an extension's source; a folder its `build:` excludes
/// (`node_modules`) is linked instead, so a build in the copy still finds
/// it.
/// What `svc`'s activation held back and the `deploys` that failed, each
/// with the extension it is about.
fn problems(
    svc: &oxplow_app::Services,
    deploys: Vec<(String, Diagnostic)>,
) -> Vec<(String, Diagnostic)> {
    svc.extension_activation
        .problems()
        .into_iter()
        .flat_map(|(owner, why)| why.into_iter().map(move |d| (owner.clone(), d)))
        .chain(deploys)
        .collect()
}

fn io_context(error: std::io::Error, action: &str, path: &Path) -> std::io::Error {
    std::io::Error::new(
        error.kind(),
        format!("{action} `{}`: {error}", path.display()),
    )
}

/// Copy throwaway `from` to `to` whole but its git repository: symlinks
/// stay symlinks. The deployment store `store` is linked, not copied:
/// nothing writes into a deployment after it is made, and a fork per
/// example copying it was hundreds of files written and removed each time.
fn copy_all(from: &Path, to: &Path, store: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to).map_err(|e| io_context(e, "create copy directory", to))?;
    for entry in
        std::fs::read_dir(from).map_err(|e| io_context(e, "list source directory", from))?
    {
        let entry = entry.map_err(|e| io_context(e, "read source entry", from))?;
        let target = to.join(entry.file_name());
        let kind = entry
            .file_type()
            .map_err(|e| io_context(e, "stat source entry", &entry.path()))?;
        if kind.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(
                std::fs::read_link(entry.path())
                    .map_err(|e| io_context(e, "read source symlink", &entry.path()))?,
                &target,
            )?;
        } else if kind.is_dir() {
            if from.join(".git") == entry.path() {
                continue;
            }
            if entry.path() == store {
                #[cfg(unix)]
                std::os::unix::fs::symlink(entry.path(), &target)?;
                continue;
            }
            copy_all(&entry.path(), &target, store)?;
        } else {
            std::fs::copy(entry.path(), &target)
                .map_err(|e| io_context(e, "copy source file", &entry.path()))?;
        }
    }
    Ok(())
}

/// The throwaway's own scaffolding (its `.oxplow/` and the extension sources
/// copied in) is not the example's worktree: git excludes it, so a working
/// tree listing (changed files, untracked files) holds only what the
/// example made. A checkout that runs its extensions from sources copies
/// them into the throwaway; without this they would all show as untracked.
fn hide_scaffolding(
    root: &Path,
    copied: &std::collections::BTreeMap<String, PathBuf>,
) -> Result<(), String> {
    let mut lines = vec!["/.oxplow/".to_string()];
    lines.extend(copied.values().map(|rel| format!("/{}/", rel.display())));
    let exclude = root.join(".git/info/exclude");
    std::fs::create_dir_all(exclude.parent().expect("a folder")).map_err(|e| e.to_string())?;
    let mut text = std::fs::read_to_string(&exclude).unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&lines.join("\n"));
    text.push('\n');
    std::fs::write(exclude, text).map_err(|e| e.to_string())
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    let exclude = oxplow_app::extension::extension_store::Inputs::of(from).exclude;
    copy_tree(from, to, &exclude, "")
}

fn copy_tree(from: &Path, to: &Path, exclude: &[String], prefix: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let rel = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if exclude.iter().any(|d| d.trim_end_matches('/') == rel) {
            #[cfg(unix)]
            std::os::unix::fs::symlink(entry.path(), &target)?;
            continue;
        }
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target, exclude, &format!("{rel}/"))?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    /// A test runs an extension with what it declares and what a fresh
    /// oxplow has, whoever runs it: its `requires:` (and theirs) are on, a
    /// sibling source it doesn't name is not — so a broken one is no noise
    /// in its report — and the person's own `oxplow.extensions.<name>.enabled: false` (here in
    /// the main checkout, as a worktree has no `local.yaml`) turns
    /// nothing off.
    #[tokio::test]
    async fn a_test_runs_an_extension_with_what_it_declares_and_nothing_else() {
        let main = tempfile::tempdir().unwrap();
        oxplow_app::vcs::GitProvider::default()
            .init_repository(main.path())
            .await
            .unwrap();
        write(
            main.path(),
            ".oxplow/local.yaml",
            "oxplow.extensions.dep.enabled: false\n",
        );
        let parent = tempfile::tempdir().unwrap();
        let wt = parent.path().join("wt");
        let added = std::process::Command::new("git")
            .args(["worktree", "add", "-q", "-b", "draft"])
            .arg(&wt)
            .current_dir(main.path())
            .status()
            .unwrap();
        assert!(added.success());
        write(
            &wt,
            ".oxplow/extensions/acme/extension.yaml",
            "manifest: 2\nname: acme\nintent:\n  purpose: test\nrequires: [dep]\n",
        );
        write(
            &wt,
            ".oxplow/extensions/dep/extension.yaml",
            "manifest: 2\nname: dep\nintent:\n  purpose: test\nrequires: [deeper]\n",
        );
        write(
            &wt,
            ".oxplow/extensions/deeper/extension.yaml",
            "manifest: 2\nname: deeper\nintent:\n  purpose: test\n",
        );
        write(
            &wt,
            ".oxplow/extensions/other/extension.yaml",
            "not: [valid\n",
        );

        let host = Host::start(&wt, "acme", &[], Arc::new(|_: &str| None), false)
            .await
            .unwrap();
        for name in ["acme", "dep", "deeper"] {
            assert!(host.on.iter().any(|n| n == name), "{name}: {:?}", host.on);
        }
        assert!(!host.on.iter().any(|n| n == "other"), "{:?}", host.on);
        assert!(
            !host.on.iter().any(|n| n == "oxplow-bundled"),
            "{:?}",
            host.on
        );
        assert!(!host.root.join(EXTENSIONS_DIR).join("other").exists());
        assert!(host.problems.is_empty(), "{:?}", host.problems);
        assert!(!host.root.join(".oxplow/local.yaml").exists());
    }

    /// A fork links to the deployment store it was made from (a deployment
    /// never changes after it is made) instead of writing it again: one
    /// fork per example, and a copy each was hundreds of files written and
    /// removed. What it runs is still there.
    #[tokio::test]
    async fn a_fork_links_to_its_deployments_instead_of_copying_them() {
        let project = tempfile::tempdir().unwrap();
        oxplow_app::vcs::GitProvider::default()
            .init_repository(project.path())
            .await
            .unwrap();
        write(
            project.path(),
            ".oxplow/extensions/acme/extension.yaml",
            "manifest: 2\nname: acme\nintent:\n  purpose: test\n",
        );
        let base = Host::start(project.path(), "acme", &[], Arc::new(|_: &str| None), true)
            .await
            .unwrap();
        let fork = base.fork().await.unwrap();
        let store = oxplow_config::layout::Layout::in_checkout(&fork.root).deployments();
        assert!(store.symlink_metadata().unwrap().is_symlink(), "{store:?}");
        let deployments: Vec<_> = std::fs::read_dir(store.join("acme"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert!(!deployments.is_empty());
        for d in &deployments {
            assert!(d.join("extension.yaml").is_file(), "{d:?}");
        }
        assert!(fork.problems.is_empty(), "{:?}", fork.problems);
    }

    /// A fork ends with the example it ran: dropping it stops what its
    /// runtime started, so its database — an in-memory copy of the
    /// deployed one, with its connection pool's threads — is freed. A run
    /// of every fixture forks hundreds; kept, they held gigabytes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dropped_fork_frees_its_database() {
        let project = tempfile::tempdir().unwrap();
        oxplow_app::vcs::GitProvider::default()
            .init_repository(project.path())
            .await
            .unwrap();
        write(
            project.path(),
            ".oxplow/extensions/acme/extension.yaml",
            "manifest: 2\nname: acme\nintent:\n  purpose: test\n",
        );
        let base = Host::start(project.path(), "acme", &[], Arc::new(|_: &str| None), true)
            .await
            .unwrap();
        base.start_runtime().unwrap();
        let fork = base.fork().await.unwrap();
        fork.settle().await;
        let mut changes = fork.svc.db.subscribe_changes();
        drop(fork);
        let closed = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match changes.recv().await {
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    _ => continue,
                }
            }
        })
        .await;
        assert!(closed.is_ok(), "the dropped fork's database is still held");
    }

    /// Shared read-only examples rebind their fixture model while data-making
    /// examples fork the same host. Both operations must see whole settings
    /// files, not the atomic writer's disappearing sibling temporary files.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn forks_share_a_file_boundary_with_fixture_model_settings_writes() {
        let project = tempfile::tempdir().unwrap();
        oxplow_app::vcs::GitProvider::default()
            .init_repository(project.path())
            .await
            .unwrap();
        write(
            project.path(),
            ".oxplow/extensions/acme/extension.yaml",
            "manifest: 2\nname: acme\nintent:\n  purpose: test\n",
        );
        let base = Arc::new(
            Host::start(project.path(), "acme", &[], Arc::new(|_: &str| None), true)
                .await
                .unwrap(),
        );
        base.start_runtime().unwrap();
        let (start, ready) = std::sync::mpsc::channel();
        let writer_base = base.clone();
        let writer = std::thread::spawn(move || {
            start.send(()).unwrap();
            for _ in 0..32 {
                writer_base.answer_with(Vec::new()).unwrap();
            }
        });
        ready.recv().unwrap();
        let mut forks = Vec::new();
        for _ in 0..4 {
            let base = base.clone();
            forks.push(tokio::spawn(async move { base.fork().await }));
        }
        for fork in forks {
            let host = fork.await.unwrap().unwrap();
            assert!(host.problems.is_empty(), "{:?}", host.problems);
            let values = oxplow_config::settings::read_layer(
                &oxplow_config::layout::Layout::in_checkout(&host.root),
                &host.root.join(".oxplow/global-config"),
                oxplow_config::settings::Level::Global,
            )
            .unwrap();
            assert_eq!(
                values.get("oxplow.ai.fixture.enabled"),
                Some(&serde_json::json!(true))
            );
        }
        writer.join().unwrap();
    }

    /// An extension whose source the project keeps elsewhere
    /// (`extensionSources`, as oxplow's own are kept in `extensions/`) is
    /// copied to the same place in the throwaway, so every finding names the
    /// file the author edits.
    #[tokio::test]
    async fn a_source_kept_elsewhere_is_reported_where_it_is() {
        let project = tempfile::tempdir().unwrap();
        oxplow_app::vcs::GitProvider::default()
            .init_repository(project.path())
            .await
            .unwrap();
        write(
            project.path(),
            ".oxplow/project.yaml",
            "oxplow.extensionSources: { acme: extensions/acme }\n",
        );
        write(
            project.path(),
            "extensions/acme/extension.yaml",
            "manifest: 2\nname: acme\nintent:\n  purpose: test\n  examples:\n    - { name: unpaired, input: { page: none }, expect: nothing }\n",
        );

        let host = Host::start(project.path(), "acme", &[], Arc::new(|_: &str| None), false)
            .await
            .unwrap();
        assert!(host.root.join("extensions/acme").is_dir());
        let report = crate::extension_test::test_extension(project.path(), "acme", false)
            .await
            .unwrap();
        assert!(
            report
                .warning_lines()
                .iter()
                .any(|w| w.starts_with("extensions/acme/extension.yaml:")),
            "{:?}",
            report.warnings
        );
        assert!(
            !report
                .warning_lines()
                .iter()
                .any(|w| w.contains(EXTENSIONS_DIR)),
            "{:?}",
            report.warnings
        );
    }

    /// A throwaway writes scalar enablement and what
    /// it copies in (its `.oxplow/`, the extension sources) is not part of
    /// its worktree: nothing shows as untracked, so a working-tree listing
    /// holds only what an example makes.
    #[tokio::test]
    async fn scalar_feature_settings_and_scaffolding_are_isolated() {
        let project = tempfile::tempdir().unwrap();
        oxplow_app::vcs::GitProvider::default()
            .init_repository(project.path())
            .await
            .unwrap();
        write(
            project.path(),
            ".oxplow/project.yaml",
            "oxplow.extensionSources: { acme: extensions/acme }\n",
        );
        write(
            project.path(),
            "extensions/acme/extension.yaml",
            "manifest: 2\nname: acme\nintent:\n  purpose: test\n",
        );
        let host = Host::start(project.path(), "acme", &[], Arc::new(|_: &str| None), false)
            .await
            .unwrap();
        let config = std::fs::read_to_string(host.root.join(".oxplow/project.yaml")).unwrap();
        assert!(
            config.contains("oxplow.extensions.acme.enabled: true"),
            "{config}"
        );
        assert!(host.root.join("extensions/acme").is_dir());
        let status = host.svc.vcs.status(&host.root).await.unwrap();
        assert!(status.entries.is_empty(), "{:?}", status.entries);
        let fork = host.fork().await.unwrap();
        let status = fork.svc.vcs.status(&fork.root).await.unwrap();
        assert!(status.entries.is_empty(), "{:?}", status.entries);
    }
}
