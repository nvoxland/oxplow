//! Source-scan guards over the workspace's production code (P7.B6,
//! P8.A1, `.context/ipc-and-stores.md`): who may push which UI event, and
//! the thin callers' generated clippy configs, which deny them every
//! database write by type.

mod db_writes;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Every Rust source file in the workspace's crates and the desktop
/// shell, repo-relative, with its text before its test module.
pub fn production_sources() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files: Vec<(PathBuf, String)> = Vec::new();
    let mut stack: Vec<PathBuf> =
        vec![root.join("crates"), root.join("apps/desktop/src-tauri/src")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if path.is_dir() {
                if !matches!(name.as_str(), "tests" | "target" | "fixtures" | "examples") {
                    stack.push(path);
                }
            } else if name.ends_with(".rs") && name != "source_guards.rs" {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                files.push((path, text));
            }
        }
    }
    let test_only = test_only_files(&files);
    let mut out: Vec<(String, String)> = files
        .iter()
        .filter(|(path, _)| {
            !test_only
                .iter()
                .any(|m| *path == m.with_extension("rs") || path.starts_with(m))
        })
        .map(|(path, text)| {
            let rel = path
                .strip_prefix(&root)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            (rel, production_part(text).to_string())
        })
        .collect();
    out.sort();
    out
}

/// The test-only module paths `files` declare: a module declared
/// `#[cfg(test)] mod x;` is test code wherever its file is — `x.rs` and
/// everything under `x/`.
fn test_only_files(files: &[(PathBuf, String)]) -> Vec<PathBuf> {
    files
        .iter()
        .flat_map(|(path, text)| {
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            let parent = path.parent().unwrap_or(Path::new("")).to_path_buf();
            let dir = if matches!(stem.as_ref(), "mod" | "lib" | "main") {
                parent
            } else {
                parent.join(stem.as_ref())
            };
            test_only_modules(text)
                .into_iter()
                .map(move |name| dir.join(name))
        })
        .collect()
}

/// The modules `text` declares for tests only: each `#[cfg(test)]`
/// followed by `mod <name>;` (whatever its visibility).
fn test_only_modules(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(i) = text[at..].find("#[cfg(test)]") {
        at += i + "#[cfg(test)]".len();
        let rest = text[at..].trim_start();
        let rest = match rest.strip_prefix("pub") {
            Some(r) => match r.strip_prefix('(') {
                Some(scoped) => scoped.split_once(')').map_or(r, |(_, after)| after),
                None => r,
            },
            None => rest,
        }
        .trim_start();
        let Some(decl) = rest.strip_prefix("mod ") else {
            continue;
        };
        let name: String = decl
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if decl[name.len()..].trim_start().starts_with(';') {
            out.push(name);
        }
    }
    out
}

/// `text` up to its test module (`#[cfg(test)]` before a `mod`).
fn production_part(text: &str) -> &str {
    let mut at = 0;
    while let Some(i) = text[at..].find("#[cfg(test)]") {
        let start = at + i;
        let mut rest = text[start + "#[cfg(test)]".len()..].trim_start();
        // Other attributes may stand between (`#[cfg(unix)]`).
        while rest.starts_with("#[") {
            rest = rest
                .find(']')
                .map_or("", |end| rest[end + 1..].trim_start());
        }
        if rest.starts_with("mod tests") || rest.starts_with("pub(crate) mod tests") {
            return &text[..start];
        }
        at = start + 1;
    }
    text
}

/// Every `(variant, file)` that pushes `OxplowEvent::<variant>` onto the UI
/// bus (`….emit(OxplowEvent::…)`, whitespace ignored).
fn emitters() -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for (path, text) in production_sources() {
        let flat: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        let mut at = 0;
        while let Some(i) = flat[at..].find("emit(") {
            let start = at + i + "emit(".len();
            at = start;
            let call = &flat[start..];
            let Some(j) = call.find("OxplowEvent::") else {
                continue;
            };
            // Only a path to the variant (`OxplowEvent::X` or
            // `crate::events::OxplowEvent::X`), not something later.
            if !call[..j]
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == ':')
            {
                continue;
            }
            let variant: String = call[j + "OxplowEvent::".len()..]
                .chars()
                .take_while(|c| c.is_alphanumeric())
                .collect();
            out.insert((variant, path.clone()));
        }
    }
    out
}

/// Who may push each UI event. The renderer hears a dataset's change through
/// `DatasetsChanged` and the log's facts through `ui.push`; what's left is a
/// UI-only signal with no durable fact behind it (its reason in
/// `.context/ipc-and-stores.md` → "Event bus"). Rows marked `P8.A` go as
/// their writes move onto the command bus and the desktop reads the dataset.
#[rustfmt::skip]
const EMITTERS: &[(&str, &str)] = &[
    ("AgentStatusChanged", "crates/oxplow-app/src/agent_stall_watch.rs"),
    ("AgentStatusChanged", "crates/oxplow-app/src/hook_ingest.rs"),
    ("BackgroundTasksChanged", "crates/oxplow-app/src/lib.rs"),
    // A call to the window (`client_host.rs`): not a change to re-read but
    // a request it answers.
    ("ClientCall", "crates/oxplow-app/src/client_host.rs"),
    // Secrets that came in from the keychain: no dataset holds one.
    ("ConfigChanged", "crates/oxplow-app/src/boot/secrets_move.rs"),
    ("ConfigChanged", "crates/oxplow-app/src/commands/config_commands.rs"),
    ("ConfigChanged", "crates/oxplow-app/src/lib.rs"),
    ("CredentialChanged", "crates/oxplow-app/src/commands/credentials.rs"),
    ("CredentialChanged", "crates/oxplow-app/src/providers/registry.rs"),
    // The extension catalog's own signal: what extensions
    // contribute isn't a dataset to re-read, and a file path was a guess.
    ("ExtensionsChanged", "crates/oxplow-app/src/boot.rs"),
    // The host's own state changed: its datasets are read again.
    ("HostChanged", "crates/oxplow-app/src/commands/host_devices.rs"),
    ("LspServersChanged", "crates/oxplow-app/src/commands/lsp.rs"),
    ("MetricSamplesChanged", "crates/oxplow-app/src/datasets_changed.rs"),
    ("DatasetsChanged", "crates/oxplow-app/src/datasets_changed.rs"),
    // An open page run's loaders re-ran: names only, the window fetches.
    ("PageRunChanged", "crates/oxplow-app/src/pages/open_runs.rs"),
    ("SnapshotTaken", "crates/oxplow-app/src/ui_push.rs"),
    // A request to one window (`client_host.rs`), like a call: not a change
    // to re-read.
    ("TabsQueued", "crates/oxplow-app/src/client_host.rs"),
    ("StreamOrphaned", "crates/oxplow-app/src/stream_watch.rs"),
    ("VcsRefsChanged", "crates/oxplow-app/src/ref_moves.rs"),
    // A restored file is on disk, in no dataset.
    ("WorkspaceChanged", "crates/oxplow-app/src/commands/snapshot.rs"),
    ("WorkspaceChanged", "crates/oxplow-app/src/commands/vcs.rs"),
    ("WorkspaceChanged", "crates/oxplow-app/src/workspace_files.rs"),
    ("WorkspaceChanged", "crates/oxplow-app/src/stream_watch.rs"),
    ("WorkspaceContextChanged", "crates/oxplow-app/src/stream_watch.rs"),
];

/// P8.A1: each UI event has the sources pinned in [`EMITTERS`] — a new
/// push is a decision (is there a dataset to re-read instead?), not a
/// convenience.
#[test]
fn ui_events_have_their_pinned_sources() {
    let pinned: BTreeSet<(String, String)> = EMITTERS
        .iter()
        .map(|(v, f)| (v.to_string(), f.to_string()))
        .collect();
    let found = emitters();
    let unlisted: Vec<_> = found.difference(&pinned).collect();
    let gone: Vec<_> = pinned.difference(&found).collect();
    assert!(
        unlisted.is_empty() && gone.is_empty(),
        "UI event sources changed.\nunlisted (add to EMITTERS with a reason, or read a dataset): {unlisted:#?}\nno longer emitted (drop from EMITTERS): {gone:#?}"
    );
}

/// Where production code may put a project's local state in its checkout
/// (`Layout::in_checkout`, `AppLayout::in_checkout`), and how many times:
/// everywhere else it is under the home (`boot::local_state`), so no commit
/// can write it (`.context/architecture.md` "Local state never lives in the
/// checkout").
const LOCAL_STATE_IN_CHECKOUT: [(&str, usize); 4] = [
    // `AppLayout::in_checkout`, and `Services::on_machine_inactive`: the
    // in-memory Services of tests and of the SDK's throwaway projects.
    ("crates/oxplow-app/src/lib.rs", 2),
    // `ExtensionCatalog::with_state_in_checkout`, for tests.
    ("crates/oxplow-app/src/extension/extension_catalog.rs", 1),
    // `load_extensions`: the loads of tests' and the profiling example's
    // temp checkouts.
    ("crates/oxplow-app/src/extension/extensions.rs", 1),
    // A throwaway project is oxplow's own temp folder, and no daemon
    // process ever opens it: every reader is in this process.
    ("crates/oxplow-sdk/src/throwaway.rs", 2),
];

/// `text` without its `#[cfg(test)]` items (a function, an impl block, a
/// module), each cut from its attribute to its closing brace or semicolon.
fn without_test_items(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("#[cfg(test)]") {
        out.push_str(&rest[..i]);
        let item = &rest[i..];
        let mut depth = 0usize;
        let mut end = item.len();
        for (at, c) in item.char_indices().skip("#[cfg(test)]".len()) {
            match c {
                '{' | '(' | '[' => depth += 1,
                ')' | ']' => depth = depth.saturating_sub(1),
                '}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        end = at + 1;
                        break;
                    }
                }
                ';' | ',' if depth == 0 => {
                    end = at + 1;
                    break;
                }
                _ => {}
            }
        }
        rest = &item[end..];
    }
    out.push_str(rest);
    out
}

#[test]
fn local_state_is_in_the_checkout_only_where_pinned() {
    let pinned: std::collections::BTreeMap<String, usize> = LOCAL_STATE_IN_CHECKOUT
        .iter()
        .map(|(f, n)| (f.to_string(), *n))
        .collect();
    let mut wrong = Vec::new();
    for (path, text) in production_sources() {
        let found = without_test_items(&text).matches("::in_checkout").count();
        let allowed = pinned.get(&path).copied().unwrap_or(0);
        if found != allowed {
            wrong.push(format!("{path}: {found} (pinned {allowed})"));
        }
    }
    assert!(
        wrong.is_empty(),
        "production code keeps local state in the checkout where it isn't pinned \
         (use `boot::local_state`, or pin it with a reason): {wrong:#?}"
    );
}

/// The crates that only call into oxplow-app: the RPC dispatch, the MCP
/// tools, the control plane (hooks, OTLP), the daemon and the desktop
/// shell. A write from one of them is a command on the bus, or a
/// service's own ingest — never its own.
const THIN_CALLERS: [&str; 6] = [
    "crates/oxplow-rpc",
    "crates/oxplow-mcp",
    "crates/oxplow-control-plane",
    "crates/oxplow-daemon",
    "crates/oxplow-tauri-ipc",
    "apps/desktop/src-tauri",
];

fn thin_caller(path: &str) -> bool {
    THIN_CALLERS
        .iter()
        .any(|p| path.starts_with(&format!("{p}/")))
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A thin caller's `clippy.toml`: the root one's settings, and every
/// database write, consent and credential call denied by type
/// ([`db_writes::denied`]).
fn thin_caller_clippy_toml() -> String {
    let root = repo_root();
    let base = std::fs::read_to_string(root.join("clippy.toml")).unwrap();
    let mut out = String::from(
        "# Generated by crates/oxplow-app/src/source_guards.rs\n\
         # (`thin_caller_clippy_configs_are_current`); rewrite it with\n\
         # OXPLOW_BLESS=1. The root clippy.toml's settings, then every\n\
         # database write, consent and credential call this crate may not\n\
         # make (.context/ipc-and-stores.md).\n\n",
    );
    out.push_str(&base);
    out.push_str("\ndisallowed-methods = [\n");
    for (path, reason) in db_writes::denied(&root) {
        out.push_str(&format!(
            "  {{ path = \"{path}\", reason = \"{reason}\" }},\n"
        ));
    }
    out.push_str("]\n");
    out
}

/// each thin caller's clippy denies, by type, what it may not
/// call — an alias, a store built in place, a trait path or a turbofish
/// is the same call to the compiler. The list is generated; a change to a
/// store regenerates it.
#[test]
fn thin_caller_clippy_configs_are_current() {
    let want = thin_caller_clippy_toml();
    let bless = std::env::var("OXPLOW_BLESS").is_ok_and(|v| v == "1");
    let mut stale = Vec::new();
    for krate in THIN_CALLERS {
        let file = repo_root().join(krate).join("clippy.toml");
        if bless {
            std::fs::write(&file, &want).unwrap();
        } else if std::fs::read_to_string(&file).ok().as_deref() != Some(want.as_str()) {
            stale.push(krate);
        }
    }
    assert!(
        stale.is_empty(),
        "stale clippy.toml (run with OXPLOW_BLESS=1): {stale:?}"
    );
}

/// a write is told by what its body does, not by its name — a
/// `get_or_create` writes, a trait's write is denied through the trait,
/// and a read through `Database::read` (always rolled back) is a read.
#[test]
fn the_write_classifier_tells_writes_from_reads() {
    let denied: BTreeSet<String> = db_writes::denied(&repo_root())
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    for write in [
        "oxplow_db::change_store::SqliteChangeStore::get_or_create",
        "oxplow_db::analytics_stores::SqliteUsageStore::record",
        "oxplow_domain::stores::ThreadStore::upsert",
        "oxplow_db::database::Database::transaction",
        "oxplow_db::database::Database::rehearse",
    ] {
        assert!(denied.contains(write), "{write} isn't denied");
    }
    for read in [
        "oxplow_domain::stores::ThreadStore::get",
        "oxplow_domain::stores::ThreadStore::list_for_stream",
        "oxplow_db::database::Database::read",
        "oxplow_db::semantic_layer::SemanticLayer::query_sql",
    ] {
        assert!(!denied.contains(read), "{read} is denied");
    }
}

/// The marker a thin caller's off-bus write carries, its reason a row of
/// the doc's table (`ipc-and-stores.md` "What stays off the bus").
const OFF_BUS: &str = "#[expect(clippy::disallowed_methods, reason = \"off the bus: ";

/// a thin caller's write through a store is listed off
/// the bus where it is made — `#[expect]`, so it fails once it no longer
/// writes — with a reason the doc's table gives; nothing else lifts the
/// denial.
#[test]
fn thin_caller_off_bus_writes_say_why() {
    let doc = std::fs::read_to_string(repo_root().join(".context/ipc-and-stores.md")).unwrap();
    let mut offenders = Vec::new();
    let mut listed = 0;
    for (path, text) in production_sources() {
        if !thin_caller(&path) {
            continue;
        }
        for (i, _) in text.match_indices("disallowed_methods") {
            // The whole attribute, however rustfmt laid it out.
            let start = text[..i].rfind("#[").unwrap_or(i);
            let end = text[i..].find(")]").map_or(text.len(), |e| i + e + 2);
            let attr = text[start..end]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .replace("( ", "(")
                .replace(" )", ")");
            let reason = attr
                .strip_prefix(OFF_BUS)
                .and_then(|r| r.strip_suffix("\")]"));
            match reason {
                Some(r) if doc.contains(r) => listed += 1,
                _ => {
                    let line = text[..i].lines().count();
                    offenders.push(format!("{path}:{line}: {attr}"));
                }
            }
        }
    }
    assert_eq!(
        offenders,
        Vec::<String>::new(),
        "lift the denial only with `{OFF_BUS}<a row of the doc's off-bus table>\")]`"
    );
    assert!(listed > 0, "the scan saw no off-bus write");
}

/// The `OxplowEvent` variants, as the wire names them (`kind`, camelCase).
fn event_kinds() -> Vec<String> {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/events.rs"))
        .unwrap();
    let body = &src[src.find("pub enum OxplowEvent {").unwrap()..];
    let body = &body[..body.find("\n}").unwrap()];
    body.lines()
        .filter(|l| l.starts_with("    ") && !l.starts_with("     "))
        .map(str::trim)
        .filter(|l| l.starts_with(|c: char| c.is_ascii_uppercase()))
        .map(|l| {
            let name: String = l.chars().take_while(|c| c.is_alphanumeric()).collect();
            let mut kind = name[..1].to_lowercase();
            kind.push_str(&name[1..]);
            kind
        })
        .collect()
}

/// P8.A2: every UI event has a listener in the renderer — one nobody hears
/// is a write path's leftover, and its readers re-read a dataset instead.
#[test]
fn every_ui_event_has_a_listener() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/desktop/src");
    let mut text = String::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if path.is_dir() {
                if name != "generated" {
                    stack.push(path);
                }
            } else if (name.ends_with(".ts") || name.ends_with(".tsx")) && !name.contains(".test.")
            {
                text.push_str(&std::fs::read_to_string(&path).unwrap_or_default());
            }
        }
    }
    // Read only inside the daemon: the live datasets that follow it
    // (`v_file`, `v_branch_divergence`, …) and the snapshot
    // capture. The renderer re-reads those datasets, so it needs no listener.
    // A credential's news (`v_provider_credential`, a sign-in's end) is the
    // same: the datasets that follow it are re-read, and a sign-in's own end
    // is the host's answer to the component that asked. The host's devices
    // and settings (`v_host_device`, `v_host_settings`) likewise.
    const DAEMON_ONLY: &[&str] = &["vcsRefsChanged", "credentialChanged", "hostChanged"];
    let unheard: Vec<String> = event_kinds()
        .into_iter()
        .filter(|k| !DAEMON_ONLY.contains(&k.as_str()))
        .filter(|k| !text.contains(&format!("\"{k}\"")))
        .collect();
    assert_eq!(unheard, Vec::<String>::new());
}

/// every UI event has a pinned emitter — a variant the renderer
/// listens for that nothing sends leaves its view stale.
#[test]
fn every_ui_event_has_an_emitter() {
    let emitted: BTreeSet<String> = EMITTERS
        .iter()
        .map(|(variant, _)| {
            let mut kind = variant[..1].to_lowercase();
            kind.push_str(&variant[1..]);
            kind
        })
        .collect();
    let silent: Vec<String> = event_kinds()
        .into_iter()
        .filter(|k| !emitted.contains(k))
        .collect();
    assert_eq!(silent, Vec::<String>::new());
}

/// The scan's own rule: a file's tests are cut off at its `#[cfg(test)]`
/// test module, whatever other attributes stand before `mod tests` (a
/// module that runs on Unix only).
#[test]
fn a_files_test_module_is_not_production_whatever_its_attributes() {
    let plain = "fn a() {}\n#[cfg(test)]\nmod tests { fn b() {} }\n";
    assert_eq!(production_part(plain), "fn a() {}\n");
    let unix = "fn a() {}\n#[cfg(test)]\n#[cfg(unix)]\nmod tests { fn b() {} }\n";
    assert_eq!(production_part(unix), "fn a() {}\n");
    let not_a_module = "fn a() {}\n#[cfg(test)]\nfn helper() {}\n";
    assert_eq!(production_part(not_a_module), not_a_module);
}

/// P7.B6's guard: nothing listens to the in-memory bus but the `/events`
/// forwarder that hands it to the renderer. Backend work listens to the
/// event pump, an asset, the ref moves or the extension catalog's signal.
#[test]
fn the_bus_has_one_listener() {
    let allowed = [
        "crates/oxplow-daemon/src/lib.rs",
        "crates/oxplow-app/src/events.rs",
    ];
    let listeners: Vec<String> = production_sources()
        .into_iter()
        .filter(|(path, text)| text.contains(".subscribe_ui(") && !allowed.contains(&path.as_str()))
        .map(|(path, _)| path)
        .collect();
    assert_eq!(listeners, Vec::<String>::new());
}

/// The scan's own rule: a module declared for tests only isn't production,
/// whatever its file is called (`providers/tests.rs`, `test_fixtures.rs`).
#[test]
fn a_test_only_module_is_not_production() {
    assert_eq!(
        test_only_modules(
            "pub mod a;\n#[cfg(test)]\npub mod sim;\n#[cfg(test)]\nmod tests;\n#[cfg(test)]\npub(crate) mod fixtures;\n#[cfg(test)]\nmod inline { }\n#[cfg(test)]\nfn helper() {}\n"
        ),
        vec!["sim", "tests", "fixtures"]
    );
    let sources: Vec<String> = production_sources().into_iter().map(|(p, _)| p).collect();
    let has = |p: &str| sources.iter().any(|s| s == p);
    assert!(has("crates/oxplow-app/src/providers/registry.rs"));
    assert!(!has("crates/oxplow-app/src/providers/tests.rs"));
    assert!(!has("crates/oxplow-app/src/test_fixtures.rs"));
}

/// What marks code kept for an old shape: a general
/// word, matched case-insensitively, and the names of shims already
/// removed, so neither comes back under any name.
const LEGACY_MARKERS: &[&str] = &[
    "legacy",
    "back-compat",
    "backcompat",
    "backward compat",
    "backwards compat",
    "backward-compat",
    "older shape",
    "old shape",
    "deprecated alias",
    "#[deprecated",
    "@deprecated",
    "compat shim",
    "for compatibility",
    "api compatibility",
    "old data",
    "migrate_v1",
    "migrate_gauges",
    "gauges_to_collectors",
    "gauges_retired",
    "extension migrate",
    "hook_bridge.py",
];

/// Lines that carry a marker and stay, each with why: `(file, a piece of
/// the line, reason)`. A row that no longer matches is stale.
const LEGACY_KEPT: &[(&str, &str, &str)] = &[];

/// The desktop's own TypeScript, tests and generated bindings aside.
fn desktop_sources() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut out = Vec::new();
    let mut stack = vec![root.join("apps/desktop/src")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if path.is_dir() {
                if name != "generated" {
                    stack.push(path);
                }
            } else if (name.ends_with(".ts") || name.ends_with(".tsx")) && !name.contains(".test.")
            {
                let rel = path
                    .strip_prefix(&root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, std::fs::read_to_string(&path).unwrap_or_default()));
            }
        }
    }
    out
}

/// no production source keeps a shim, alias or migrator
/// for an old shape — a manifest without `manifest: 2`, a `gauges:`
/// block, an old slot name, an old impact kind are errors, not
/// conversions. Any line naming one (`LEGACY_MARKERS`) is either gone or
/// listed in `LEGACY_KEPT` with why it stays.
#[test]
fn no_legacy_shims() {
    let mut found = Vec::new();
    let mut used = BTreeSet::new();
    for (path, text) in production_sources().into_iter().chain(desktop_sources()) {
        for (n, line) in text.lines().enumerate() {
            let lower = line.to_lowercase();
            if !LEGACY_MARKERS.iter().any(|m| lower.contains(m)) {
                continue;
            }
            match LEGACY_KEPT
                .iter()
                .position(|(p, piece, _)| *p == path && line.contains(piece))
            {
                Some(i) => {
                    used.insert(i);
                }
                None => found.push(format!("{path}:{}: {}", n + 1, line.trim())),
            }
        }
    }
    assert_eq!(
        found,
        Vec::<String>::new(),
        "remove the old shape, or list the line in LEGACY_KEPT with why it stays"
    );
    let stale: Vec<_> = LEGACY_KEPT
        .iter()
        .enumerate()
        .filter(|(i, _)| !used.contains(i))
        .map(|(_, k)| k)
        .collect();
    assert!(
        stale.is_empty(),
        "LEGACY_KEPT rows that match nothing: {stale:?}"
    );
}

/// The names of this machine's own files and folders. Only
/// `oxplow_config::layout::Layout` joins them to a checkout or the
/// local-state folder (`.context/architecture.md` "Local state never
/// lives in the checkout"); a production string naming one of them
/// beside `.oxplow` is a hand-built path that moves at the wrong time.
const LOCAL_STATE_NAMES: &[&str] = &[
    "local.sqlite",
    "local.yaml",
    "instance.lock",
    "daemon.json",
    "extensions-data",
    "runtime",
];

/// The statements of `text` (cut at `;`, comments dropped) that name
/// `.oxplow` in a string beside one of [`LOCAL_STATE_NAMES`], as the same
/// literal (`".oxplow/local.sqlite"`) or another one in the statement
/// (`.join(".oxplow").join("local.sqlite")`).
fn hand_built_local_paths(text: &str) -> Vec<String> {
    let code: String = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    code.split(';')
        .filter_map(|statement| {
            let literals: Vec<&str> = statement.split('"').skip(1).step_by(2).collect();
            let names_oxplow = literals.iter().any(|l| l.contains(".oxplow"));
            let names_local = literals.iter().any(|l| {
                LOCAL_STATE_NAMES.iter().any(|name| {
                    l == name
                        || l.contains(&format!("/{name}"))
                        || l.contains(&format!("{name}/"))
                        || l.contains(&format!(".{name}"))
                })
            });
            (names_oxplow && names_local).then(|| statement.trim().to_string())
        })
        .collect()
}

/// No production code joins a local-state name to `.oxplow` by hand: the
/// paths are `Layout`'s (`crates/oxplow-config/src/layout.rs`), so that
/// moving them is one edit.
#[test]
fn local_state_paths_come_from_the_layout() {
    let found: Vec<String> = production_sources()
        .into_iter()
        .filter(|(path, _)| {
            // `layout.rs` is the one place; `#[path = "x_tests.rs"]` test modules
            // are test code the module scan cannot see.
            path != "crates/oxplow-config/src/layout.rs" && !path.ends_with("_tests.rs")
        })
        .flat_map(|(path, text)| {
            hand_built_local_paths(&text)
                .into_iter()
                .map(move |statement| format!("{path}: {statement}"))
        })
        .collect();
    assert_eq!(
        found,
        Vec::<String>::new(),
        "build the path from `oxplow_config::layout::Layout`, not by hand"
    );
}

#[test]
fn the_local_state_scan_sees_a_hand_built_path() {
    let built = [
        r#"let db = project.join(".oxplow/local.sqlite");"#,
        r#"let db = project.join(".oxplow").join("local.sqlite");"#,
        r#"let t = format!("{x}/.oxplow/runtime/temp");"#,
        r#"let d = root.join(".oxplow").join("extensions-data");"#,
    ];
    for text in built {
        assert_eq!(hand_built_local_paths(text).len(), 1, "{text}");
    }
    let fine = [
        r#"let p = project.join(".oxplow/project.yaml");"#,
        r#"let p = project.join(".oxplow/extensions").join("runtime-helper");"#,
        r#"let n = "runtime"; let m = ".oxplow";"#,
        "// project.join(\".oxplow/local.yaml\")\nlet x = 1;",
        r#"let s = layout.db();"#,
    ];
    for text in fine {
        assert!(hand_built_local_paths(text).is_empty(), "{text}");
    }
}

/// The workspace's test doubles, by their names' convention: a crate
/// that stands in for a service in tests is `<name>-fake` or `<name>-sim`.
fn is_test_double(name: &str) -> bool {
    name.ends_with("-fake") || name.ends_with("-sim")
}

/// a test double (the stand-in OAuth server signs anyone in; the
/// fakes answer whatever a test scripts) is a dev-dependency only — no
/// workspace crate reaches one through a normal or build edge of the
/// **resolved** graph (`cargo metadata`), however its manifest spells
/// the dependency (a `[dependencies.x]` table, a renamed `package =`, the
/// unified-deps crate).
#[test]
fn no_test_double_is_a_production_dependency() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = std::process::Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--offline", "--locked"])
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let name_of: std::collections::HashMap<&str, &str> = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["id"].as_str().unwrap(), p["name"].as_str().unwrap()))
        .collect();
    // Each package's normal and build edges.
    let edges: std::collections::HashMap<&str, Vec<&str>> = meta["resolve"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            let shipped = n["deps"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|d| {
                    d["dep_kinds"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|k| k["kind"].as_str() != Some("dev"))
                })
                .map(|d| d["pkg"].as_str().unwrap())
                .collect();
            (n["id"].as_str().unwrap(), shipped)
        })
        .collect();
    let members: Vec<&str> = meta["workspace_members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap())
        .collect();
    let doubles: BTreeSet<&str> = members
        .iter()
        .map(|m| name_of[m])
        .filter(|n| is_test_double(n))
        .collect();
    for double in [
        "oxplow-oauth-sim",
        "oxplow-ai-fake",
        "oxplow-provider-fake",
        // The browser suite's daemon: secrets in memory.
        "oxplow-daemon-sim",
    ] {
        assert!(
            doubles.contains(double),
            "{double} isn't seen as a test double"
        );
    }
    let mut offenders = Vec::new();
    for member in members.iter().filter(|m| !is_test_double(name_of[*m])) {
        let mut seen = BTreeSet::new();
        let mut stack = vec![(*member, vec![name_of[member]])];
        while let Some((id, path)) = stack.pop() {
            for dep in edges.get(id).into_iter().flatten() {
                if !seen.insert(*dep) {
                    continue;
                }
                let mut via = path.clone();
                via.push(name_of[dep]);
                if doubles.contains(name_of[dep]) {
                    offenders.push(via.join(" → "));
                } else {
                    stack.push((dep, via));
                }
            }
        }
    }
    assert_eq!(offenders, Vec::<String>::new(), "a test double ships");
}

/// P10: a sign-in's redirect is caught by the desktop shell, never the
/// core — so it lands where the person's browser is, with a remote daemon
/// too. The listener is its own crate (`oxplow-oauth-redirect`, the
/// shell's), which no core crate uses; the providers bind no socket at
/// all.
#[test]
fn the_core_never_binds_a_socket_for_a_sign_in() {
    const CORE: &[&str] = &[
        "crates/oxplow-app/",
        "crates/oxplow-rpc/",
        "crates/oxplow-daemon/",
        "crates/oxplow-mcp/",
        "crates/oxplow-control-plane/",
    ];
    let offenders: Vec<String> = production_sources()
        .into_iter()
        .filter(|(path, _)| CORE.iter().any(|c| path.starts_with(c)))
        .filter(|(path, text)| {
            text.contains("RedirectListener")
                || text.contains("oxplow_oauth_redirect")
                || (path.starts_with("crates/oxplow-app/src/providers/")
                    && text.contains("TcpListener"))
        })
        .map(|(path, _)| path)
        .collect();
    assert!(offenders.is_empty(), "{offenders:#?}");
}

/// there is no tmux in the app — agents and shells run as
/// direct PTYs. No tracked source, manifest, script or CI file names it.
/// Prose (`docs/`, `.context/`, `DEV.md`) may say it's gone or suggest
/// a person's own multiplexer; `.oxplow/` is this repo's config, not the
/// app; this guard names it to look for it.
#[test]
fn no_tmux_in_the_app() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = std::process::Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(&root)
        .output()
        .expect("git ls-files");
    let named: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|path| {
            ["crates/", "apps/", "tests-e2e/", "scripts/", ".github/"]
                .iter()
                .any(|dir| path.starts_with(dir))
                || matches!(*path, "Cargo.toml" | "package.json")
        })
        .filter(|path| !path.ends_with("source_guards.rs"))
        .filter(|path| {
            std::fs::read(root.join(path)).is_ok_and(|bytes| {
                String::from_utf8_lossy(&bytes)
                    .to_ascii_lowercase()
                    .contains("tmux")
            })
        })
        .map(str::to_string)
        .collect();
    assert_eq!(named, Vec::<String>::new());
}

/// What core may not do with its own implementations (`.context/work-tracking.md`
/// "Capabilities"): name a bundled extension (`oxplow-bundled`,
/// `oxplow-foundation`) as a value outside `bundled_extensions.rs` and the
/// `build.rs` that generates its file lists (its contributions are what any extension's
/// are), or compare a provider id with oxplow's to decide how to treat
/// it. Each `(file, pattern)` still here says why.
#[rustfmt::skip]
const SPECIAL_CASES: &[(&str, &str, &str)] = &[
    ("crates/oxplow-domain/src/capability.rs", "== \"oxplow\"", "the reserved provider id"),
    // The same reservation for filesystems: no extension's filesystem id
    // falls in `oxplow:`, the namespace of oxplow's own.
    ("crates/oxplow-app/src/providers/filesystems.rs", "== \"oxplow\"", "the reserved filesystem namespace"),
    // The URI grammar: a contribution's resource is oxplow's own
    // (`oxplow/dataset`), whichever extension implements it — a fact of the
    // naming, not a decision about how to treat an implementation.
    ("crates/oxplow-domain/src/contribution.rs", "== \"oxplow\"", "a contribution's resource is oxplow's"),
    ("crates/oxplow-domain/src/uri/build.rs", "!= \"oxplow\"", "a contribution's key param is its kind's name"),
    // What a project that names no extensions runs: the one that ships.
];

/// Each `(file, pattern)` in production code, comments left out.
fn special_cases() -> BTreeSet<(String, String)> {
    const PATTERNS: &[&str] = &[
        "\"oxplow-bundled\"",
        "\"oxplow-bundled/",
        "\"oxplow-foundation\"",
        "\"oxplow-foundation/",
        "== OXTASK",
        "!= OXTASK",
        "== \"oxplow\"",
        "!= \"oxplow\"",
        "\"oxplow\" ==",
        "\"oxplow\" !=",
    ];
    let mut out = BTreeSet::new();
    for (path, text) in production_sources() {
        if path.ends_with("/bundled_extensions.rs") || path.ends_with("crates/oxplow-app/build.rs")
        {
            continue;
        }
        for line in text.lines().filter(|l| !l.trim_start().starts_with("//")) {
            for pattern in PATTERNS.iter().filter(|p| names(line, p)) {
                out.insert((path.clone(), pattern.to_string()));
            }
        }
    }
    out
}

/// Whether `line` has `pattern`, a whole identifier at its end (`==
/// OXPLOW`, not `== OXPLOW_CONFIG_FILE`).
fn names(line: &str, pattern: &str) -> bool {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    line.match_indices(pattern)
        .any(|(i, _)| !pattern.ends_with(ident) || !line[i + pattern.len()..].starts_with(ident))
}

/// Core treats its own implementations as any other's: a special case is
/// pinned in [`SPECIAL_CASES`] with its reason, and goes when it's fixed.
#[test]
fn core_never_special_cases_its_own_implementations() {
    let pinned: BTreeSet<(String, String)> = SPECIAL_CASES
        .iter()
        .map(|(f, p, _)| (f.to_string(), p.to_string()))
        .collect();
    let found = special_cases();
    let unlisted: Vec<_> = found.difference(&pinned).collect();
    let gone: Vec<_> = pinned.difference(&found).collect();
    assert!(
        unlisted.is_empty() && gone.is_empty(),
        "core's special cases changed.\nunlisted (go through the capability registry instead): {unlisted:#?}\nno longer there (drop from SPECIAL_CASES): {gone:#?}"
    );
}

/// Who takes a stream's worktree as a path on this machine
/// (`WorktreeRoot::local_path`, `into_local_path`): the providers that
/// reach a workspace on its host — files, VCS, language servers, collectors
/// — and, as a ratchet, the callers that still do it themselves. A new
/// caller goes through a provider instead; the list only shrinks. Each says
/// why.
#[rustfmt::skip]
const WORKTREE_PATH_USERS: &[(&str, &str)] = &[
    // The providers proper.
    ("crates/oxplow-app/src/workspace_files.rs", "the workspace files provider"),
    ("crates/oxplow-app/src/filesystems/local.rs", "the local filesystem: a stream's worktree as files"),
    ("crates/oxplow-app/src/vcs/reads.rs", "the VCS provider's reads"),
    ("crates/oxplow-app/src/commands/vcs.rs", "the VCS commands' runner"),
    ("crates/oxplow-app/src/branch_reconciler.rs", "reconciles each worktree's branch through the VCS provider"),
    ("crates/oxplow-app/src/commit_indexer.rs", "indexes each worktree's commits through the VCS provider"),
    ("crates/oxplow-app/src/code_intel.rs", "the language servers run in the worktree"),
    ("crates/oxplow-app/src/collector_runner.rs", "collectors run in the worktree"),
    ("crates/oxplow-app/src/collection.rs", "test runs and their reports are in the worktree"),
    // The ratchet: callers that reach the filesystem themselves.
    ("crates/oxplow-app/src/change_analysis.rs", "reads a change's files directly"),
    ("crates/oxplow-app/src/ref_read.rs", "`oxplow_read` reads a file at a revision and a page in the caller's worktree"),
    ("crates/oxplow-app/src/commands/agent_reads/collectors.rs", "previews a collector from the caller's worktree"),
    ("crates/oxplow-app/src/commands/agent_reads/extensions.rs", "checks an extension in the caller's worktree"),
    ("crates/oxplow-app/src/commands/agent_reads/vcs.rs", "diffs the caller's worktree"),
    ("crates/oxplow-app/src/commands/agent_reads/page_tools.rs", "reads a stream's draft of an extension from its checkout"),
    ("crates/oxplow-app/src/commands/credentials.rs", "a collector's credential is declared by its extension in the primary checkout"),
    ("crates/oxplow-rpc/src/commands/trees.rs", "the file-tree RPCs"),
];

/// A worktree path is reached only through a provider on its host
/// (`.context/vcs.md` "Around the provider").
#[test]
fn only_workspace_providers_take_a_local_path() {
    let pinned: BTreeSet<String> = WORKTREE_PATH_USERS
        .iter()
        .map(|(f, _)| f.to_string())
        .collect();
    let found: BTreeSet<String> = production_sources()
        .into_iter()
        .filter(|(path, _)| !path.ends_with("/worktrees.rs"))
        .filter(|(_, text)| {
            text.lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .any(|line| line.contains(".local_path()") || line.contains(".into_local_path()"))
        })
        .map(|(path, _)| path)
        .collect();
    let unlisted: Vec<_> = found.difference(&pinned).collect();
    let gone: Vec<_> = pinned.difference(&found).collect();
    assert!(
        unlisted.is_empty() && gone.is_empty(),
        "who takes a worktree as a local path changed.\nunlisted (go through a workspace provider instead): {unlisted:#?}\nno longer there (drop from WORKTREE_PATH_USERS): {gone:#?}"
    );
}

/// Where an agent harness may be named in production code: the harness
/// crates (`HARNESS_CRATES`, all of them) and the files listed here.
/// Everything else goes through `AgentHarness` and the harness registry,
/// whichever harnesses are declared (`.context/agent-model.md`). Each file
/// still here says why.
#[rustfmt::skip]
const HARNESS_IMPLEMENTATION: &[(&str, &str)] = &[];

/// The crates that implement harnesses.
const HARNESS_CRATES: &[&str] = &["crates/oxplow-harnesses/", "crates/oxplow-harness-fake/"];

/// Production files outside the harness crates that name a harness's own
/// pieces — its CLI's flags, env markers, metric names, tool names,
/// instruction files (comments left out).
fn harness_namers() -> BTreeSet<String> {
    const PATTERNS: &[&str] = &[
        "CLAUDECODE",
        "CLAUDE_CODE_",
        "claude_code.token",
        "codex.turn.token",
        "apply_patch",
        "OPENCODE_CONFIG_CONTENT",
        "--plugin-dir",
        "--append-system-prompt",
        ".claude/",
        "CLAUDE.md",
        // Its tools' names: core reads a call's kind
        // (`oxplow_domain::agent::tool`), never what a harness calls it.
        "\"Edit\"",
        "\"Write\"",
        "\"MultiEdit\"",
        "\"NotebookEdit\"",
        "\"Bash\"",
        "\"Task\"",
        "\"ExitPlanMode\"",
        "\"AskUserQuestion\"",
        "\"WebFetch\"",
        "\"tool_name\"",
    ];
    let mut out = BTreeSet::new();
    for (path, text) in production_sources() {
        if HARNESS_CRATES.iter().any(|c| path.starts_with(c)) {
            continue;
        }
        let named = text
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .any(|line| PATTERNS.iter().any(|p| line.contains(p)));
        if named {
            out.insert(path);
        }
    }
    out
}

/// Nothing outside the harness implementations knows one harness from
/// another.
#[test]
fn only_harness_implementations_name_a_harness() {
    let pinned: BTreeSet<String> = HARNESS_IMPLEMENTATION
        .iter()
        .map(|(f, _)| f.to_string())
        .collect();
    let found = harness_namers();
    let unlisted: Vec<_> = found.difference(&pinned).collect();
    let gone: Vec<_> = pinned.difference(&found).collect();
    assert!(
        unlisted.is_empty() && gone.is_empty(),
        "who names a harness changed.\nunlisted (go through AgentHarness instead): {unlisted:#?}\nno longer there (drop from HARNESS_IMPLEMENTATION): {gone:#?}"
    );
}

/// The files of core that may name a language, each with why. A language
/// is an extension's (`.context/language-support.md`): everything else
/// reads the language set.
#[rustfmt::skip]
const LANGUAGE_NAMERS: &[(&str, &str)] = &[
    ("crates/oxplow-app/src/collection.rs", "`shell_script_of`: `bash` the program, which runs the command it is given"),
    ("crates/oxplow-code-metrics/src/spec.rs", "`native_grammar`: the one table of the grammars compiled into oxplow"),
    ("crates/oxplow-domain/src/language_id.rs", "highlighting fallback for undeclared extensions"),
];

/// Every language id the checkout's extensions declare (each `languages:`
/// entry's `id`), quoted as Rust spells a string, less the ones that are
/// also something else in core. Aliases (`shell`, `js`) and ids of two
/// letters or fewer (`go`, `c`) are ordinary strings too often to tell.
fn declared_language_names() -> BTreeSet<String> {
    // Also the scripting runtime's name, or a data format core reads and
    // writes, not the language.
    const ALSO_SOMETHING_ELSE: &[&str] = &["starlark", "json", "yaml", "html", "css"];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    let mut out = BTreeSet::new();
    for entry in std::fs::read_dir(&root)
        .expect("the extensions folder")
        .flatten()
    {
        let Ok(text) = std::fs::read_to_string(entry.path().join("extension.yaml")) else {
            continue;
        };
        let doc: serde_yaml::Value = serde_yaml::from_str(&text).expect("a manifest");
        for lang in doc
            .get("languages")
            .and_then(|l| l.as_sequence())
            .into_iter()
            .flatten()
        {
            if let Some(id) = lang.get("id").and_then(|v| v.as_str()) {
                if id.len() > 2 && !ALSO_SOMETHING_ELSE.contains(&id) {
                    out.insert(format!("\"{id}\""));
                }
            }
        }
    }
    assert!(
        out.contains("\"rust\""),
        "the packs' languages were read: {out:?}"
    );
    out
}

/// The production files that name a declared language by its id, as a
/// quoted string.
fn language_namers() -> BTreeSet<String> {
    let names = declared_language_names();
    let mut out = BTreeSet::new();
    for (path, text) in production_sources() {
        if path.ends_with("/for_tests.rs") {
            continue;
        }
        let named = text
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .any(|line| names.iter().any(|id| line.contains(id.as_str())));
        if named {
            out.insert(path);
        }
    }
    out
}

/// Core names no language: a language is a language pack's (or any
/// extension's) `languages:` entry, and core reads the set the enabled
/// extensions declare.
#[test]
fn core_names_no_language() {
    let pinned: BTreeSet<String> = LANGUAGE_NAMERS.iter().map(|(f, _)| f.to_string()).collect();
    let found = language_namers();
    let unlisted: Vec<_> = found.difference(&pinned).collect();
    let gone: Vec<_> = pinned.difference(&found).collect();
    assert!(
        unlisted.is_empty() && gone.is_empty(),
        "who names a language changed.\nunlisted (read the language set instead): {unlisted:#?}\nno longer there (drop from LANGUAGE_NAMERS): {gone:#?}"
    );
}

/// oxplow never wakes an agent with what it delivers
/// (`.context/agent-model.md` "Native messaging"): what it gives an agent
/// reaches it only in the context of a prompt someone else started. So
/// nothing in production code names a surface that would wake one — a
/// harness's server prompt (opencode's `prompt_async`), Claude Code's
/// channels, or its inbox socket outside the harness that scrubs it from a
/// child's environment.
#[test]
fn nothing_wakes_an_agent_with_what_oxplow_delivers() {
    const WAKING: &[&str] = &[
        "prompt_async",
        "claude/channel",
        "CLAUDE_CODE_MESSAGING_SOCKET",
    ];
    const SCRUBS_THE_SOCKET: &str = "crates/oxplow-harnesses/src/claude.rs";
    let mut offenders = Vec::new();
    for (path, text) in production_sources() {
        for line in text.lines().filter(|l| !l.trim_start().starts_with("//")) {
            for w in WAKING {
                if line.contains(w) && !(path == SCRUBS_THE_SOCKET && w.starts_with("CLAUDE_")) {
                    offenders.push(format!("{path}: names `{w}`"));
                }
            }
        }
    }
    assert_eq!(offenders, Vec::<String>::new());
}

/// Where core's old task tables may still be named in production code:
/// the files listed here. Tasks are the task model's (`.context/tasks.md`) and
/// core's old task tables are dropped, so nothing is listed.
#[rustfmt::skip]
const TASK_IMPLEMENTATION: &[(&str, &str)] = &[];

/// Production files outside the task crate that name oxplow's task list
/// (comments left out).
fn task_implementation_readers() -> BTreeSet<String> {
    const PATTERNS: &[&str] = &[
        "oxplow_oxtask",
        "OxtaskId",
        "oxtask_of_task_ref",
        "FROM oxtask",
        "JOIN oxtask",
        "oxtask_note",
        "oxtask_link",
        "SqliteOxtaskStore",
        "TaskService",
        "task_store",
        "SqliteOxtaskNoteStore",
    ];
    let mut out = BTreeSet::new();
    for (path, text) in production_sources() {
        let named = text
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .any(|line| PATTERNS.iter().any(|p| line.contains(p)));
        if named {
            out.insert(path);
        }
    }
    out
}

/// Nothing outside oxplow's own implementation reads its task list.
#[test]
fn only_oxplows_implementation_names_its_task_list() {
    let pinned: BTreeSet<String> = TASK_IMPLEMENTATION
        .iter()
        .map(|(f, _)| f.to_string())
        .collect();
    let found = task_implementation_readers();
    let unlisted: Vec<_> = found.difference(&pinned).collect();
    let gone: Vec<_> = pinned.difference(&found).collect();
    assert!(
        unlisted.is_empty() && gone.is_empty(),
        "who names oxplow's task list changed.\nunlisted (read the task interface instead): {unlisted:#?}\nno longer there (drop from TASK_IMPLEMENTATION): {gone:#?}"
    );
}

/// Code without its comments (a doc comment may name an example ref).
fn without_comments(text: &str) -> String {
    text.lines()
        .map(|line| match line.find("//") {
            // A `//` inside a string literal (`"file://"`) is code.
            Some(i) if line[..i].matches('"').count() % 2 == 0 => &line[..i],
            _ => line,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every place production code spells or splits a ref of a core kind by
/// hand, as `path:line text`.
fn hand_made_refs() -> Vec<String> {
    use regex::Regex;
    let kinds: Vec<String> = oxplow_domain::uri::resources::foundation()
        .clone()
        .resources()
        .map(|r| r.name.name().to_string())
        .collect();
    let alternation = kinds.join("|");
    // A string literal that begins with `<kind>:` and goes on (`"file:{p}"`,
    // `"request:"`, `strip_prefix("wiki:")`) — a prefix being written or
    // matched; `"file: {}"` (a message) has a space after the colon.
    let literal = Regex::new(&format!(r#"["'](?:{alternation}):[^\s]"#)).expect("a fixed pattern");
    // A ref-named value split at its colon.
    let split = Regex::new(
        r"(?i)ref\w*(?:\(\))?\s*\.\s*(?:split_once|splitn|rsplit_once)\(\s*(?:2\s*,\s*)?':'",
    )
    .expect("a fixed pattern");
    let mut out = Vec::new();
    for (path, text) in production_sources() {
        // A task tracker builds its own items' refs; the grammar module is the
        // one place a prefix is written, and a preference scope's `resource:` and
        // `component:` prefixes name a scope, not a URI.
        if path.starts_with("crates/oxplow-domain/src/uri/")
            || path == "crates/oxplow-db/src/ui_preference_store.rs"
            || path == "crates/oxplow-oxtask/src/refs.rs"
        {
            continue;
        }
        for (i, line) in without_comments(&text).lines().enumerate() {
            if literal.is_match(line) || split.is_match(line) {
                out.push(format!("{path}:{} {}", i + 1, line.trim()));
            }
        }
    }
    out
}

/// A ref's owner spells it and everyone else carries it: production code
/// builds a ref with `oxplow_domain::uri::build` and reads one with
/// `parse_as` / `id_of` / `parse_kind` / `Uri::parse`, never with
/// `format!("oxplow:oxplow/request?id=…")`, `strip_prefix("wiki:")` or a split at the colon
/// (`.context/resources.md`, "Using refs"). The kept list is empty.
#[test]
fn refs_are_built_and_parsed_through_the_grammar() {
    let offenders = hand_made_refs();
    assert!(
        offenders.is_empty(),
        "{} hand-built or hand-parsed refs:\n{}",
        offenders.len(),
        offenders.join("\n")
    );
}

/// The scripts, page queries and dataset SQL the repo ships, and the Rust
/// files that embed Starlark templates, as `(repo-relative path, text)`.
fn script_and_sql_sources() -> Vec<(String, String)> {
    let root = repo_root();
    let mut out = Vec::new();
    let mut stack: Vec<PathBuf> = [
        "extensions",
        "examples/extensions",
        "oxplow/collectors",
        "crates/oxplow-script/src/metrics",
        "crates/oxplow-db/datasets",
        "crates/oxplow-sdk/src",
    ]
    .iter()
    .map(|p| root.join(p))
    .collect();
    stack.push(root.join("crates/oxplow-app/src/metric_scaffold.rs"));
    while let Some(path) = stack.pop() {
        if path.is_dir() {
            let Ok(entries) = std::fs::read_dir(&path) else {
                continue;
            };
            stack.extend(entries.flatten().map(|e| e.path()));
            continue;
        }
        let rel = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let wanted = rel.ends_with(".star")
            || rel.ends_with(".sql")
            || (rel.ends_with(".yaml") && rel.contains("/pages/"))
            || rel.starts_with("crates/oxplow-sdk/src") && rel.ends_with(".rs")
            || rel.ends_with("metric_scaffold.rs");
        if wanted {
            out.push((rel, std::fs::read_to_string(&path).unwrap_or_default()));
        }
    }
    out.sort();
    out
}

/// Every place a script, page query or dataset SQL spells or takes apart a
/// ref of a core kind by hand, as `path:line text`. A kind's owning dataset
/// (a resource's `resolve` view) spells its prefix in its `uri`
/// column and is exempt.
fn hand_made_script_refs() -> Vec<String> {
    use regex::Regex;
    let kinds: Vec<String> = oxplow_domain::uri::resources::foundation()
        .clone()
        .resources()
        .map(|r| r.name.name().to_string())
        .collect();
    let alt = kinds.join("|");
    let patterns = [
        // `"file:" + path`, `'oxplow:oxplow/request?id=req' || id`, `"oxplow:oxplow/page?a=&page=x" || ref`.
        format!(r#"["'](?:{alt}):[^"'\s]*["']\s*(?:\+|\|\|)"#),
        // `x + "file:"`, `x || 'wiki:'`.
        format!(r#"(?:\+|\|\|)\s*["'](?:{alt}):"#),
        // `startswith("oxplow:oxplow/request?id=req")`, `len("oxplow:oxplow/request?id=req")`, `length('task:' || …)`.
        format!(r#"(?i)(?:startswith|endswith|len|length)\(\s*["'](?:{alt}):"#),
    ]
    .map(|p| Regex::new(&p).expect("a fixed pattern"));
    let owners: BTreeSet<String> = oxplow_domain::uri::resources::foundation()
        .clone()
        .resources()
        .filter_map(|r| r.resolve.as_ref())
        .map(|view| {
            format!(
                "crates/oxplow-db/datasets/{}.sql",
                view.trim_start_matches("v_")
            )
        })
        .collect();
    let mut out = Vec::new();
    for (path, text) in script_and_sql_sources() {
        if owners.contains(&path) {
            continue;
        }
        for (i, line) in text.lines().enumerate() {
            if patterns.iter().any(|p| p.is_match(line)) {
                out.push(format!("{path}:{} {}", i + 1, line.trim()));
            }
        }
    }
    out
}

/// A URI's owner spells it and everyone else carries it: scripts build a
/// URI with `uri.build` and read one with `uri.id` / `uri.parse`, and SQL
/// selects or joins on the owning dataset's `uri` column — never
/// `"file:" + path`, `'oxplow:oxplow/request?id=req' || id`, `startswith("oxplow:oxplow/request?id=req")`
/// (`.context/resources.md`, "Using refs"). The kept list is empty.
#[test]
fn scripts_and_sql_carry_refs_rather_than_spelling_them() {
    let offenders = hand_made_script_refs();
    assert!(
        offenders.is_empty(),
        "{} hand-built or hand-parsed refs in scripts and SQL:\n{}",
        offenders.len(),
        offenders.join("\n")
    );
}

/// A shipped effect or collector that reacts to a type with more than
/// one registered version has a fixture at an older `v` — proof it
/// still works once the event is carried to the newest. (Today none
/// does: every type they react to has one version registered. This
/// fails the day one does, until the fixture is written.)
#[test]
fn shipped_scripts_that_react_to_a_versioned_type_prove_an_older_version() {
    use std::collections::{BTreeMap, BTreeSet};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut dirs = vec![
        root.join("extensions/oxplow-bundled"),
        root.join("tests-e2e/fixtures/extension"),
    ];
    dirs.extend(
        std::fs::read_dir(root.join("examples/extensions"))
            .unwrap()
            .flatten()
            .map(|e| e.path()),
    );
    let yaml = |p: &std::path::Path| -> Option<serde_yaml::Value> {
        serde_yaml::from_str(&std::fs::read_to_string(p).ok()?).ok()
    };
    let strings = |v: Option<&serde_yaml::Value>| -> Vec<String> {
        v.and_then(|v| v.as_sequence())
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str().map(str::to_string))
            .collect()
    };
    let mut versions: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    for (t, v) in oxplow_domain::events::schema::EventSchemaRegistry::core().versions() {
        versions.entry(t).or_default().insert(v);
    }
    let manifests: Vec<(std::path::PathBuf, serde_yaml::Value)> = dirs
        .iter()
        .filter_map(|d| Some((d.clone(), yaml(&d.join("extension.yaml"))?)))
        .collect();
    for (_, m) in &manifests {
        for t in m["event_types"]["types"]
            .as_sequence()
            .into_iter()
            .flatten()
        {
            if let (Some(name), Some(v)) = (t["type"].as_str(), t["v"].as_u64()) {
                versions.entry(name.into()).or_default().insert(v as u32);
            }
        }
    }
    for (dir, m) in &manifests {
        let mut reacts: Vec<(String, String)> = Vec::new();
        for e in m["effects"].as_sequence().into_iter().flatten() {
            for t in strings(e.get("on")) {
                reacts.push((format!("effect {}", e["id"].as_str().unwrap_or("?")), t));
            }
        }
        for c in m["collectors"].as_sequence().into_iter().flatten() {
            for t in strings(c["trigger"].get("on")) {
                reacts.push((format!("collector {}", c["id"].as_str().unwrap_or("?")), t));
            }
        }
        let mut fixtures: Vec<(String, u32)> = Vec::new();
        for f in std::fs::read_dir(dir.join("fixtures"))
            .into_iter()
            .flatten()
            .flatten()
        {
            if let Some(y) = yaml(&f.path()) {
                let ev = &y["when"]["event"];
                if let Some(t) = ev["type"].as_str() {
                    fixtures.push((t.into(), ev["v"].as_u64().unwrap_or(0) as u32));
                }
            }
        }
        for (who, t) in reacts {
            let known = versions.get(&t).cloned().unwrap_or_default();
            let Some(latest) = known.iter().max().copied() else {
                continue;
            };
            if known.len() > 1 {
                assert!(
                    fixtures.iter().any(|(ft, fv)| *ft == t && *fv < latest),
                    "{}: {who} reacts to `{t}`, registered at versions {known:?}, with no fixture at an older `v`",
                    dir.display()
                );
            }
        }
    }
}

/// An extension is found by name with `extensions::owner`, the one
/// resolver: a load holds one entry per name, so no lookup tie-breaks on
/// where an extension came from.
#[test]
fn no_lookup_by_name_prefers_an_origin() {
    let found: Vec<String> = production_sources()
        .into_iter()
        .flat_map(|(path, text)| {
            text.lines()
                .filter(|l| l.contains(".name ==") && l.contains(".origin == \"bundled\""))
                .map(|l| format!("{path}: {}", l.trim()))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        found.is_empty(),
        "use extensions::owner:\n{}",
        found.join("\n")
    );
}

/// An example extension's tests go through `oxplow_sdk` only — what an
/// extension author has. Behavior is the example's own fixtures; a test that
/// reaches into oxplow's crates tests core, and belongs in core.
#[test]
fn the_examples_test_file_uses_only_the_sdk() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../oxplow-sdk/tests/it/examples.rs");
    let text = std::fs::read_to_string(&path).expect("the examples test file");
    let reaching: Vec<_> = text
        .lines()
        .enumerate()
        .filter(|(_, line)| {
            [
                "oxplow_app::",
                "oxplow_db::",
                "oxplow_domain::",
                "oxplow_config::",
            ]
            .iter()
            .any(|krate| line.contains(krate))
        })
        .map(|(n, line)| format!("examples.rs:{}: {}", n + 1, line.trim()))
        .collect();
    assert!(
        reaching.is_empty(),
        "tests/examples.rs goes through oxplow_sdk only:\n{}",
        reaching.join("\n")
    );
}

/// The page and viz spec types live in `pages/spec.rs`. A page file
/// reaches them there, never through `crate::extension::extensions` (the loader), so
/// pages do not depend on the loader for their own vocabulary.
#[test]
fn pages_take_spec_types_from_the_spec_module() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/pages");
    let spec = std::fs::read_to_string(dir.join("spec.rs"))
        .expect("pages/spec.rs holds the page and viz spec types");
    let names: Vec<String> = spec
        .lines()
        .filter_map(|l| {
            let l = l.strip_prefix("pub")?;
            let l = l.strip_prefix("(crate)").unwrap_or(l).trim_start();
            let rest = [
                "struct ", "enum ", "fn ", "const ", "static ", "type ", "trait ",
            ]
            .iter()
            .find_map(|k| l.strip_prefix(*k))?;
            let end = rest.find(|c: char| !c.is_alphanumeric() && c != '_')?;
            Some(rest[..end].to_string())
        })
        .collect();
    assert!(names.len() > 40, "spec.rs lists its types: {names:?}");
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("src/pages") {
        let path = entry.expect("entry").path();
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("page source");
        // Every `crate::extension::extensions::…` path, with a `{a, b}` group opened.
        let mut rest = text.as_str();
        while let Some(at) = rest.find("crate::extension::extensions::") {
            rest = &rest[at + "crate::extension::extensions::".len()..];
            let end = rest.find(';').unwrap_or(rest.len());
            let used = rest[..end].split('\n').next().unwrap_or("");
            let group = if used.trim_start().starts_with('{') {
                &rest[..end]
            } else {
                used
            };
            for name in group
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .filter(|w| !w.is_empty())
            {
                if names.iter().any(|n| n == name) {
                    found.push(format!(
                        "{}: crate::extension::extensions::…{name}",
                        path.file_name().unwrap().to_string_lossy()
                    ));
                }
            }
        }
    }
    found.sort();
    found.dedup();
    assert!(
        found.is_empty(),
        "use crate::pages::spec for these:\n{}",
        found.join("\n")
    );
}

/// Modules are `pub(crate)` unless another crate imports them. The count of
/// `pub mod` in `lib.rs` only goes down: lower the number when a module
/// stops being public, and never raise it — make the module `pub(crate)`
/// and re-export nothing, or put it under a facade such as `extension/`.
#[test]
fn the_crate_root_exposes_no_more_modules() {
    const PUB_MODS: usize = 129;
    let lib = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"))
        .expect("lib.rs");
    let count = lib.lines().filter(|l| l.starts_with("pub mod ")).count();
    assert!(
        count <= PUB_MODS,
        "lib.rs has {count} `pub mod`, the limit is {PUB_MODS}: make the new module pub(crate)"
    );
    assert!(
        count >= PUB_MODS,
        "lib.rs has {count} `pub mod`: lower PUB_MODS in this test to {count}"
    );
}
