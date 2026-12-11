//! Uniform data types for test/coverage results.
//!
//! This crate is **pure types** — the shapes a report parser produces and
//! oxplow stores. Parsing is `oxplow-script`'s: the bundled
//! junit/lcov/cobertura/jacoco/clippy/eslint jq programs and a project's
//! own report collectors' scripts. Keeping
//! these types in their own dependency-light crate lets both the script
//! runtime (`oxplow-script`) and the app/db layers share one definition of coverage line-sets
//! and the test suite/case tree.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;

/// Per-file coverage. `instrumented` is every line the report mentions;
/// `covered` is the subset that executed (`covered ⊆ instrumented`).
///
/// Branch and function coverage are **counts**, not line-sets: a single line can
/// hold several branches, and functions are named entities rather than lines, so
/// neither maps onto a `BTreeSet<u32>` of line numbers. `*_found == 0` means the
/// report carried no branch/function data for this file (many line-only reports),
/// so aggregators skip it — a 0/0 file contributes nothing to the ratio rather
/// than reading as "0% covered".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileCoverage {
    pub instrumented: BTreeSet<u32>,
    pub covered: BTreeSet<u32>,
    pub branches_found: u32,
    pub branches_hit: u32,
    pub functions_found: u32,
    pub functions_hit: u32,
}

/// A parsed coverage report: path → its line coverage. A parser writes paths
/// as the report has them (often absolute: `cargo llvm-cov`);
/// [`CoverageReport::relative_to`] maps them to repo-relative.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoverageReport {
    pub files: BTreeMap<String, FileCoverage>,
    /// The folders the report's relative paths are relative to (cobertura's
    /// `<sources>`), in its order; empty when it names none.
    /// [`CoverageReport::relative_to`] reads them and leaves this empty.
    pub sources: Vec<String>,
}

/// Outcome of a single test case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TestStatus {
    Passed,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TestCase {
    /// JUnit `classname` — the grouping path (Rust module path, pytest
    /// file·class, jest describe path). The UI builds its tree by
    /// splitting this on `::` / `.`.
    pub classname: String,
    pub name: String,
    pub status: TestStatus,
    #[serde(rename = "timeMs", skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<u64>,
    /// What the report said went wrong, on a failed case only: its
    /// failure's `message` and body (the assertion and where it happened),
    /// bounded by the parser (`MAX_MESSAGE_BYTES` per message and
    /// `MAX_MESSAGE_BYTES_PER_RUN` per run in `oxplow-script`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TestSuite {
    pub name: String,
    pub cases: Vec<TestCase>,
}

impl CoverageReport {
    /// The report with every path repo-relative to `root` (the checkout
    /// the run ran in), files outside it dropped. A relative path is read
    /// under the first of `sources` it is a file in (dropped when that
    /// source is outside the checkout), else under the nearest folder above
    /// the report (`report`, repo-relative) it is a file in (a package's
    /// tests write paths from the package), else as written. Two spellings
    /// of one file merge as [`Self::merge`] does.
    pub fn relative_to(self, root: &Path, report: &str) -> Self {
        let beside = |path: &str| -> Option<String> {
            let rel = repo_relative(path, root).filter(|_| !Path::new(path).is_absolute())?;
            let mut above = folders_above(report);
            above.find_map(|dir| {
                let at = format!("{dir}/{rel}");
                root.join(&at).is_file().then_some(at)
            })
        };
        let mut files: BTreeMap<String, FileCoverage> = BTreeMap::new();
        for (path, fc) in self.files {
            // The first source that holds the file: `Some(None)` when it is
            // outside the checkout, so not this project's file.
            let in_source = || -> Option<Option<String>> {
                if Path::new(&path).is_absolute() {
                    return None;
                }
                self.sources.iter().find_map(|source| {
                    let joined = root.join(source).join(&path);
                    if !joined.is_file() {
                        return None;
                    }
                    let rel = joined
                        .to_str()
                        .and_then(|j| repo_relative(j, root))
                        .filter(|rel| !rel.split('/').any(|part| part == ".."));
                    Some(rel)
                })
            };
            let path = match in_source() {
                Some(rel) => rel,
                // No source on this machine holds it (a container's mount):
                // the path as written.
                None => beside(&path).or_else(|| repo_relative(&path, root)),
            };
            let Some(path) = path else {
                continue;
            };
            files.entry(path).or_default().absorb(fc);
        }
        Self {
            files,
            sources: Vec::new(),
        }
    }

    /// Whether a file of the report (its paths repo-relative) isn't there:
    /// [`Self::placed`] may know where it is.
    pub fn misses_files(&self, root: &Path) -> bool {
        self.files.keys().any(|path| !root.join(path).is_file())
    }

    /// The report with each file that isn't at its path as the one file of
    /// the checkout (`files`, repo-relative) that ends with it: JaCoCo names
    /// a source by its package (`com/acme/Foo.java`), not by its folder
    /// (`src/main/java/…`). Of several, the one nearest `report`; a path
    /// that no one file answers stays as written.
    pub fn placed(self, root: &Path, report: &str, files: &[String]) -> Self {
        fn name(path: &str) -> &str {
            path.rsplit('/').next().unwrap_or(path)
        }
        let mut by_name: BTreeMap<&str, Vec<&String>> = BTreeMap::new();
        for file in files {
            by_name.entry(name(file)).or_default().push(file);
        }
        let find = |path: &str| -> Option<String> {
            let tail = format!("/{path}");
            let ends = |f: &&&String| f.ends_with(&tail) && root.join(f.as_str()).is_file();
            let all: Vec<&String> = by_name
                .get(name(path))?
                .iter()
                .filter(ends)
                .copied()
                .collect();
            let near = folders_above(report).map(|dir| {
                let under = format!("{dir}/");
                let under = all.iter().filter(|f| f.starts_with(&under));
                under.copied().collect::<Vec<_>>()
            });
            let mut nearest = near.chain([all.clone()]).filter(|found| !found.is_empty());
            match nearest.next()?.as_slice() {
                [one] => Some((*one).clone()),
                _ => None,
            }
        };
        let mut out = Self {
            sources: self.sources,
            ..Self::default()
        };
        for (path, fc) in self.files {
            let missing = !root.join(&path).is_file();
            let at = missing.then(|| find(&path)).flatten().unwrap_or(path);
            out.files.entry(at).or_default().absorb(fc);
        }
        out
    }

    /// Fold `other` in: line sets union and the branch/function counters
    /// sum — two toolchains reporting the same file each
    /// contribute their own.
    pub fn merge(&mut self, other: CoverageReport) {
        for (path, fc) in other.files {
            self.files.entry(path).or_default().absorb(fc);
        }
    }
}

impl FileCoverage {
    fn absorb(&mut self, other: FileCoverage) {
        self.instrumented.extend(other.instrumented);
        self.covered.extend(other.covered);
        self.branches_found = self.branches_found.saturating_add(other.branches_found);
        self.branches_hit = self.branches_hit.saturating_add(other.branches_hit);
        self.functions_found = self.functions_found.saturating_add(other.functions_found);
        self.functions_hit = self.functions_hit.saturating_add(other.functions_hit);
    }
}

/// The folders above `report`, nearest first, the root left out.
fn folders_above(report: &str) -> impl Iterator<Item = &str> {
    let above = Path::new(report).ancestors().skip(1);
    above.filter_map(Path::to_str).filter(|dir| !dir.is_empty())
}

/// `path`, as a report wrote it, repo-relative to `root`: an absolute path
/// under `root` (as given, or with symlinks resolved) loses the prefix; a
/// relative one is already relative to the checkout the run ran in and
/// loses only a leading `./`. `None` for a path outside `root` — not a
/// file of this project. An empty path (a project-level finding) stays
/// empty.
pub fn repo_relative(path: &str, root: &Path) -> Option<String> {
    // Windows tools write `src\foo.rs`; paths are stored with `/`.
    let slashed;
    let path = if cfg!(windows) {
        slashed = path.replace('\\', "/");
        slashed.as_str()
    } else {
        path
    };
    let p = Path::new(path);
    if !p.is_absolute() {
        let rel = path.trim_start_matches("./");
        return (!rel.split('/').any(|part| part == "..")).then(|| rel.to_string());
    }
    let under = |p: &Path, r: &Path| -> Option<String> {
        let rel = p.strip_prefix(r).ok()?.to_str()?;
        Some(if cfg!(windows) {
            rel.replace('\\', "/")
        } else {
            rel.to_string()
        })
    };
    if let Some(rel) = under(p, root) {
        return Some(rel);
    }
    let canonical_root = root.canonicalize().ok()?;
    under(p, &canonical_root).or_else(|| under(&p.canonicalize().ok()?, &canonical_root))
}

/// A parsed JUnit-style report: suites → cases. Tech-agnostic — every
/// framework whose results a collector maps here (pytest, jest,
/// go-junit-report, cargo-nextest, …) lands in this shape, so individual test
/// results stay `observed`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct TestReport {
    pub suites: Vec<TestSuite>,
}

/// Severity of a single static-analysis finding, in descending order of
/// concern. Maps from a linter's native levels (clippy `error`/`warning`,
/// eslint `2`/`1`, …) so findings stay tech-agnostic and `observed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    Info,
    Note,
}

/// One static-analysis finding — a single diagnostic a linter/analyzer
/// emitted. `path` is as the report wrote it until
/// [`AnalysisReport::relative_to`] maps it to repo-relative; `line`/`column` are 1-based and optional (some findings
/// are file- or project-level); `rule` is the lint name (clippy `code.code`,
/// eslint `ruleId`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AnalysisFinding {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    pub severity: Severity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    pub message: String,
}

/// A parsed static-analysis report: a flat list of findings. Tech-agnostic —
/// every analyzer whose output a collector maps here (clippy, eslint, ruff,
/// golangci-lint, …) lands in this shape, so the result stays `observed`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct AnalysisReport {
    pub findings: Vec<AnalysisFinding>,
}

impl AnalysisReport {
    /// The report with every finding's path repo-relative to `root` (see
    /// [`repo_relative`]); a finding in a file outside it is dropped.
    pub fn relative_to(self, root: &Path) -> Self {
        let findings = self
            .findings
            .into_iter()
            .filter_map(|mut f| {
                f.path = repo_relative(&f.path, root)?;
                Some(f)
            })
            .collect();
        Self { findings }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A relative path is read under the report's sources (cobertura's
    /// `<sources>`): the first under which the file is in the checkout,
    /// else as written.
    #[test]
    fn a_relative_path_is_read_under_the_source_it_is_in() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for f in ["pkga/__init__.py", "pkgb/mod.py", "src/core.py", "lib/a.c"] {
            std::fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            std::fs::write(root.join(f), "").unwrap();
        }
        let read = |sources: &[String], path: &str| {
            let report = CoverageReport {
                files: BTreeMap::from([(path.to_string(), FileCoverage::default())]),
                sources: sources.to_vec(),
            }
            .relative_to(root, "coverage.xml");
            report.files.into_keys().collect::<Vec<_>>()
        };
        let pkgs = [
            root.join("pkga").display().to_string(),
            root.join("pkgb").display().to_string(),
        ];
        assert_eq!(
            read(&pkgs, "mod.py"),
            vec!["pkgb/mod.py"],
            "the second source"
        );
        assert_eq!(read(&pkgs, "__init__.py"), vec!["pkga/__init__.py"]);
        // A container's mount, not this checkout: the path as written.
        assert_eq!(read(&["/app".into()], "src/core.py"), vec!["src/core.py"]);
        assert_eq!(read(&["..".into()], "lib/a.c"), vec!["lib/a.c"]);
        assert_eq!(read(&["lib".into()], "a.c"), vec!["lib/a.c"]);
    }

    /// A package's test run writes paths from the package's folder, and JaCoCo
    /// from the source root: each is the repo's one file it names.
    #[test]
    fn a_path_from_a_package_or_a_source_root_is_the_repos_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let files = [
            "src/foo.ts",
            "packages/web/src/foo.ts",
            "one/src/main/java/com/acme/Foo.java",
            "two/src/main/java/com/acme/Foo.java",
            "two/src/main/java/com/acme/Bar.java",
            "two/src/main/java/org/com/acme/XBar.java",
        ];
        for f in files {
            std::fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            std::fs::write(root.join(f), "").unwrap();
        }
        let files = files.map(str::to_string);
        let read = |report: &str, path: &str| {
            let read = CoverageReport {
                files: BTreeMap::from([(path.to_string(), FileCoverage::default())]),
                sources: vec![],
            }
            .relative_to(root, report)
            .placed(root, report, &files);
            read.files.into_keys().next().unwrap()
        };
        let web = "packages/web/coverage/lcov.info";
        assert_eq!(read(web, "src/foo.ts"), "packages/web/src/foo.ts");
        assert_eq!(read("coverage/lcov.info", "src/foo.ts"), "src/foo.ts");
        let absolute = root.join("src/foo.ts");
        assert_eq!(read(web, absolute.to_str().unwrap()), "src/foo.ts");

        let jacoco = |module: &str| format!("{module}/target/site/jacoco/jacoco.xml");
        for module in ["one", "two"] {
            assert_eq!(
                read(&jacoco(module), "com/acme/Foo.java"),
                format!("{module}/src/main/java/com/acme/Foo.java")
            );
        }
        assert_eq!(
            read(&jacoco("one"), "com/acme/Bar.java"),
            "two/src/main/java/com/acme/Bar.java"
        );
        // Two files it may be, or none: as written.
        assert_eq!(read("all.xml", "com/acme/Foo.java"), "com/acme/Foo.java");
        assert_eq!(read("all.xml", "com/acme/Gen.java"), "com/acme/Gen.java");
    }

    /// A file a source outside the checkout holds (a sibling checkout, an
    /// editable install) is that source's, not the checkout's file of the
    /// same name.
    #[test]
    fn a_file_a_source_outside_the_checkout_holds_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let sibling = dir.path().join("sibling");
        for d in [&root, &sibling] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("utils.py"), "").unwrap();
        }
        let report = CoverageReport {
            files: BTreeMap::from([("utils.py".to_string(), FileCoverage::default())]),
            sources: vec![sibling.display().to_string()],
        }
        .relative_to(&root, "coverage.xml");
        assert!(report.files.is_empty(), "{:?}", report.files.keys());
    }

    #[test]
    fn report_paths_become_repo_relative() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let abs = format!("{}/src/a.rs", root.display());
        assert_eq!(repo_relative(&abs, root).as_deref(), Some("src/a.rs"));
        assert_eq!(
            repo_relative("./src/a.rs", root).as_deref(),
            Some("src/a.rs")
        );
        assert_eq!(repo_relative("src/a.rs", root).as_deref(), Some("src/a.rs"));
        assert_eq!(repo_relative("", root).as_deref(), Some(""));
        assert_eq!(repo_relative("/elsewhere/a.rs", root), None);
        assert_eq!(repo_relative("../a.rs", root), None);
        // Through the root's resolved spelling (macOS: /var → /private/var).
        let canonical = format!("{}/src/b.rs", root.canonicalize().unwrap().display());
        assert_eq!(repo_relative(&canonical, root).as_deref(), Some("src/b.rs"));
    }

    #[test]
    fn two_spellings_of_one_file_merge() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = |lines: &[u32], branches: u32| FileCoverage {
            instrumented: lines.iter().copied().collect(),
            covered: lines.iter().copied().collect(),
            branches_found: branches,
            ..Default::default()
        };
        let report = CoverageReport {
            files: BTreeMap::from([
                (format!("{}/src/a.rs", root.display()), file(&[1], 2)),
                ("src/a.rs".to_string(), file(&[2], 3)),
                ("/elsewhere/dep.rs".to_string(), file(&[1], 0)),
            ]),
            sources: Vec::new(),
        }
        .relative_to(root, "coverage.xml");
        assert_eq!(report.files.keys().collect::<Vec<_>>(), vec!["src/a.rs"]);
        let a = &report.files["src/a.rs"];
        assert_eq!(a.instrumented, BTreeSet::from([1, 2]));
        assert_eq!(a.branches_found, 5);
    }

    #[test]
    fn test_report_serializes_in_the_ui_wire_shape() {
        let report = TestReport {
            suites: vec![TestSuite {
                name: "s".into(),
                cases: vec![
                    TestCase {
                        classname: "m".into(),
                        name: "a".into(),
                        status: TestStatus::Passed,
                        time_ms: Some(12),
                        message: None,
                    },
                    TestCase {
                        classname: "m".into(),
                        name: "b".into(),
                        status: TestStatus::Skipped,
                        time_ms: None,
                        message: None,
                    },
                    TestCase {
                        classname: "m".into(),
                        name: "c".into(),
                        status: TestStatus::Failed,
                        time_ms: None,
                        message: Some("boom\nat a.rs:1".into()),
                    },
                ],
            }],
        };
        let json = serde_json::to_value(&report).expect("serialize");
        assert_eq!(json["suites"][0]["cases"][0]["status"], "passed");
        assert_eq!(json["suites"][0]["cases"][0]["timeMs"], 12);
        // `time_ms` is omitted when absent.
        assert!(json["suites"][0]["cases"][1].get("timeMs").is_none());
        // A message is carried on the case that has one (the capture's
        // `detail_json`, `v_test_case.message`), and only there.
        assert_eq!(json["suites"][0]["cases"][2]["message"], "boom\nat a.rs:1");
        assert!(json["suites"][0]["cases"][0].get("message").is_none());
    }

    #[test]
    fn analysis_report_serializes_in_the_ui_wire_shape() {
        let report = AnalysisReport {
            findings: vec![
                AnalysisFinding {
                    path: "src/a.rs".into(),
                    line: Some(12),
                    column: Some(5),
                    severity: Severity::Warning,
                    rule: Some("clippy::needless_return".into()),
                    message: "unneeded return".into(),
                },
                AnalysisFinding {
                    path: "src/b.rs".into(),
                    line: None,
                    column: None,
                    severity: Severity::Error,
                    rule: None,
                    message: "file-level problem".into(),
                },
            ],
        };
        let json = serde_json::to_value(&report).expect("serialize");
        assert_eq!(json["findings"][0]["severity"], "warning");
        assert_eq!(json["findings"][0]["line"], 12);
        assert_eq!(json["findings"][0]["rule"], "clippy::needless_return");
        assert_eq!(json["findings"][1]["severity"], "error");
        // Optional line/column/rule are omitted when absent.
        assert!(json["findings"][1].get("line").is_none());
        assert!(json["findings"][1].get("column").is_none());
        assert!(json["findings"][1].get("rule").is_none());
    }
}
