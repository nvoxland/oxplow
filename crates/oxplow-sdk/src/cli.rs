//! `oxplow extension new|add|check|test` (`.context/extensions-sdk.md`
//! "The SDK"). A thin argv shell over `oxplow_sdk`: the same `check` the
//! agent's `oxplow_validate_extension` runs, printed as `file:line: what — fix`
//! lines so an agent editing an extension from a terminal gets the same
//! answer it would get through MCP. Exit 0 when clean, 1 with findings,
//! 2 on a usage error.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{Format, Kind};
use oxplow_app::extension::extension_catalog::ExtensionCatalog;
use oxplow_app::extension::extensions::EXTENSIONS_DIR;

const USAGE: &str = "\
usage:
  oxplow extension new <page|extension|provider|implementation|collector|metric|command|effect|component|advisory|context|skill|panel|job|query> <name> [--origin <ref>] [--purpose <text>] [--capability <cap>] [--language <lang>] [--glob <glob>] [--root <dir>]
      scaffold .oxplow/extensions/<name>/ with a v2 manifest, an intent
      (--origin = the request/thread ref that asked for it, by default the
      session's thread ($OXPLOW_THREAD_ID); --purpose = what
      it is for, in place of the TODO), one example
      and its fixture, and the kind's starter: a page with a row action; a
      provider of --capability (snapshots, the default,
      agent_harness or filesystem)
      with its contract's declarations, a stub program and test config; a
      script implementation of --capability: its
      `implementations:` entry and one Starlark function per verb (stubs to
      write); a Starlark
      collector with a dataset and a page over it; a code metric (--language,
      default rust, over --glob, default the language's files): a per-path
      measure, a collector counting each file's functions over a complexity
      limit, its area dimension, the metric and a page linking to the file
      and line; a command composing core
      commands; an effect reacting to an event; a custom component with
      its page and bundle; an advisory; an agent context; a skill;
      a panel over a page; a job (a cancellable model call, with its
      commands, page and an effect that publishes the reply); a query (rows
      other pages read, as a choice's options). Each checks clean
      and passes `test` as written
      (a provider once a real program replaces its stub, another
      capability's script once its verbs are written)
  oxplow extension new --from <example> [<name>] [--root <dir>]
  oxplow extension new --list-examples
      copy an example extension oxplow ships (a working one: its pages,
      scripts and fixtures) into .oxplow/extensions/<name>/, then change it.
      With a <name> every reference to the example's own name (its datasets,
      pages, commands, the manifest's name) is rewritten to it; without one
      it keeps the example's name. --list-examples names them
  oxplow extension add <page|collector|command|effect|component|advisory|context|skill> <id> [<extension>] [--root <dir>]
      add one contribution to an extension that exists (the only one under
      .oxplow/extensions/, or <extension>): the kind's starter files, and its
      entry appended to the manifest's list, with the manifest's comments
      kept. An id the list already has, or a file that exists, is refused
  oxplow extension check <name|path> [--impact] [--against <rev>] [--services] [--json] [--root <dir>]
      load the extension and report every problem with file:line, dry-running
      its datasets, commands, pages, advisories and agent contexts on a throwaway oxplow —
      this build's schema, no data, what the extension declares turned on
      (never the project's database); command names against the same.
      --impact also says what the working tree's version changes against
      git HEAD (or --against <rev>, which implies --impact): pages' text,
      datasets and their rows, collectors' outputs, providers' grants —
      writing nothing. --services lists, per script, the host services it
      uses (sql.read, tree.read, ai.compute) and whether it declared them
  oxplow extension grammar build <name|path> [--language <id>] [--root <dir>]
      compile the tree-sitter grammar of each of the extension's languages
      that declares `grammar: { wasm: grammars/<x>.wasm, source: { repository,
      rev, path? } }` to that WebAssembly file: fetch the grammar at its rev
      (a shallow clone cached under ~/.cache/oxplow/grammars/), then compile
      its parser.c and scanner.c with wasi-sdk's clang (downloaded once into
      ~/.cache/oxplow/wasi-sdk/, or WASI_SDK_PATH's). Run by the author, by
      hand: it needs git and network; oxplow itself never builds a grammar
  oxplow extension test <name|path> [--only <example,…>] [--bless] [--require-ui] [--json] [--junit <file>] [--root <dir>]
      on a throwaway oxplow over a copy of the project's extensions: check,
      then each intent example's fixture (a page's rows, a collector's
      entities, a command's composition), questions.yaml, and each declared
      provider: its handshake against its declarations, its test config,
      its examples, every message against the protocol's schemas, its
      golden transcript (--bless writes it) and its capability's
      conformance suite. --only runs the check and just the named examples
      (their fixtures' file names, without .yaml): the quick run while
      working on them. --junit also writes the report to <file> as JUnit,
      for a report collector

<name|path> is an extension name (its source in the project's
.oxplow/extensions/, or where extensionSources points), or the path to that
folder. check and test read the source; to run it in oxplow, deploy it
(`oxplow.extension.deploy`). --root names the project (default: the
current directory, or the project the path sits in).
";

/// Run with `args` = everything after `extension`; returns the exit code.
pub fn run(args: &[String]) -> i32 {
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    run_to(args, &mut out, &mut err)
}

/// [`run`] writing to the given streams (what the tests call).
pub fn run_to(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    match run_inner(args, out, err) {
        Ok(code) => code,
        Err(Failure::Usage(msg)) => {
            let _ = writeln!(err, "oxplow extension: {msg}\n\n{USAGE}");
            2
        }
        Err(Failure::Sdk(e)) => {
            let _ = writeln!(err, "oxplow extension: {e}");
            1
        }
        Err(Failure::Message(m)) => {
            let _ = writeln!(err, "oxplow extension: {m}");
            1
        }
    }
}

enum Failure {
    Usage(String),
    Sdk(crate::SdkError),
    /// A failure the command words itself: printed, exit 1.
    Message(String),
}

impl From<crate::SdkError> for Failure {
    fn from(e: crate::SdkError) -> Self {
        Failure::Sdk(e)
    }
}

struct Parsed {
    positional: Vec<String>,
    origin: Option<String>,
    /// `new --purpose`: the extension's purpose (and description), written
    /// as a quoted YAML string, in place of the TODO.
    purpose: Option<String>,
    /// `new provider --capability`, `new implementation --capability`: the
    /// capability it implements.
    capability: Option<String>,
    /// `new --from <example>`: the example to copy.
    from: Option<String>,
    /// `new --list-examples`.
    list_examples: bool,
    /// `new metric --language` / `--glob`: what it scans.
    language: Option<String>,
    glob: Option<String>,
    root: Option<PathBuf>,
    json: bool,
    bless: bool,
    /// `check --impact`: compare the working tree with `against`.
    impact: bool,
    /// `check --services`: each script's services.
    services: bool,
    against: Option<String>,
    /// `test --junit <file>`: also write the report there as JUnit.
    junit: Option<PathBuf>,
    /// `test --only <a,b>`: just these examples, after the check.
    only: Option<Vec<String>>,
    /// `test --require-ui`: `ui` steps that can't draw fail, not skip.
    require_ui: bool,
}

fn parse(args: &[String]) -> Result<Parsed, Failure> {
    let mut p = Parsed {
        positional: Vec::new(),
        origin: None,
        purpose: None,
        from: None,
        list_examples: false,
        capability: None,
        language: None,
        glob: None,
        root: None,
        json: false,
        bless: false,
        impact: false,
        services: false,
        against: None,
        junit: None,
        only: None,
        require_ui: false,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--from" => {
                p.from = Some(
                    it.next()
                        .ok_or_else(|| Failure::Usage("--from needs an example".into()))?
                        .clone(),
                );
            }
            "--list-examples" => p.list_examples = true,
            "--origin" => {
                p.origin = Some(
                    it.next()
                        .ok_or_else(|| Failure::Usage("--origin needs a ref".into()))?
                        .clone(),
                )
            }
            "--purpose" => {
                p.purpose = Some(
                    it.next()
                        .ok_or_else(|| Failure::Usage("--purpose needs a sentence".into()))?
                        .clone(),
                )
            }
            "--capability" => {
                p.capability = Some(
                    it.next()
                        .ok_or_else(|| Failure::Usage("--capability needs a capability".into()))?
                        .clone(),
                )
            }
            "--language" => {
                p.language = Some(
                    it.next()
                        .ok_or_else(|| Failure::Usage("--language needs a language".into()))?
                        .clone(),
                )
            }
            "--glob" => {
                p.glob = Some(
                    it.next()
                        .ok_or_else(|| Failure::Usage("--glob needs a glob".into()))?
                        .clone(),
                )
            }
            "--root" => {
                p.root =
                    Some(PathBuf::from(it.next().ok_or_else(|| {
                        Failure::Usage("--root needs a directory".into())
                    })?))
            }
            "--json" => p.json = true,
            "--impact" => p.impact = true,
            "--services" => p.services = true,
            "--against" => {
                p.against = Some(
                    it.next()
                        .ok_or_else(|| Failure::Usage("--against needs a git revision".into()))?
                        .clone(),
                )
            }
            "--bless" => p.bless = true,
            "--require-ui" => p.require_ui = true,
            "--only" => {
                let names = it.next().ok_or_else(|| {
                    Failure::Usage("--only needs example names, comma-separated".into())
                })?;
                p.only = Some(names.split(',').map(|n| n.trim().to_string()).collect());
            }
            "--junit" => {
                p.junit =
                    Some(PathBuf::from(it.next().ok_or_else(|| {
                        Failure::Usage("--junit needs a file".into())
                    })?))
            }
            "-h" | "--help" | "help" => return Err(Failure::Usage("help".into())),
            flag if flag.starts_with('-') => {
                return Err(Failure::Usage(format!("unknown flag `{flag}`")))
            }
            _ => p.positional.push(a.clone()),
        }
    }
    Ok(p)
}

fn run_inner(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> Result<i32, Failure> {
    let p = parse(args)?;
    let mut pos = p.positional.iter();
    let Some(sub) = pos.next() else {
        return Err(Failure::Usage("missing subcommand".into()));
    };
    match sub.as_str() {
        "new" if p.list_examples => {
            for example in crate::examples::all() {
                let _ = writeln!(
                    out,
                    "{:<16} {}",
                    example.name,
                    crate::examples::describe(example)
                );
            }
            Ok(0)
        }
        "new" if p.from.is_some() => {
            let example = p.from.as_deref().unwrap_or_default();
            let root = match p.root.clone() {
                Some(r) => r,
                None => default_root()?,
            };
            let made = crate::scaffold_example(&root, example, pos.next().map(String::as_str))?;
            let _ = writeln!(out, "created {}", made.dir);
            for f in &made.files {
                let _ = writeln!(out, "  {f}");
            }
            let _ = writeln!(
                out,
                "next: `$OXPLOW_BIN extension check {0}` and `test {0}`, then change it to fit",
                made.name
            );
            Ok(0)
        }
        "new" => {
            let kind = pos
                .next()
                .and_then(|k| Kind::parse(k))
                .ok_or_else(|| Failure::Usage(format!("new needs a kind: {}", Kind::NAMES)))?;
            let kind =
                match (kind, p.capability.as_deref()) {
                    (Kind::Provider { .. }, Some(capability)) => {
                        Kind::provider(capability).map_err(|e| Failure::Usage(e.to_string()))?
                    }
                    (Kind::Implementation { .. }, Some(capability)) => {
                        Kind::implementation(capability)
                            .map_err(|e| Failure::Usage(e.to_string()))?
                    }
                    (_, Some(_)) => return Err(Failure::Usage(
                        "--capability is a provider's or an implementation's: `new provider <name> --capability <cap>`"
                            .into(),
                    )),
                    (kind, None) => kind,
                };
            let name = pos
                .next()
                .ok_or_else(|| Failure::Usage("new needs a name".into()))?;
            let root = match p.root.clone() {
                Some(r) => r,
                None => default_root()?,
            };
            if kind != Kind::Metric && (p.language.is_some() || p.glob.is_some()) {
                return Err(Failure::Usage(
                    "--language and --glob are a metric's: `new metric <name> --language rust --glob '**/*.rs'`"
                        .into(),
                ));
            }
            let origin = p
                .origin
                .clone()
                .or_else(|| origin_of_thread(std::env::var("OXPLOW_THREAD_ID").ok().as_deref()));
            let starter = crate::MetricStarter::new(
                &oxplow_app::extension::language_set::shipped(),
                p.language.as_deref(),
                p.glob.as_deref(),
            )
            .map_err(Failure::Usage)?;
            let made = crate::scaffold_with(
                &root,
                kind,
                name,
                origin.as_deref(),
                p.purpose.as_deref(),
                &starter,
            )?;
            let _ = writeln!(out, "created {}", made.dir);
            for f in &made.files {
                let _ = writeln!(out, "  {f}");
            }
            let _ = writeln!(
                out,
                "next: fill in the TODOs in {}/extension.yaml, then `oxplow extension check {}`",
                made.dir, made.name
            );
            Ok(0)
        }
        "add" => {
            let (Some(kind), Some(id)) = (pos.next(), pos.next()) else {
                return Err(Failure::Usage(
                    "add needs a kind and an id: `add <kind> <id> [<extension>]`".into(),
                ));
            };
            let kind = Kind::parse(kind).ok_or_else(|| {
                Failure::Usage(format!(
                    "add needs a kind: {}",
                    crate::contribution::ADDABLE
                ))
            })?;
            let root = match p.root.clone() {
                Some(r) => r,
                None => default_root()?,
            };
            let made = crate::add_contribution(&root, kind, id, pos.next().map(String::as_str))?;
            let _ = writeln!(out, "added to {}", made.dir);
            for f in &made.files {
                let _ = writeln!(out, "  {f}");
            }
            let _ = writeln!(
                out,
                "next: fill in the TODOs, then `oxplow extension check {}`",
                made.name
            );
            Ok(0)
        }
        "check" => {
            let target = pos
                .next()
                .ok_or_else(|| Failure::Usage("check needs an extension name or path".into()))?;
            let (root, name) = locate(p.root.as_deref(), target)?;
            let catalog = ExtensionCatalog::new();
            // No running oxplow to ask which commands exist: the check
            // starts a throwaway one, and its impact review uses the same.
            let against = (p.impact || p.against.is_some())
                .then(|| p.against.clone().unwrap_or_else(|| "HEAD".into()));
            let report = block_on(crate::check(
                &root,
                &name,
                &catalog,
                None,
                None,
                against.as_deref(),
            ))?;
            let format = if p.json { Format::Json } else { Format::Text };
            let _ = write!(out, "{}", crate::render_findings(&report, format));
            if p.json {
                let _ = writeln!(out);
            } else if p.services {
                let _ = write!(out, "{}", crate::render_services(&report));
            }
            Ok(if report.ok { 0 } else { 1 })
        }
        "test" => {
            let target = pos
                .next()
                .ok_or_else(|| Failure::Usage("test needs an extension name or path".into()))?;
            let (root, name) = locate(p.root.as_deref(), target)?;
            // A throwaway oxplow over a copy of the project's extensions:
            // the project's database is never opened.
            let report = match &p.only {
                Some(_) if p.bless => {
                    return Err(Failure::Usage(
                        "--only runs examples alone; --bless writes a provider's transcript, which it doesn't run".into(),
                    ))
                }
                Some(only) => block_on(crate::extension_test::test_extension_only(
                    &root,
                    &name,
                    only,
                    p.require_ui,
                ))?,
                None => block_on(crate::extension_test::test_extension_with(
                    &root,
                    &name,
                    p.bless,
                    p.require_ui,
                ))?,
            };
            let format = if p.json { Format::Json } else { Format::Text };
            let _ = write!(out, "{}", crate::extension_test::render(&report, format));
            if p.json {
                let _ = writeln!(out);
            }
            if let Some(file) = &p.junit {
                let written = file
                    .parent()
                    .map_or(Ok(()), std::fs::create_dir_all)
                    .and_then(|()| {
                        std::fs::write(
                            file,
                            format!(
                                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites>\n{}</testsuites>\n",
                                crate::extension_test::render(&report, Format::Junit)
                            ),
                        )
                    });
                if let Err(e) = written {
                    let _ = writeln!(err, "oxplow extension: {}: {e}", file.display());
                    return Ok(1);
                }
            }
            Ok(if report.ok { 0 } else { 1 })
        }
        "grammar" => {
            if pos.next().map(String::as_str) != Some("build") {
                return Err(Failure::Usage(
                    "grammar takes `build <name> [--language <id>]`".into(),
                ));
            }
            let target = pos.next().ok_or_else(|| {
                Failure::Usage("grammar build needs an extension name or path".into())
            })?;
            let direct = Path::new(target.trim_end_matches('/'));
            let dir = if direct.join("extension.yaml").is_file() {
                direct.to_path_buf()
            } else {
                let (root, name) = locate(p.root.as_deref(), target)?;
                root.join(EXTENSIONS_DIR).join(name)
            };
            let jobs =
                crate::grammar::jobs(&dir, p.language.as_deref()).map_err(Failure::Message)?;
            if jobs.is_empty() {
                return Err(Failure::Message(format!(
                    "{}: no language declares both `grammar.wasm` and `grammar.source`",
                    dir.display()
                )));
            }
            let cache = crate::grammar::cache_dir().map_err(Failure::Message)?;
            for job in &jobs {
                crate::grammar::build(job, &cache, &mut |line| {
                    let _ = writeln!(out, "{line}");
                })
                .map_err(|e| Failure::Message(format!("{}: {e}", job.language)))?;
            }
            Ok(0)
        }
        other => Err(Failure::Usage(format!("unknown subcommand `{other}`"))),
    }
}

/// The `--origin` an agent session implies: its thread, as the canonical
/// ref (`$OXPLOW_THREAD_ID` is `thr3`). Nothing outside a session.
fn origin_of_thread(thread: Option<&str>) -> Option<String> {
    let id = thread?.trim();
    (!id.is_empty()).then(|| format!("oxplow:oxplow/thread?id={id}"))
}

/// The project root above `start`: the nearest folder that holds `.oxplow/`,
/// skipping the `.oxplow` tree itself (so a run from inside
/// `.oxplow/extensions/<name>/` finds the project, not a nested folder).
fn find_project_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .filter(|dir| {
            !dir.components()
                .any(|c| c.as_os_str() == std::ffi::OsStr::new(".oxplow"))
        })
        .find(|dir| dir.join(".oxplow").is_dir())
        .map(Path::to_path_buf)
}

/// The project root for the current directory, or a refusal that names
/// `--root`. Never the bare cwd: runtime files would land there.
fn default_root() -> Result<PathBuf, Failure> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    find_project_root(&cwd).ok_or_else(|| {
        Failure::Message(format!(
            "no project found: no `.oxplow/` folder in {} or above it. Run from inside the project, or pass `--root <project folder>`.",
            cwd.display()
        ))
    })
}

/// `(project root, extension name)` for a bare name or a folder path. A
/// path `…/.oxplow/extensions/<name>` names its own project; anything
/// else is a name under `--root` (or the project above the current directory).
fn locate(root: Option<&Path>, target: &str) -> Result<(PathBuf, String), Failure> {
    let name = crate::name_of(target).to_string();
    if let Some(root) = root {
        return Ok((root.to_path_buf(), name));
    }
    let path = Path::new(target.trim_end_matches('/'));
    let under_extensions = path
        .parent()
        .and_then(|p| p.strip_prefix(p.parent()?.parent()?).ok())
        .is_some_and(|rel| rel == Path::new(EXTENSIONS_DIR));
    if under_extensions {
        if let Some(root) = path
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
        {
            if !root.as_os_str().is_empty() {
                return Ok((root.to_path_buf(), name));
            }
        }
    }
    Ok((default_root()?, name))
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    // Threads, so `test`'s examples that each boot an oxplow run side by side.
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
        .block_on(f)
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::disallowed_methods,
        reason = "a test seeds the database through its stores"
    )]

    use super::*;

    #[test]
    fn parse_takes_require_ui_as_a_switch() {
        let args: Vec<String> = ["test", "demo", "--require-ui"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let p = parse(&args).ok().unwrap();
        assert!(p.require_ui);
        assert_eq!(p.positional, ["test", "demo"]);
        assert!(!parse(&args[..2]).ok().unwrap().require_ui);
    }

    #[test]
    fn parse_takes_add_with_a_kind_an_id_an_extension_and_a_root() {
        let args: Vec<String> = ["add", "collector", "sales", "demo", "--root", "/p"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let p = parse(&args).ok().unwrap();
        assert_eq!(p.positional, ["add", "collector", "sales", "demo"]);
        assert_eq!(p.root.as_deref(), Some(Path::new("/p")));
    }

    /// `add <kind> <id>` puts one contribution into the only extension, or
    /// the named one, and says what it wrote; a missing id is a usage error.
    #[test]
    fn add_writes_one_contribution_and_check_passes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        crate::scaffold(dir.path(), Kind::Extension, "demo", None).unwrap();
        let (code, out, err) = cli(&["add", "collector", "sales", "--root", root]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(
            out.contains("added to .oxplow/extensions/demo")
                && out.contains("collectors/sales.star")
                && out.contains("extension.yaml"),
            "{out}"
        );
        let (code, out, err) = cli(&["check", "demo", "--root", root]);
        assert_eq!(code, 0, "{out}{err}");
        let (code, _, err) = cli(&["add", "collector", "--root", root]);
        assert_eq!(code, 2);
        assert!(err.contains("needs a kind and an id"), "{err}");
        let (code, _, err) = cli(&["add", "collector", "sales", "demo", "--root", root]);
        assert_eq!(code, 1);
        assert!(err.contains("already"), "{err}");
    }

    fn cli(args: &[&str]) -> (i32, String, String) {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_to(&args, &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    /// `test --only <a,b>` runs the check and the named examples alone; a
    /// name no example has fails, naming those there are.
    #[test]
    fn test_runs_only_the_named_examples() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        crate::scaffold(dir.path(), crate::Kind::Effect, "notes", None).unwrap();
        let (code, out, err) = cli(&["test", "notes", "--only", "basic", "--root", root]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(out.ends_with("; ran check, 1 example\n"), "{out}");
        let (code, out, _) = cli(&["test", "notes", "--only", "nope", "--root", root]);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("no example `nope` — fix: one of basic"),
            "{out}"
        );
    }

    /// `test --junit <file>` also writes the report as JUnit, which a
    /// project's report collector reads into the Tests panel.
    #[test]
    fn test_writes_junit_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let (code, _, err) = cli(&[
            "new",
            "page",
            "demo",
            "--origin",
            "oxplow:oxplow/request?id=req1",
            "--root",
            root,
        ]);
        assert_eq!(code, 0, "{err}");
        let junit = dir.path().join("out/junit.xml");
        let (code, out, err) = cli(&[
            "test",
            "demo",
            "--root",
            root,
            "--junit",
            junit.to_str().unwrap(),
        ]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(out.contains("demo: 0 errors"), "{out}");
        let xml = std::fs::read_to_string(&junit).unwrap();
        assert!(
            xml.starts_with("<?xml") && xml.contains("<testsuite name=\"demo\""),
            "{xml}"
        );
    }

    #[test]
    fn new_page_then_check_exits_zero() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let (code, out, err) = cli(&[
            "new",
            "page",
            "demo",
            "--origin",
            "oxplow:oxplow/request?id=req1",
            "--root",
            root,
        ]);
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("created .oxplow/extensions/demo\n"), "{out}");
        assert!(out.contains("pages/demo.yaml"), "{out}");
        let folder = dir.path().join(".oxplow/extensions/demo");
        let (code, out, err) = cli(&["check", folder.to_str().unwrap()]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(out.contains("demo: 0 errors, 0 warnings"), "{out}");
        assert!(out.contains("dry-run on an empty database"), "{out}");
        // Same by name with --root, and as JSON.
        let (code, out, _) = cli(&["check", "demo", "--root", root, "--json"]);
        assert_eq!(code, 0);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["extension"]["manifestVersion"], 2);
    }

    #[test]
    fn a_lifecycle_error_exits_one_with_file_and_line() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(".oxplow/extensions/team");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("extension.yaml"),
            "manifest: 2\nname: team\nengine: \">=99.0\"\nversion: 0.1.0\nintent:\n  purpose: x\n  examples: [{ name: a }]\n",
        )
        .unwrap();
        let (code, out, _) = cli(&["check", folder.to_str().unwrap()]);
        assert_eq!(code, 1);
        assert!(
            out.contains("error: .oxplow/extensions/team/extension.yaml:3: needs oxplow >=99.0"),
            "{out}"
        );
        assert!(out.contains("team: 1 error, 0 warnings"), "{out}");
    }

    /// `check --services` says, per script, which services it uses and
    /// whether it declared them; `--json` always carries them.
    #[test]
    fn check_services_lists_what_each_script_uses() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let folder = dir.path().join(".oxplow/extensions/svc");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("extension.yaml"),
            "manifest: 2\nname: svc\nintent:\n  purpose: Reads.\n  examples: [{ name: a }]\n\
             permissions: [sql.read, files.read, ai.compute]\n\
             collectors:\n\
             \x20 - id: paths\n    runtime: starlark\n    entry: paths.star\n    needs: [tree.read, sql.read]\n    entities:\n      - { name: seen, key: k, columns: { k: text } }\n\
             \x20 - id: kinds\n    runtime: starlark\n    entry: kinds.star\n    entities:\n      - { name: kind, key: k, columns: { k: text } }\n",
        )
        .unwrap();
        std::fs::write(
            folder.join("paths.star"),
            "def transform(input):\n    return {\"entities\": {\"seen\": [{\"k\": f[\"path\"]} for f in files(\"**\")]}}\n",
        )
        .unwrap();
        std::fs::write(
            folder.join("kinds.star"),
            "def transform(input):\n    return {\"entities\": {\"kind\": [{\"k\": ai_classify(\"t\", [\"a\"])[\"label\"]}]}}\n",
        )
        .unwrap();
        let (code, out, err) = cli(&["check", "svc", "--root", root, "--services"]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(
            out.contains(
                "collector `paths` (paths.star):\n  sql.read: declared, not used\n  tree.read: declared, used\n"
            ),
            "{out}"
        );
        assert!(
            out.contains("collector `kinds` (kinds.star):\n  ai.compute: implied, used\n"),
            "{out}"
        );
        let (_, out, _) = cli(&["check", "svc", "--root", root, "--json"]);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["services"][0]["script"], "collector `paths`");
        assert_eq!(v["services"][0]["services"][1]["declared"], "declared");
    }

    /// there is no `migrate`: a manifest is v2 or doesn't load.
    #[test]
    fn usage_errors_exit_two() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        assert_eq!(cli(&[]).0, 2);
        assert_eq!(cli(&["frobnicate"]).0, 2);
        assert_eq!(cli(&["migrate", "old", "--root", root]).0, 2);
        let (code, _, err) = cli(&["new", "widget", "x", "--root", root]);
        assert_eq!(code, 2);
        assert!(err.contains("`job` or `query`"), "{err}");
        let (code, _, err) = cli(&["check", "nope", "--root", root]);
        assert_eq!(code, 1);
        assert!(err.contains("no extension `nope`"), "{err}");
        let (code, _, err) = cli(&["new", "page", "x", "--origin", "junk", "--root", root]);
        assert_eq!(code, 1);
        assert!(err.contains("not a canonical ref"), "{err}");
    }

    /// `new --from <example> [<name>]` copies an example oxplow ships, under
    /// its own name or another; `--list-examples` names them; a bad example is
    /// a usage error that says what to do.
    #[test]
    fn new_from_copies_an_example_and_lists_them() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let (code, out, err) = cli(&["new", "--list-examples"]);
        assert_eq!(code, 0, "{err}");
        assert!(
            out.contains("triage") && out.contains("schema-review"),
            "{out}"
        );
        let (code, _, err) = cli(&["new", "--from", "nope", "--root", root]);
        assert_eq!(code, 1);
        assert!(
            err.contains("no example `nope`") && err.contains("triage"),
            "{err}"
        );
        let (code, out, err) = cli(&["new", "--from", "triage", "mine", "--root", root]);
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("created .oxplow/extensions/mine"), "{out}");
        let manifest =
            std::fs::read_to_string(dir.path().join(".oxplow/extensions/mine/extension.yaml"))
                .unwrap();
        assert!(manifest.contains("\nname: mine\n"), "{manifest}");
        let (code, out, err) = cli(&["check", "mine", "--root", root]);
        assert_eq!(code, 0, "{out}{err}");
        // Without a name it keeps the example's (in a project of its own: the
        // two copies would both declare the collector).
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let (code, out, err) = cli(&["new", "--from", "triage", "--root", root]);
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("created .oxplow/extensions/triage"), "{out}");
        assert!(dir
            .path()
            .join(".oxplow/extensions/triage/extension.yaml")
            .is_file());
        let (code, out, err) = cli(&["check", "triage", "--root", root]);
        assert_eq!(code, 0, "{out}{err}");
    }

    /// `new provider --capability` scaffolds a provider of that
    /// capability; one without a contract is refused, and the flag is a
    /// provider's alone.
    #[test]
    fn new_provider_takes_a_capability() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let (code, _, err) = cli(&[
            "new",
            "provider",
            "steward",
            "--capability",
            "agent_harness",
            "--root",
            root,
        ]);
        assert_eq!(code, 0, "{err}");
        let manifest =
            std::fs::read_to_string(dir.path().join(".oxplow/extensions/steward/extension.yaml"))
                .unwrap();
        assert!(
            manifest.contains("capability: agent_harness\n"),
            "{manifest}"
        );
        let (code, _, err) = cli(&[
            "new",
            "provider",
            "git",
            "--capability",
            "vcs",
            "--root",
            root,
        ]);
        assert_eq!(code, 2, "{err}");
        assert!(err.contains("`vcs`"), "{err}");
        let (code, _, err) = cli(&[
            "new",
            "page",
            "demo",
            "--capability",
            "agent_harness",
            "--root",
            root,
        ]);
        assert_eq!(code, 2, "{err}");
        assert!(err.contains("--capability"), "{err}");
    }

    /// `new implementation --capability` scaffolds a script implementation of
    /// that capability: its entry is the script; one without verbs is
    /// refused.
    #[test]
    fn new_implementation_takes_a_capability() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let (code, _, err) = cli(&[
            "new",
            "implementation",
            "shelf",
            "--capability",
            "filesystem",
            "--root",
            root,
        ]);
        assert_eq!(code, 0, "{err}");
        let ext = dir.path().join(".oxplow/extensions/shelf");
        let manifest = std::fs::read_to_string(ext.join("extension.yaml")).unwrap();
        assert!(manifest.contains("capability: filesystem\n"), "{manifest}");
        assert!(
            manifest.contains("entry: implementations/shelf.star\n"),
            "{manifest}"
        );
        let script = std::fs::read_to_string(ext.join("implementations/shelf.star")).unwrap();
        for verb in ["stat", "read", "list"] {
            assert!(script.contains(&format!("def {verb}(x):")), "{script}");
        }
        let (code, _, err) = cli(&[
            "new",
            "implementation",
            "git",
            "--capability",
            "vcs",
            "--root",
            root,
        ]);
        assert_eq!(code, 2, "{err}");
        assert!(err.contains("`vcs`"), "{err}");
    }

    /// `new metric` takes the language and files it scans; the flags are a
    /// metric's alone.
    #[test]
    fn new_metric_takes_a_language_and_glob() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let (code, _, err) = cli(&[
            "new",
            "metric",
            "busy-ts",
            "--language",
            "typescript",
            "--glob",
            "web/**/*.ts",
            "--root",
            root,
        ]);
        assert_eq!(code, 0, "{err}");
        let script = std::fs::read_to_string(
            dir.path()
                .join(".oxplow/extensions/busy-ts/collectors/complex_functions.star"),
        )
        .unwrap();
        assert!(script.contains("LANGUAGE = \"typescript\""), "{script}");
        assert!(script.contains("GLOB = \"web/**/*.ts\""), "{script}");
        let (code, _, err) = cli(&[
            "new",
            "metric",
            "odd",
            "--glob",
            "**/*.{rs,toml}",
            "--root",
            root,
        ]);
        assert_eq!(code, 2, "{err}");
        assert!(err.contains("`*` and `**` only"), "{err}");
        let (code, _, err) = cli(&["new", "page", "demo", "--glob", "**/*.rs", "--root", root]);
        assert_eq!(code, 2, "{err}");
        assert!(err.contains("a metric's"), "{err}");
    }

    /// `check` dry-runs on a database of this build's schema and no data —
    /// what the test runs on — never the project's: what happens to be in
    /// it is no part of a check, and it is never opened.
    #[test]
    fn check_never_reads_the_project_database() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        assert_eq!(cli(&["new", "page", "demo", "--root", root]).0, 0);
        std::fs::create_dir_all(dir.path().join(".oxplow")).unwrap();
        std::fs::write(dir.path().join(".oxplow/local.sqlite"), "not a database").unwrap();
        let (code, out, err) = cli(&["check", "demo", "--root", root]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(!err.contains("project database"), "{err}");
        assert!(
            out.contains("its SQL dry-run on an empty database of this build's schema"),
            "{out}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".oxplow/local.sqlite")).unwrap(),
            "not a database"
        );
    }

    /// The fake provider's binary, built beside this test binary (the
    /// workspace build builds every crate's bins).
    fn fake_bin() -> PathBuf {
        let name = "oxplow-provider-fake";
        oxplow_domain::built::built(name).unwrap_or_else(|| {
            panic!("{name} is missing; build it with `cargo build -p oxplow-provider-fake`")
        })
    }

    /// `extension test` against a fake service with nothing in it: its
    /// state outlives each process (what the kit's restart re-sends
    /// against), and the golden transcript records the refs it hands out.
    fn test_on_a_fresh_service(project: &Path, args: &[&str]) -> (i32, String, String) {
        let kept = project.join(".oxplow");
        let entries = match std::fs::read_dir(&kept) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            read => read.unwrap().collect(),
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("fake-state-"))
            {
                std::fs::remove_file(path).unwrap();
            }
        }
        cli(args)
    }

    /// P5.D5's red: `extension test` on a scaffolded provider — the stub
    /// fails, the fake behind it passes once blessed, and a changed
    /// golden transcript fails naming the file and line.
    #[test]
    fn extension_test_blesses_a_provider_then_a_changed_transcript_fails() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let (code, out, err) = cli(&["new", "provider", "fake", "--root", root]);
        assert_eq!(code, 0, "{err}");
        for f in [
            "provider.json",
            "bin/provider",
            "fixtures/provider-fake.yaml",
        ] {
            assert!(out.contains(f), "{out}");
        }
        assert_eq!(cli(&["check", "fake", "--root", root]).0, 0);
        let ext = dir.path().join(".oxplow/extensions/fake");

        // The stub doesn't speak the protocol.
        let (code, out, _) = test_on_a_fresh_service(dir.path(), &["test", "fake", "--root", root]);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("error: .oxplow/extensions/fake/provider.json: initialize failed"),
            "{out}"
        );

        // The fake does: its declarations, a config its check accepts.
        std::fs::write(
            ext.join("bin/provider"),
            format!(
                "#!/bin/sh\nOXPLOW_FAKE_STATE=\"{}/fake-state-$OXPLOW_PROVIDER_ID.json\" exec '{}' \"$@\"\n",
                dir.path().join(".oxplow").display(),
                fake_bin().display()
            ),
        )
        .unwrap();
        std::fs::write(
            ext.join("provider.json"),
            serde_json::to_string_pretty(&oxplow_provider_fake::declarations()).unwrap(),
        )
        .unwrap();
        let (code, out, _) = test_on_a_fresh_service(dir.path(), &["test", "fake", "--root", root]);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains(
                ".oxplow/extensions/fake/fixtures/provider-fake.yaml: check reports `/team`"
            ),
            "{out}"
        );
        std::fs::write(
            ext.join("fixtures/provider-fake.yaml"),
            "config: { team: core }\n",
        )
        .unwrap();
        let (code, out, _) = test_on_a_fresh_service(dir.path(), &["test", "fake", "--root", root]);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("fixtures/transcripts/fake.jsonl: no golden transcript"),
            "{out}"
        );

        let (code, out, err) =
            test_on_a_fresh_service(dir.path(), &["test", "fake", "--bless", "--root", root]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(
            out.contains("blessed: .oxplow/extensions/fake/fixtures/transcripts/fake.jsonl"),
            "{out}"
        );
        assert!(
            out.contains("ran check, provider fake, snapshots suite"),
            "{out}"
        );
        let (code, out, _) = test_on_a_fresh_service(dir.path(), &["test", "fake", "--root", root]);
        assert_eq!(code, 0, "a blessed transcript matches: {out}");

        // Its own questions: the skill file must name what they reach.
        std::fs::write(
            ext.join("questions.yaml"),
            "- question: Mark a tree.\n  skill: README.md\n  reaches: { command: fake.mark, input: { stream: s1, worktree: ., trigger: manual, parent: null } }\n",
        )
        .unwrap();
        std::fs::write(ext.join("README.md"), "# Fake snapshots\n").unwrap();
        let (code, out, _) = test_on_a_fresh_service(dir.path(), &["test", "fake", "--root", root]);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains(".oxplow/extensions/fake/questions.yaml: question 1 (\"Mark a tree.\"): skill `README.md` never names `fake.mark`"), "{out}");
        std::fs::write(
            ext.join("README.md"),
            "# Fake snapshots\n\nMark one with `fake.mark`.\n",
        )
        .unwrap();
        let (code, out, _) = test_on_a_fresh_service(dir.path(), &["test", "fake", "--root", root]);
        assert_eq!(code, 0, "{out}");
        assert!(
            out.contains("ran check, provider fake, snapshots suite, questions"),
            "{out}"
        );

        // A changed golden is a diff at its line.
        let golden = ext.join("fixtures/transcripts/fake.jsonl");
        let text = std::fs::read_to_string(&golden).unwrap();
        let line = text.lines().position(|l| l.contains("\"str1\"")).unwrap() + 1;
        std::fs::write(&golden, text.replace("\"str1\"", "\"str2\"")).unwrap();
        let (code, out, _) =
            test_on_a_fresh_service(dir.path(), &["test", "fake", "--json", "--root", root]);
        assert_eq!(code, 1, "{out}");
        let report: serde_json::Value = serde_json::from_str(&out).unwrap();
        let errors = report["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1, "{errors:?}");
        let e = &errors[0];
        assert_eq!(e["code"], "suite.transcript_differs", "{e}");
        assert_eq!(e["file"], "fixtures/transcripts/fake.jsonl", "{e}");
        assert_eq!(e["line"], line, "{e}");
        assert!(
            e["message"]
                .as_str()
                .unwrap()
                .starts_with("the transcript differs at `/message/params/input/stream`"),
            "{e}"
        );
        assert_eq!(
            e["mismatch"]["pointer"], "/message/params/input/stream",
            "{e}"
        );
        assert_eq!(report["root"], ".oxplow/extensions/fake", "{report}");
        let e = e["fix"].as_str().unwrap();
        assert!(e.contains("--bless"), "{e}");
    }

    /// `grammar build` says what is missing rather than reaching for the
    /// network: an extension with no wasm grammar and source builds nothing.
    #[test]
    fn grammar_build_names_what_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let ext = dir.path().join(".oxplow/extensions/acme");
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(
            ext.join("extension.yaml"),
            "manifest: 2\nname: acme\nlanguages:\n  - { id: acme, title: Acme, grammar: { wasm: g.wasm } }\n",
        )
        .unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let root = dir.path().display().to_string();
        let code = run_to(
            &[
                "grammar".into(),
                "build".into(),
                "acme".into(),
                "--root".into(),
                root.clone(),
            ],
            &mut out,
            &mut err,
        );
        assert_eq!(code, 1);
        assert!(
            String::from_utf8_lossy(&err).contains("no language declares both"),
            "{}",
            String::from_utf8_lossy(&err)
        );
        let code = run_to(
            &[
                "grammar".into(),
                "build".into(),
                "acme".into(),
                "--language".into(),
                "acme".into(),
                "--root".into(),
                root,
            ],
            &mut out,
            &mut err,
        );
        assert_eq!(code, 1);
        assert!(String::from_utf8_lossy(&err).contains("no `grammar.source`"));
        assert_eq!(
            run_to(&["grammar".into(), "nope".into()], &mut out, &mut err),
            2
        );
    }

    #[test]
    fn the_origin_defaults_to_the_sessions_thread() {
        assert_eq!(
            origin_of_thread(Some("thr3")).as_deref(),
            Some("oxplow:oxplow/thread?id=thr3")
        );
        assert_eq!(origin_of_thread(Some(" ")), None);
        assert_eq!(origin_of_thread(None), None);
        assert!(oxplow_domain::uri::OxplowUri::parse("oxplow:oxplow/thread?id=thr3").is_ok());
    }

    #[test]
    fn new_takes_a_purpose_and_quotes_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_str().unwrap();
        let purpose = "Show it: what's 'open' - #1";
        let (code, _, err) = cli(&["new", "page", "x", "--purpose", purpose, "--root", root]);
        assert_eq!(code, 0, "{err}");
        let manifest =
            std::fs::read_to_string(tmp.path().join(".oxplow/extensions/x/extension.yaml"))
                .unwrap();
        let doc: serde_yaml::Value = serde_yaml::from_str(&manifest).unwrap();
        assert_eq!(doc["intent"]["purpose"].as_str(), Some(purpose));
        assert_eq!(doc["description"].as_str(), Some(purpose));
        assert!(!manifest.contains("TODO"), "{manifest}");
    }

    #[test]
    fn locate_reads_the_project_off_an_extension_path() {
        let (root, name) = locate(None, "/proj/.oxplow/extensions/demo/").ok().unwrap();
        assert_eq!(root, PathBuf::from("/proj"));
        assert_eq!(name, "demo");
        let (root, name) = locate(Some(Path::new("/r")), "demo").ok().unwrap();
        assert_eq!(root, PathBuf::from("/r"));
        assert_eq!(name, "demo");
    }

    #[test]
    fn the_project_root_is_the_folder_with_dot_oxplow_above_the_start() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let ext = proj.join(".oxplow/extensions/demo");
        std::fs::create_dir_all(&ext).unwrap();
        assert_eq!(find_project_root(&ext), Some(proj.clone()));
        assert_eq!(find_project_root(&proj), Some(proj.clone()));
        // A nested `.oxplow` inside the extension folder is not a root.
        std::fs::create_dir_all(ext.join(".oxplow/runtime")).unwrap();
        assert_eq!(find_project_root(&ext), Some(proj));
        let bare = tmp.path().join("bare");
        std::fs::create_dir_all(&bare).unwrap();
        assert_eq!(find_project_root(&bare), None);
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    /// `check --impact` compares the working tree with `git:HEAD`
    /// (or `--against`): a page and a dataset edited in the worktree read as
    /// changed, the dataset with its rows; `--json` carries the report; the
    /// project's database isn't touched.
    #[test]
    fn check_impact_compares_the_worktree_with_head_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let ext = root.join(".oxplow/extensions/acme");
        let w = |rel: &str, body: &str| {
            let p = ext.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        w(
            "extension.yaml",
            "manifest: 2\nname: acme\nintent:\n  purpose: Count.\n  origin: \"oxplow:oxplow/thread?id=thr1\"\n  examples: []\ndatasets:\n  - name: x\n    version: 1\n    description: X.\n    fields:\n      - { name: n, type: \"\", doc: N. }\n",
        );
        w("datasets/x.sql", "SELECT 1 AS n\n");
        w(
            "pages/count.yaml",
            "title: Count\nloaders:\n  count:\n    sql: SELECT n FROM v_acme_x\nview:\n  from: count\n  viz: number\n",
        );
        git(root, &["init", "-q", "-b", "main"]);
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "init"]);
        // A project database the check may read but must not change.
        let db_path = root.join(".oxplow/local.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        drop(oxplow_db::Database::open(&db_path).unwrap());
        let db_before = std::fs::read(&db_path).unwrap();

        w("datasets/x.sql", "SELECT 2 AS n\n");
        let root_s = root.to_str().unwrap();
        let (code, out, err) = cli(&["check", "acme", "--root", root_s, "--impact"]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(out.contains("impact against HEAD:"), "{out}");
        assert!(out.contains("Page acme/count: changed"), "{out}");
        assert!(out.contains("Dataset v_acme_x rows: 1 → 1"), "{out}");

        let (code, out, _) = cli(&["check", "acme", "--root", root_s, "--impact", "--json"]);
        assert_eq!(code, 0);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(v["impact"]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l == "Page acme/count: changed"));

        assert_eq!(
            std::fs::read(&db_path).unwrap(),
            db_before,
            "the database is untouched"
        );
    }
}
