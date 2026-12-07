//! The single source of truth for "is this workspace path out of what oxplow
//! tracks?".

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

/// How many directories a filter remembers decisions for before starting over.
const MAX_REMEMBERED_DIRS: usize = 200_000;

/// oxplow's own policy file: which files directly in `.oxplow/` are the
/// project's (`!project.yaml`), from the root.
const OXPLOW_POLICY: &str = ".oxplow/.gitignore";

/// Whether `rel` (from the root) is the file a filter reads rules from:
/// `.oxplow/.gitignore`. A watch notes an edit to it
/// ([`WorkspaceFilter::note_ignore_file`]).
pub fn is_ignore_file(rel: &Path) -> bool {
    rel == Path::new(OXPLOW_POLICY)
}

/// What oxplow tracks: every file of the project, but
///
/// 1. what is under `.git`;
/// 2. oxplow's own `.oxplow/`: its folders, but extension sources
///    (`extensions/`) and the folders extensions declare watched (oxwiki's);
///    its files, but those `.oxplow/.gitignore` un-ignores with a `!`
///    (`project.yaml`);
/// 3. a folder that is another checkout of this very repository (a linked
///    worktree: its `.git` is a file whose `gitdir:` is in this repository's
///    own `.git/worktrees/`), with everything under it; submodules and
///    independent nested repositories stay tracked;
/// 4. what a `build-output` file kind names ([`BuildOutputGlobs`]: the
///    enabled extensions' and the project's own `oxplow.files.kinds`), a
///    folder with what is in it, in an extension source too.
///
/// `.gitignore` says what git commits, not what oxplow tracks: a file git
/// ignores (a local plan) is tracked like any other.
///
/// **A handle, cheap to clone: every clone is the same filter**, so a watch and
/// the code that sweeps the same tree cannot disagree. It never walks the tree.
#[derive(Clone, Default)]
pub struct WorkspaceFilter {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    /// The worktree's root (absolute). Empty: a filter with no project,
    /// which reads no policy file.
    root: PathBuf,
    /// `.oxplow/.gitignore`, as last read; `None` until first needed.
    policy: RwLock<Option<Arc<Gitignore>>>,
    /// Whether each directory judged by [`WorkspaceFilter::ignore_change`]
    /// is out, so a burst under a build-output folder costs a lookup each.
    dirs: RwLock<HashMap<PathBuf, bool>>,
    /// Whether each folder (from the root) is a linked worktree of this
    /// repository, judged once: a `.git` file appearing or going away in it
    /// ([`WorkspaceFilter::note_git_entry`]) clears its entry.
    linked: RwLock<HashMap<PathBuf, bool>>,
    /// This repository's own `.git` (canonical); `None` when the root is no
    /// checkout. Read when first needed.
    common_dir: std::sync::OnceLock<Option<PathBuf>>,
    /// The project's `build-output` globs.
    build_output: BuildOutputGlobs,
    /// The rules generation (`build-output`, declared folders) `dirs` was judged
    /// under.
    generated_seen: AtomicU64,
}

impl std::fmt::Debug for WorkspaceFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceFilter")
            .field("root", &self.shared.root)
            .finish()
    }
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|e| e.into_inner())
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

/// The folders directly under `.oxplow/` that extensions declare watched
/// (`files:` entries with `watch: true`), by name. Process-wide, like the
/// extension catalog they come from: the host replaces it with each
/// published generation, and every filter reads it.
static DECLARED_FOLDERS: RwLock<Vec<String>> = RwLock::new(Vec::new());
/// Counts the changes of [`DECLARED_FOLDERS`], so a filter forgets the
/// folders it judged under the last set.
static DECLARED_FOLDERS_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Replace the folders extensions declare watched (names under `.oxplow/`).
/// Whether they changed: if so, each watch should look again.
pub fn set_declared_watched_folders(names: impl IntoIterator<Item = String>) -> bool {
    let names: Vec<String> = names.into_iter().collect();
    let mut current = write(&DECLARED_FOLDERS);
    if *current == names {
        return false;
    }
    *current = names;
    DECLARED_FOLDERS_GENERATION.fetch_add(1, Ordering::AcqRel);
    true
}

fn is_watched_folder(name: &str) -> bool {
    read(&DECLARED_FOLDERS).iter().any(|n| n == name)
}

/// One `build-output` file-kind rule: a glob, and optionally a file that
/// must sit beside what it names. With `beside: Cargo.toml`, `**/target/**`
/// names a `target` folder only when the folder that holds it holds a
/// `Cargo.toml`: another tool's `target` folder stays tracked.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BuildOutputRule {
    pub glob: String,
    /// A file name (no `/`) the parent of the named folder, or of the named
    /// file, holds. `None`: the glob alone decides.
    pub beside: Option<String>,
}

impl From<String> for BuildOutputRule {
    fn from(glob: String) -> Self {
        Self { glob, beside: None }
    }
}

impl From<(String, Option<String>)> for BuildOutputRule {
    fn from((glob, beside): (String, Option<String>)) -> Self {
        Self { glob, beside }
    }
}

/// The rules of a project's `build-output` file kinds (`v_file_kind_rule`):
/// what its filters leave out. A handle, cheap to clone: the project's services
/// hold one and every filter they build judges by it, so a change reaches
/// them all; another project's (another throwaway oxplow in the same
/// process) is its own.
#[derive(Clone, Default)]
pub struct BuildOutputGlobs {
    inner: Arc<BuildOutputInner>,
}

/// The rules as set, and what they match.
struct RuleSet {
    rules: Vec<BuildOutputRule>,
    /// The rules with no `beside`: the glob alone decides.
    plain: globset::GlobSet,
    /// The rules with a `beside`, by that file name.
    beside: Vec<(String, globset::GlobSet)>,
}

#[derive(Default)]
struct BuildOutputInner {
    /// The rules, sorted, and what they make.
    set: RwLock<Option<RuleSet>>,
    /// Counts the changes, so a filter forgets what it judged under the last.
    generation: AtomicU64,
}

fn build_globset<'a>(globs: impl Iterator<Item = &'a String>) -> globset::GlobSet {
    let mut set = globset::GlobSetBuilder::new();
    for glob in globs {
        match globset::GlobBuilder::new(glob)
            .literal_separator(true)
            .build()
        {
            Ok(g) => {
                set.add(g);
            }
            Err(error) => {
                tracing::warn!(%error, %glob, "a build-output glob doesn't parse")
            }
        }
    }
    set.build().unwrap_or_else(|_| globset::GlobSet::empty())
}

/// Whether a set names a folder with everything in it at any depth
/// (`out/**`; not `out/*`, which names only the files directly in it, so the
/// folder is walked and what is deeper judged by itself).
fn names_folder(set: &globset::GlobSet, folder: &Path) -> bool {
    let child = folder.join("\u{1}");
    set.is_match(&child) && set.is_match(child.join("\u{1}"))
}

impl BuildOutputGlobs {
    /// Replace the rules (plain globs convert). Whether they differ from
    /// before: if so, a watch should look again ([`crate::FsWatcher::refilter`]).
    /// A glob that doesn't parse is left out (the check that declared it
    /// says so).
    pub fn set<R: Into<BuildOutputRule>>(&self, rules: impl IntoIterator<Item = R>) -> bool {
        let mut rules: Vec<BuildOutputRule> = rules.into_iter().map(Into::into).collect();
        rules.sort();
        rules.dedup();
        let mut current = write(&self.inner.set);
        let same = match &*current {
            Some(now) => now.rules == rules,
            None => rules.is_empty(),
        };
        if same {
            return false;
        }
        *current = (!rules.is_empty()).then(|| {
            let plain = build_globset(rules.iter().filter(|r| r.beside.is_none()).map(|r| &r.glob));
            let mut names: Vec<&String> = rules.iter().filter_map(|r| r.beside.as_ref()).collect();
            names.dedup();
            let beside = names
                .into_iter()
                .map(|name| {
                    let globs = rules
                        .iter()
                        .filter(|r| r.beside.as_ref() == Some(name))
                        .map(|r| &r.glob);
                    (name.clone(), build_globset(globs))
                })
                .collect();
            RuleSet {
                rules,
                plain,
                beside,
            }
        });
        self.inner.generation.fetch_add(1, Ordering::AcqRel);
        true
    }

    fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Acquire)
    }

    /// Whether a rule names `rel` (under the worktree `root`): a file, when
    /// a glob matches it; a folder, when a glob matches everything in it at
    /// any depth. A rule with a `beside` file counts only where the folder
    /// holding what it names holds that file; a file under a named folder is
    /// named by it.
    pub fn names(&self, root: &Path, rel: &Path, is_dir: bool) -> bool {
        let current = read(&self.inner.set);
        let Some(rules) = current.as_ref() else {
            return false;
        };
        if is_dir {
            if names_folder(&rules.plain, rel) {
                return true;
            }
        } else if rules.plain.is_match(rel) {
            return true;
        }
        if root.as_os_str().is_empty() {
            return false;
        }
        let present = |at: &Path, name: &str| {
            root.join(at.parent().unwrap_or(Path::new("")))
                .join(name)
                .is_file()
        };
        rules.beside.iter().any(|(name, set)| {
            (!is_dir && set.is_match(rel) && present(rel, name))
                || rel
                    .ancestors()
                    .skip(usize::from(!is_dir))
                    .filter(|a| !a.as_os_str().is_empty())
                    .any(|a| names_folder(set, a) && present(a, name))
        })
    }
}

impl WorkspaceFilter {
    /// The filter of the worktree at `root` (absolute), leaving out what the
    /// project's `build-output` globs name.
    pub fn for_project(root: &Path, build_output: &BuildOutputGlobs) -> Self {
        Self {
            shared: Arc::new(Shared {
                root: root.to_path_buf(),
                build_output: build_output.clone(),
                ..Shared::default()
            }),
        }
    }

    /// `.oxplow/.gitignore` changed: it is read again when next needed.
    pub fn note_ignore_file(&self) {
        *write(&self.shared.policy) = None;
        write(&self.shared.dirs).clear();
    }

    /// Changes were lost: the policy file may be among them.
    pub fn forget_rules(&self) {
        self.note_ignore_file();
        write(&self.shared.linked).clear();
    }

    /// A `.git` appeared or went away in the folder `dir` (from the root):
    /// it is judged again when next asked about.
    pub fn note_git_entry(&self, dir: &Path) {
        write(&self.shared.linked).remove(dir);
        write(&self.shared.dirs).clear();
    }

    /// Whether the folder `rel` (from the root) is a linked worktree of this
    /// repository.
    fn is_linked_worktree(&self, rel: &Path) -> bool {
        if rel.as_os_str().is_empty() || self.shared.root.as_os_str().is_empty() {
            return false;
        }
        if let Some(&known) = read(&self.shared.linked).get(rel) {
            return known;
        }
        let linked = self.judge_linked_worktree(rel);
        let mut cache = write(&self.shared.linked);
        if cache.len() >= MAX_REMEMBERED_DIRS {
            cache.clear();
        }
        cache.insert(rel.to_path_buf(), linked);
        linked
    }

    fn judge_linked_worktree(&self, rel: &Path) -> bool {
        let Some(own) = self
            .shared
            .common_dir
            .get_or_init(|| common_git_dir(&self.shared.root.join(".git"), true))
        else {
            return false;
        };
        let dot_git = self.shared.root.join(rel).join(".git");
        // A `.git` folder is an independent repository.
        if !dot_git.is_file() {
            return false;
        }
        common_git_dir(&dot_git, false).is_some_and(|theirs| theirs == *own)
    }

    /// Whether `.oxplow/.gitignore` un-ignores the file `rel` with a `!`.
    fn oxplow_keeps(&self, rel: &Path, is_dir: bool) -> bool {
        if self.shared.root.as_os_str().is_empty() {
            return false;
        }
        let cached = read(&self.shared.policy).clone();
        let policy = cached.unwrap_or_else(|| {
            let dir = self.shared.root.join(".oxplow");
            let mut builder = GitignoreBuilder::new(&dir);
            let _ = builder.add(dir.join(".gitignore"));
            let built = Arc::new(builder.build().unwrap_or_else(|_| Gitignore::empty()));
            *write(&self.shared.policy) = Some(built.clone());
            built
        });
        policy
            .matched(self.shared.root.join(rel), is_dir)
            .is_whitelist()
    }

    /// [`Self::ignore`] for a path a watch just reported: a path under an
    /// out directory is answered from a remembered lookup, with no `stat`
    /// (`is_dir` is asked only of a path still in question). A build writing
    /// thousands of files under `target/` must cost next to nothing.
    pub fn ignore_change(&self, path: &Path, is_dir: impl FnOnce() -> bool) -> bool {
        let mut dirs: Vec<&Path> = path.ancestors().skip(1).collect();
        dirs.pop(); // The root itself.
        if dirs.iter().rev().any(|dir| self.dir_ignored(dir)) {
            return true;
        }
        self.ignore(path, is_dir())
    }

    /// What every remembered folder was judged under: the `build-output` globs
    /// and the declared watched folders, each counting its changes.
    fn rules_generation(&self) -> u64 {
        self.shared
            .build_output
            .generation()
            .wrapping_add(DECLARED_FOLDERS_GENERATION.load(Ordering::Acquire) << 32)
    }

    fn dir_ignored(&self, dir: &Path) -> bool {
        let generation = self.rules_generation();
        if self
            .shared
            .generated_seen
            .swap(generation, Ordering::AcqRel)
            != generation
        {
            write(&self.shared.dirs).clear();
        }
        if let Some(&ignored) = read(&self.shared.dirs).get(dir) {
            return ignored;
        }
        let ignored = self.ignore(dir, true);
        let mut dirs = write(&self.shared.dirs);
        // Judged under rules that changed meanwhile: not remembered, or it
        // would outlive the clear the change made.
        if self.rules_generation() == generation {
            if dirs.len() >= MAX_REMEMBERED_DIRS {
                dirs.clear();
            }
            dirs.insert(dir.to_path_buf(), ignored);
        }
        ignored
    }

    /// True if `path` (from the root) is out of what oxplow tracks. `is_dir`
    /// lets a build-output folder prune its whole subtree: pass the real value
    /// at walk sites; `false` for a file event.
    pub fn ignore(&self, path: &Path, is_dir: bool) -> bool {
        use std::path::Component;

        let rel = if path.is_absolute() {
            path.strip_prefix(&self.shared.root).unwrap_or(path)
        } else {
            path
        };
        let mut comps = rel.components().peekable();
        let mut first = true;
        while let Some(c) = comps.next() {
            let Component::Normal(seg) = c else {
                continue;
            };
            let at_root = std::mem::replace(&mut first, false);
            if seg == ".git" {
                // git's own files churn faster than a capture and are never
                // the project's work.
                return true;
            }
            // Only the root's `.oxplow` is oxplow's: a file or folder of that
            // name deeper down (an installed skill's marker) is the project's.
            if seg == ".oxplow" && at_root {
                let next = comps.peek().and_then(|c| match c {
                    Component::Normal(n) => n.to_str(),
                    _ => None,
                });
                let directly_in = comps.clone().nth(1).is_none();
                return match next {
                    // `.oxplow` itself is walked, or the files directly in it
                    // could never be seen.
                    None => false,
                    // A folder an extension declares watched (oxwiki's), and
                    // extension sources: the project's work.
                    Some(name) if is_watched_folder(name) || name == "extensions" => self
                        .shared
                        .build_output
                        .names(&self.shared.root, rel, is_dir),
                    // A file directly in `.oxplow/` (the live database): out,
                    // unless `.oxplow/.gitignore` un-ignores it with a `!`.
                    Some(_) if directly_in && !is_dir => !self.oxplow_keeps(rel, is_dir),
                    // Every other folder is oxplow's state (snapshots, the
                    // runtime, caches): pruned whole.
                    Some(_) => true,
                };
            }
        }
        !rel.as_os_str().is_empty()
            && ((is_dir && self.is_linked_worktree(rel))
                || self
                    .shared
                    .build_output
                    .names(&self.shared.root, rel, is_dir))
    }
}

/// The repository (its `.git` folder, canonical) a checkout belongs to,
/// from the checkout's `.git`: a folder is the repository itself; a file
/// `gitdir: <dir>` names the checkout's own folder, which is
/// `<repository>/.git/worktrees/<name>` for a linked worktree. With
/// `any_checkout` false, only a linked worktree answers: a submodule's
/// (`.git/modules/…`) or any other file's `gitdir:` does not.
fn common_git_dir(dot_git: &Path, any_checkout: bool) -> Option<PathBuf> {
    if dot_git.is_dir() {
        return any_checkout.then(|| dot_git.canonicalize().ok()).flatten();
    }
    let text = std::fs::read_to_string(dot_git).ok()?;
    let target = text.lines().next()?.strip_prefix("gitdir:")?.trim();
    let base = dot_git.parent()?;
    let own = base.join(target).canonicalize().ok()?;
    let repository = own.parent()?;
    if repository.file_name()? != "worktrees" {
        return None;
    }
    repository.parent()?.canonicalize().ok()
}

/// Default-only shorthand for callers that don't have a project's filter:
/// `.git` and `.oxplow` only.
pub fn should_ignore_workspace_watch_path(path: &Path) -> bool {
    WorkspaceFilter::default().ignore(path, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn oxplow_policy(root: &Path) {
        std::fs::create_dir_all(root.join(".oxplow")).unwrap();
        std::fs::write(
            root.join(".oxplow/.gitignore"),
            "*\n!.gitignore\n!project.yaml\n!team-shared.toml\n!extensions/\nextensions/*\n!extensions/project/\n!extensions/project/**\n",
        )
        .unwrap();
    }

    /// What `.gitignore` keeps out of git is still the project's: tracked.
    #[test]
    fn a_file_git_ignores_is_watched() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".gitignore"), "ideas/\n*.local.md\n").unwrap();
        let f = WorkspaceFilter::for_project(root, &BuildOutputGlobs::default());
        assert!(!f.ignore(Path::new("ideas/plan.md"), false));
        assert!(!f.ignore(Path::new("ideas"), true));
        assert!(!f.ignore(Path::new("notes.local.md"), false));
    }

    /// `.oxplow/.gitignore` decides the files directly in `.oxplow/` even
    /// when the project's `.gitignore` ignores `.oxplow`.
    #[test]
    fn oxplows_own_policy_holds_when_git_ignores_oxplow() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".gitignore"), ".oxplow/\n").unwrap();
        oxplow_policy(root);
        let f = WorkspaceFilter::for_project(root, &BuildOutputGlobs::default());
        assert!(!f.ignore(Path::new(".oxplow/project.yaml"), false));
        assert!(f.ignore(Path::new(".oxplow/state.sqlite"), false));
    }

    /// `.git` anywhere and oxplow's state are out; the files directly in
    /// `.oxplow/` that its policy un-ignores, extension sources (personal or
    /// shared) and declared watched folders are in.
    #[test]
    fn oxplows_state_is_out_and_what_is_the_projects_is_in() {
        set_declared_watched_folders(["oxwiki".to_string()]);
        let dir = tempdir().unwrap();
        let root = dir.path();
        oxplow_policy(root);
        let f = WorkspaceFilter::for_project(root, &BuildOutputGlobs::default());
        for out in [
            ".git/index.lock",
            "crates/foo/.git/HEAD",
            ".oxplow/local.sqlite",
            ".oxplow/snapshots/ab/cd",
            ".oxplow/runtime/extensions/mine/0123/a.yaml",
            ".oxplow/notes/a.md",
        ] {
            assert!(f.ignore(Path::new(out), false), "{out}");
        }
        assert!(
            f.ignore(Path::new(".oxplow/snapshots"), true),
            "pruned whole"
        );
        for kept in [
            ".oxplow/project.yaml",
            ".oxplow/team-shared.toml",
            ".oxplow/oxwiki/page.md",
            ".oxplow/extensions/project/pages/a.yaml",
            ".oxplow/extensions/my-pages/pages/a.yaml",
            "src/main.rs",
            "target/debug/x.bin",
        ] {
            assert!(!f.ignore(Path::new(kept), false), "{kept}");
        }
        for walked in [
            ".oxplow",
            ".oxplow/oxwiki",
            ".oxplow/extensions",
            ".oxplow/extensions/my-pages",
        ] {
            assert!(!f.ignore(Path::new(walked), true), "{walked}");
        }
    }

    /// No `.oxplow/.gitignore` at all: oxplow's files stay out.
    #[test]
    fn without_a_policy_oxplows_files_are_out() {
        set_declared_watched_folders(["oxwiki".to_string()]);
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".oxplow")).unwrap();
        let f = WorkspaceFilter::for_project(dir.path(), &BuildOutputGlobs::default());
        assert!(f.ignore(Path::new(".oxplow/project.yaml"), false));
        assert!(!f.ignore(Path::new(".oxplow/oxwiki/page.md"), false));
    }

    /// Only the root's `.oxplow` is oxplow's state folder: one deeper down
    /// (an installed skill's marker) is the project's.
    #[test]
    fn only_the_roots_oxplow_is_oxplows() {
        let build_output = BuildOutputGlobs::default();
        let f = WorkspaceFilter::for_project(Path::new("/nowhere"), &build_output);
        assert!(!f.ignore(Path::new(".agents/skills/x/.oxplow"), false));
        assert!(!f.ignore(Path::new("docs/.oxplow/a.md"), false));
    }

    /// A declared watched folder follows the declarations as they change.
    #[test]
    fn a_declared_folder_is_watched_while_declared() {
        let f = WorkspaceFilter::default();
        let page = Path::new(".oxplow/notes/a.md");
        assert!(f.ignore(page, false), "undeclared: oxplow's own");
        set_declared_watched_folders(["notes".to_string()]);
        assert!(!f.ignore(page, false));
        assert!(!f.ignore(Path::new(".oxplow/notes"), true));
        set_declared_watched_folders(Vec::new());
        assert!(f.ignore(page, false), "undeclared again");
    }

    /// A folder a watch already judged follows a change of the declared
    /// watched folders: a burst under it is heard once it is declared.
    #[test]
    fn a_declared_folder_reaches_a_judged_change() {
        let f = WorkspaceFilter::default();
        let page = Path::new(".oxplow/jotter/a.md");
        set_declared_watched_folders(Vec::new());
        assert!(f.ignore_change(page, || false), "oxplow's own");
        set_declared_watched_folders(["jotter".to_string()]);
        assert!(!f.ignore_change(page, || false), "declared: heard");
        set_declared_watched_folders(Vec::new());
        assert!(f.ignore_change(page, || false), "undeclared again");
    }

    /// A rule with a `beside` file names a folder only where the folder
    /// that holds it holds that file: `apps/desktop/target` is out once
    /// `apps/desktop/Cargo.toml` is there, another tool's `target` is not.
    #[test]
    fn a_rule_beside_a_file_names_only_folders_next_to_it() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("apps/desktop/target/debug")).unwrap();
        std::fs::write(root.join("apps/desktop/Cargo.toml"), "").unwrap();
        std::fs::create_dir_all(root.join("docs/target")).unwrap();
        let build_output = BuildOutputGlobs::default();
        let f = WorkspaceFilter::for_project(root, &build_output);
        assert!(
            !f.ignore(Path::new("apps/desktop/target"), true),
            "no rule yet"
        );
        assert!(build_output.set([BuildOutputRule {
            glob: "**/target/**".into(),
            beside: Some("Cargo.toml".into()),
        }]));
        assert!(f.ignore(Path::new("apps/desktop/target"), true));
        assert!(f.ignore(Path::new("apps/desktop/target/debug/x.o"), false));
        assert!(f.ignore_change(Path::new("apps/desktop/target/debug/y.o"), || false));
        assert!(
            !f.ignore(Path::new("docs/target"), true),
            "no Cargo.toml beside it"
        );
        assert!(!f.ignore(Path::new("docs/target/a.md"), false));
        assert!(!f.ignore(Path::new("apps/desktop/Cargo.toml"), false));
        // The rule form that has no `beside` keeps naming every such folder.
        assert!(build_output.set(["**/target/**".to_string()]));
        assert!(f.ignore(Path::new("docs/target"), true));
    }

    /// What a `build-output` file kind names is out, folders and files, in an
    /// extension source too; a new set reaches what a filter already judged.
    #[test]
    fn what_a_generated_kind_names_is_out() {
        let build_output = BuildOutputGlobs::default();
        let f = WorkspaceFilter::for_project(Path::new("/nowhere"), &build_output);
        let module = Path::new("web/node_modules/x/index.js");
        assert!(!f.ignore_change(module, || false), "nothing declared yet");
        assert!(build_output.set(["**/node_modules/**".to_string(), "target/**".to_string()]));
        assert!(
            !build_output.set(["target/**".to_string(), "**/node_modules/**".to_string()]),
            "the same set"
        );
        assert!(f.ignore(Path::new("web/node_modules"), true));
        assert!(f.ignore(module, false));
        assert!(
            f.ignore_change(module, || false),
            "a judged folder is judged again"
        );
        assert!(f.ignore(Path::new("target/debug/a.o"), false));
        assert!(f.ignore(Path::new("target"), true));
        assert!(
            !f.ignore(Path::new("crates/a/target/mod.rs"), false),
            "only the root's"
        );
        assert!(f.ignore(
            Path::new(".oxplow/extensions/mine/node_modules/y.js"),
            false
        ));
        assert!(!f.ignore(Path::new("web/src/a.ts"), false));
        build_output.set(Vec::<String>::new());
        assert!(!f.ignore_change(module, || false), "taken back");
    }

    /// A glob that names only the files directly in a folder (`build/*`)
    /// leaves the folder walked, so what is deeper is judged by itself and
    /// agrees whichever way it is asked.
    #[test]
    fn a_folder_is_pruned_only_when_everything_in_it_is_named() {
        let build_output = BuildOutputGlobs::default();
        build_output.set(["build/*".to_string()]);
        let f = WorkspaceFilter::for_project(Path::new("/nowhere"), &build_output);
        assert!(f.ignore(Path::new("build/a.o"), false));
        assert!(!f.ignore(Path::new("build"), true), "walked");
        assert!(!f.ignore(Path::new("build/sub/a.txt"), false));
        assert!(!f.ignore_change(Path::new("build/sub/a.txt"), || false));
    }

    /// Two projects' filters judge by their own globs.
    #[test]
    fn each_projects_globs_are_its_own() {
        let (mine, theirs) = (BuildOutputGlobs::default(), BuildOutputGlobs::default());
        mine.set(["out/**".to_string()]);
        let a = WorkspaceFilter::for_project(Path::new("/a"), &mine);
        let b = WorkspaceFilter::for_project(Path::new("/b"), &theirs);
        assert!(a.ignore(Path::new("out/x.js"), false));
        assert!(!b.ignore(Path::new("out/x.js"), false));
    }

    /// A path a watch reports: under an out directory it is answered without
    /// asking what it is, and remembered so a burst costs a lookup each.
    #[test]
    fn a_change_under_a_generated_directory_needs_no_stat() {
        let build_output = BuildOutputGlobs::default();
        build_output.set(["**/target/**".to_string()]);
        let f = WorkspaceFilter::for_project(Path::new("/nowhere"), &build_output);
        let no_stat = || -> bool { panic!("asked what the path is") };
        assert!(f.ignore_change(Path::new("a/target/deep/x.o"), no_stat));
        assert_eq!(read(&f.shared.dirs).get(Path::new("a/target")), Some(&true));
        assert!(!read(&f.shared.dirs).contains_key(Path::new("a/target/deep")));
        assert!(!f.ignore_change(Path::new("a/kept.rs"), || false));
    }

    /// One filter, however many hold it: an edit to `.oxplow/.gitignore` is
    /// read again once it is noted.
    #[test]
    fn every_clone_is_the_same_filter_and_follows_the_policy_file() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        oxplow_policy(root);
        let filter = WorkspaceFilter::for_project(root, &BuildOutputGlobs::default());
        let clone = filter.clone();
        let notes = Path::new(".oxplow/notes.md");
        assert!(clone.ignore(notes, false));
        std::fs::write(root.join(".oxplow/.gitignore"), "*\n!notes.md\n").unwrap();
        assert!(clone.ignore(notes, false), "not noted yet");
        assert!(is_ignore_file(Path::new(".oxplow/.gitignore")));
        assert!(!is_ignore_file(Path::new(".gitignore")));
        filter.note_ignore_file();
        assert!(!clone.ignore(notes, false));
    }

    /// A folder that is another checkout of this repository (a linked
    /// worktree) is out with everything under it; a submodule, an
    /// independent repository and another repository's worktree are not.
    #[test]
    fn a_linked_worktree_of_this_repository_is_out_and_nothing_else_is() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("proj");
        std::fs::create_dir_all(root.join(".git/worktrees/wt")).unwrap();
        std::fs::create_dir_all(root.join(".git/modules/sub")).unwrap();
        let own = root.join(".git");
        let checkout = |at: &str, gitdir: &Path| {
            std::fs::create_dir_all(root.join(at)).unwrap();
            std::fs::write(
                root.join(at).join(".git"),
                format!("gitdir: {}\n", gitdir.display()),
            )
            .unwrap();
            std::fs::write(root.join(at).join("a.txt"), "a").unwrap();
        };
        checkout(".claude/worktrees/wt", &own.join("worktrees/wt"));
        checkout("sub", &own.join("modules/sub"));
        let other = dir.path().join("other/.git/worktrees/x");
        std::fs::create_dir_all(&other).unwrap();
        checkout("elsewhere", &other);
        std::fs::create_dir_all(root.join("nested/.git")).unwrap();
        std::fs::create_dir_all(root.join("plain")).unwrap();
        let f = WorkspaceFilter::for_project(&root, &BuildOutputGlobs::default());
        assert!(f.ignore(Path::new(".claude/worktrees/wt"), true));
        assert!(f.ignore_change(Path::new(".claude/worktrees/wt/a.txt"), || false));
        assert!(!f.ignore(Path::new(".claude/worktrees"), true));
        assert!(!f.ignore(Path::new(".claude"), true));
        for kept in ["sub", "elsewhere", "nested", "plain"] {
            assert!(!f.ignore(Path::new(kept), true), "{kept} stays tracked");
        }
        assert!(!f.ignore_change(Path::new("sub/a.txt"), || false));
    }

    /// The judgement is remembered per folder; a `.git` appearing or going
    /// away is told to the filter, and the folder is judged again.
    #[test]
    fn a_git_file_appearing_or_going_away_changes_the_folders_judgement() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".git/worktrees/wt")).unwrap();
        std::fs::create_dir_all(root.join("w")).unwrap();
        let f = WorkspaceFilter::for_project(root, &BuildOutputGlobs::default());
        assert!(!f.ignore(Path::new("w"), true));
        std::fs::write(
            root.join("w/.git"),
            format!("gitdir: {}\n", root.join(".git/worktrees/wt").display()),
        )
        .unwrap();
        assert!(!f.ignore(Path::new("w"), true), "judged once");
        f.note_git_entry(Path::new("w"));
        assert!(f.ignore(Path::new("w"), true));
        std::fs::remove_file(root.join("w/.git")).unwrap();
        f.note_git_entry(Path::new("w"));
        assert!(!f.ignore(Path::new("w"), true));
    }

    /// A checkout that is itself a linked worktree leaves out its siblings.
    #[test]
    fn a_linked_worktree_leaves_out_its_siblings_nested_in_it() {
        let dir = tempdir().unwrap();
        let main = dir.path().join("main");
        std::fs::create_dir_all(main.join(".git/worktrees/me")).unwrap();
        std::fs::create_dir_all(main.join(".git/worktrees/you")).unwrap();
        std::fs::write(main.join(".git/worktrees/me/commondir"), "../..\n").unwrap();
        let me = dir.path().join("me");
        std::fs::create_dir_all(me.join("inner")).unwrap();
        std::fs::write(
            me.join(".git"),
            format!("gitdir: {}\n", main.join(".git/worktrees/me").display()),
        )
        .unwrap();
        std::fs::write(
            me.join("inner/.git"),
            format!("gitdir: {}\n", main.join(".git/worktrees/you").display()),
        )
        .unwrap();
        let f = WorkspaceFilter::for_project(&me, &BuildOutputGlobs::default());
        assert!(f.ignore(Path::new("inner"), true));
    }
}
