//! The filesystem capability's contract (`.context/filesystems.md`), as a
//! suite run through the interface — [`FileSystem`] — over whatever files
//! the filesystem already holds: it takes them from the filesystem's own
//! listing, so a read-only one needs nothing put in it. It holds an
//! implementation to this:
//!
//! 1. **Listings** — the whole tree names no path twice and names the
//!    folders of every file; one folder lists exactly the rows of the whole
//!    tree that have it as parent; a file, or a folder that isn't there,
//!    lists nothing.
//! 2. **Reads** — a listed file reads; a range is a slice of it, short or
//!    empty past the end, never an error; a folder, or a file that isn't
//!    there, has no bytes.
//! 3. **Stats** — what a listed path is agrees with its listing and its
//!    bytes (a size or a text flag it doesn't say isn't checked), and a path
//!    that isn't there is `None`.
//! 4. **Writes** — a `writable` one reads back what was written, and a
//!    second write replaces the first.
//!
//! A path that leaves the filesystem and a write to a read-only one are
//! refused before an extension's filesystem is called, so they are not
//! checked here; core's own filesystems are held to them by the tests in
//! `fixture_checks`, over a tree of known content.
//!
//! The interface has no delete: the file a run writes ([`WRITTEN`], the
//! same one every run) stays, and the run says so.

use std::collections::BTreeSet;

use oxplow_domain::filesystem::{ByteRange, FileSystem, FsCx, FsEntry, FsKind, WRITABLE};

use super::{Finding, SuiteRun};

#[cfg(test)]
mod fixture_checks;
#[cfg(test)]
pub(crate) use fixture_checks::*;

/// The file a run writes in a `writable` filesystem.
pub const WRITTEN: &str = "oxplow-conformance.txt";
/// A path no filesystem has.
const ABSENT: &str = "oxplow-conformance-absent/nope.txt";

/// How many files, and how many folders, a run looks at.
const SAMPLE: usize = 8;
/// How many files are asked their size to find [`SAMPLE`] small ones.
const CANDIDATES: usize = 64;
/// A file larger than this is not read whole.
const MAX_BYTES: u64 = 1024 * 1024;
/// How much of a file's start says whether it is text.
const TEXT_PREFIX: usize = 8 * 1024;

/// Run every check against `fs` at its default revision, for `cx`.
pub async fn suite(fs: &dyn FileSystem, cx: &FsCx) -> SuiteRun {
    let mut run = Run {
        fs,
        cx,
        findings: Vec::new(),
        left: Vec::new(),
    };
    // First: what it writes is a file the other checks find.
    run.writes().await;
    run.reads().await;
    SuiteRun {
        findings: run.findings,
        left: run.left,
    }
}

struct Run<'a> {
    fs: &'a dyn FileSystem,
    cx: &'a FsCx,
    findings: Vec<Finding>,
    left: Vec<String>,
}

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn rows<'a>(entries: impl Iterator<Item = &'a FsEntry>) -> BTreeSet<(&'a str, &'static str)> {
    entries
        .map(|e| (e.path.as_str(), e.kind.as_str()))
        .collect()
}

impl Run<'_> {
    fn fail(&mut self, check: &'static str, message: impl Into<String>) {
        self.findings.push(Finding {
            check,
            message: message.into(),
        });
    }

    async fn writes(&mut self) {
        const CHECK: &str = "a_write_reads_back_and_replaces";
        if !self.fs.has_feature(WRITABLE) {
            return;
        }
        for content in ["first\n", "second, and longer\n", "3\n"] {
            if let Err(e) = self.fs.write(self.cx, WRITTEN, content.as_bytes()).await {
                return self.fail(CHECK, format!("writing {WRITTEN} gave: {e}"));
            }
            if self.left.is_empty() {
                self.left
                    .push(format!("{WRITTEN} in the `{}` filesystem", self.fs.id()));
            }
            match self.fs.read(self.cx, None, WRITTEN, None).await {
                Ok(Some(bytes)) if bytes == content.as_bytes() => {}
                Ok(Some(bytes)) => self.fail(
                    CHECK,
                    format!(
                        "{WRITTEN} was written as {content:?} and read as {:?}",
                        String::from_utf8_lossy(&bytes)
                    ),
                ),
                Ok(None) => self.fail(CHECK, format!("{WRITTEN} was written and isn't there")),
                Err(e) => self.fail(CHECK, format!("reading {WRITTEN} back gave: {e}")),
            }
        }
    }

    async fn reads(&mut self) {
        let tree = match self.fs.list(self.cx, None, None).await {
            Ok(tree) => tree,
            Err(e) => {
                return self.fail(
                    "the_whole_tree_lists",
                    format!("`list` with no `parent` gave: {e}"),
                )
            }
        };
        self.absent().await;
        self.listings(&tree).await;
        let files = tree.iter().filter(|e| e.kind == FsKind::File);
        let mut read = 0;
        for file in files.take(CANDIDATES) {
            if read == SAMPLE {
                break;
            }
            if self.file(&file.path).await {
                read += 1;
            }
        }
        for dir in tree.iter().filter(|e| e.kind == FsKind::Dir).take(SAMPLE) {
            self.folder(&dir.path).await;
        }
        if read == 0 && self.findings.is_empty() {
            self.fail(
                "it_holds_a_file_to_check",
                format!(
                    "the whole tree lists no file of at most {MAX_BYTES} bytes, so nothing was \
                     read: give the test a configuration whose files it can read"
                ),
            );
        }
    }

    /// What isn't there is nothing, not an error.
    async fn absent(&mut self) {
        const CHECK: &str = "what_is_not_there_is_nothing";
        match self.fs.stat(self.cx, None, ABSENT).await {
            Ok(None) => {}
            Ok(Some(stat)) => self.fail(CHECK, format!("`stat` of {ABSENT} gave {stat:?}")),
            Err(e) => self.fail(CHECK, format!("`stat` of {ABSENT} gave: {e}")),
        }
        let range = ByteRange { offset: 0, len: 1 };
        for range in [None, Some(range)] {
            match self.fs.read(self.cx, None, ABSENT, range).await {
                Ok(None) => {}
                Ok(Some(b)) => {
                    self.fail(CHECK, format!("`read` of {ABSENT} gave {} bytes", b.len()))
                }
                Err(e) => self.fail(CHECK, format!("`read` of {ABSENT} gave: {e}")),
            }
        }
        self.lists_nothing(CHECK, parent_of(ABSENT)).await;
    }

    async fn lists_nothing(&mut self, check: &'static str, parent: &str) {
        match self.fs.list(self.cx, None, Some(parent)).await {
            Ok(entries) if entries.is_empty() => {}
            Ok(entries) => self.fail(
                check,
                format!("`list` of {parent} gave {:?}", rows(entries.iter())),
            ),
            Err(e) => self.fail(check, format!("`list` of {parent} gave: {e}")),
        }
    }

    async fn listings(&mut self, tree: &[FsEntry]) {
        let mut seen = BTreeSet::new();
        if let Some(twice) = tree.iter().find(|e| !seen.insert(e.path.as_str())) {
            self.fail(
                "the_whole_tree_names_a_path_once",
                format!("{} is listed twice", twice.path),
            );
        }
        let dirs: BTreeSet<&str> = tree
            .iter()
            .filter(|e| e.kind == FsKind::Dir)
            .map(|e| e.path.as_str())
            .collect();
        let orphan = tree
            .iter()
            .find(|e| !parent_of(&e.path).is_empty() && !dirs.contains(parent_of(&e.path)));
        if let Some(orphan) = orphan {
            self.fail(
                "the_whole_tree_names_every_folder",
                format!(
                    "{} is listed and its folder {} isn't",
                    orphan.path,
                    parent_of(&orphan.path)
                ),
            );
        }
        for parent in std::iter::once("").chain(dirs.iter().copied().take(SAMPLE)) {
            const CHECK: &str = "a_folder_lists_its_own_level";
            let name = if parent.is_empty() {
                "the root"
            } else {
                parent
            };
            match self.fs.list(self.cx, None, Some(parent)).await {
                Ok(listed) => {
                    let got = rows(listed.iter());
                    let want = rows(tree.iter().filter(|e| parent_of(&e.path) == parent));
                    if let Some((path, kind)) = want.difference(&got).next() {
                        self.fail(
                            CHECK,
                            format!("the whole tree has the {kind} {path} and {name} doesn't"),
                        );
                    }
                    // A folder the walk names and doesn't enter (a link to
                    // one) has no rows there, and lists on its own.
                    let entered = parent.is_empty() || !want.is_empty();
                    if let Some((path, kind)) = got.difference(&want).next().filter(|_| entered) {
                        self.fail(
                            CHECK,
                            format!(
                                "{name} lists the {kind} {path}, which the whole tree doesn't \
                                 have there"
                            ),
                        );
                    }
                }
                Err(e) => self.fail(CHECK, format!("`list` of {name} gave: {e}")),
            }
        }
    }

    /// Check a listed file's stat against its bytes, and its ranges.
    /// Whether it was read: a large file isn't.
    async fn file(&mut self, path: &str) -> bool {
        const STAT: &str = "stat_describes_what_read_returns";
        const RANGE: &str = "a_range_is_a_slice";
        let stat = match self.fs.stat(self.cx, None, path).await {
            Ok(Some(stat)) => stat,
            Ok(None) => {
                self.fail(
                    STAT,
                    format!("{path} is listed and `stat` has nothing there"),
                );
                return true;
            }
            Err(e) => {
                self.fail(STAT, format!("`stat` of {path} gave: {e}"));
                return true;
            }
        };
        if stat.kind != FsKind::File {
            self.fail(
                STAT,
                format!("{path} is listed as a file and `stat` says dir"),
            );
            return true;
        }
        if stat.size.is_some_and(|size| size > MAX_BYTES) {
            return false;
        }
        let whole = match self.fs.read(self.cx, None, path, None).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                self.fail(
                    "a_listed_file_reads",
                    format!("{path} is listed and has no bytes"),
                );
                return true;
            }
            Err(e) => {
                self.fail("a_listed_file_reads", format!("`read` of {path} gave: {e}"));
                return true;
            }
        };
        let len = whole.len() as u64;
        if let Some(size) = stat.size.filter(|size| *size != len) {
            self.fail(STAT, format!("{path} says {size} bytes and reads {len}"));
        }
        let text = !whole[..whole.len().min(TEXT_PREFIX)].contains(&0);
        if stat.is_text.is_some_and(|said| said != text) {
            let holds = if text { "no" } else { "a" };
            self.fail(
                STAT,
                format!(
                    "{path} says is_text: {} and its first 8 KB hold {holds} NUL byte",
                    !text
                ),
            );
        }
        let ranges = [
            (0, len / 2),
            (len / 3, len / 3 + 1),
            (len / 2, len + 9),
            (len + 9, 4),
        ];
        for (offset, len) in ranges {
            let range = ByteRange { offset, len };
            let asked = format!("{path} from {offset} for {len}");
            match self.fs.read(self.cx, None, path, Some(range)).await {
                Ok(Some(bytes)) if bytes == range.slice(&whole) => {}
                Ok(Some(bytes)) => self.fail(
                    RANGE,
                    format!(
                        "{asked} gave {} bytes that aren't the {} of the whole file there",
                        bytes.len(),
                        range.slice(&whole).len()
                    ),
                ),
                Ok(None) => self.fail(RANGE, format!("{asked} gave no file")),
                Err(e) => self.fail(RANGE, format!("{asked} gave: {e}")),
            }
        }
        self.lists_nothing("a_file_has_no_children", path).await;
        true
    }

    async fn folder(&mut self, path: &str) {
        const CHECK: &str = "a_folder_is_one";
        match self.fs.stat(self.cx, None, path).await {
            Ok(Some(stat)) if stat.kind == FsKind::Dir => {}
            Ok(Some(_)) => self.fail(
                CHECK,
                format!("{path} is listed as a folder and `stat` says file"),
            ),
            Ok(None) => self.fail(
                CHECK,
                format!("{path} is listed and `stat` has nothing there"),
            ),
            Err(e) => self.fail(CHECK, format!("`stat` of {path} gave: {e}")),
        }
        match self.fs.read(self.cx, None, path, None).await {
            Ok(None) => {}
            Ok(Some(_)) => self.fail(CHECK, format!("the folder {path} reads as a file")),
            Err(e) => self.fail(CHECK, format!("`read` of the folder {path} gave: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use oxplow_domain::filesystem::{FsError, FsStat};
    use parking_lot::Mutex;

    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Fault {
        None,
        WrongSize,
        WrongText,
        StatsAbsent,
        IgnoresOffset,
        RangePastEndFails,
        AbsentReadFails,
        NoFolders,
        WholeTreeAsLevel,
        FileTwice,
        FolderHasBytes,
        WriteDropped,
    }

    struct Mem {
        files: Mutex<BTreeMap<String, Vec<u8>>>,
        writable: bool,
        fault: Fault,
    }

    fn mem(writable: bool, fault: Fault) -> Mem {
        Mem {
            files: Mutex::new(fixture().into_iter().collect()),
            writable,
            fault,
        }
    }

    impl Mem {
        fn dirs(&self) -> BTreeSet<String> {
            let mut dirs = BTreeSet::new();
            for path in self.files.lock().keys() {
                let mut at = parent_of(path);
                while !at.is_empty() {
                    dirs.insert(at.to_string());
                    at = parent_of(at);
                }
            }
            dirs
        }
    }

    #[async_trait::async_trait]
    impl FileSystem for Mem {
        fn id(&self) -> &str {
            "acme:mem"
        }
        fn features(&self) -> &[&'static str] {
            if self.writable {
                &[WRITABLE]
            } else {
                &[]
            }
        }
        async fn stat(
            &self,
            _: &FsCx,
            _: Option<&str>,
            path: &str,
        ) -> Result<Option<FsStat>, FsError> {
            let stat = |kind, size, is_text| FsStat {
                kind,
                size,
                modified_at: None,
                is_text,
                language: None,
            };
            if let Some(bytes) = self.files.lock().get(path) {
                let off = u64::from(self.fault == Fault::WrongSize);
                let text = !bytes.contains(&0) != (self.fault == Fault::WrongText);
                return Ok(Some(stat(
                    FsKind::File,
                    Some(bytes.len() as u64 + off),
                    Some(text),
                )));
            }
            let dir = self.dirs().contains(path) || self.fault == Fault::StatsAbsent;
            Ok(dir.then(|| stat(FsKind::Dir, None, None)))
        }
        async fn read(
            &self,
            _: &FsCx,
            _: Option<&str>,
            path: &str,
            range: Option<ByteRange>,
        ) -> Result<Option<Vec<u8>>, FsError> {
            let Some(bytes) = self.files.lock().get(path).cloned() else {
                return match self.fault {
                    Fault::AbsentReadFails => Err(FsError::Invalid("no such file".into())),
                    Fault::FolderHasBytes if self.dirs().contains(path) => Ok(Some(Vec::new())),
                    _ => Ok(None),
                };
            };
            let Some(mut range) = range else {
                return Ok(Some(bytes));
            };
            if self.fault == Fault::RangePastEndFails && range.offset > bytes.len() as u64 {
                return Err(FsError::Invalid("past the end".into()));
            }
            if self.fault == Fault::IgnoresOffset {
                range.offset = 0;
            }
            Ok(Some(range.slice(&bytes)))
        }
        async fn list(
            &self,
            _: &FsCx,
            _: Option<&str>,
            parent: Option<&str>,
        ) -> Result<Vec<FsEntry>, FsError> {
            let entry = |path: String, kind| FsEntry {
                path,
                kind,
                status: None,
            };
            let files: Vec<String> = self.files.lock().keys().cloned().collect();
            let mut out: Vec<FsEntry> = files.into_iter().map(|p| entry(p, FsKind::File)).collect();
            if self.fault == Fault::FileTwice && parent.is_none() {
                out.push(out[0].clone());
            }
            if self.fault != Fault::NoFolders {
                out.extend(self.dirs().into_iter().map(|p| entry(p, FsKind::Dir)));
            }
            if let Some(parent) = parent {
                out.retain(|e| {
                    parent_of(&e.path) == parent
                        || (self.fault == Fault::WholeTreeAsLevel && parent.is_empty())
                });
            }
            out.sort_by(|a, b| a.path.cmp(&b.path));
            Ok(out)
        }
        async fn write(&self, _: &FsCx, path: &str, content: &[u8]) -> Result<(), FsError> {
            if !self.writable {
                return Err(FsError::ReadOnly(self.id().to_string()));
            }
            let mut files = self.files.lock();
            if self.fault != Fault::WriteDropped || !files.contains_key(path) {
                files.insert(path.to_string(), content.to_vec());
            }
            Ok(())
        }
    }

    async fn checks_failed(fs: &Mem) -> BTreeSet<&'static str> {
        let run = suite(fs, &FsCx::default()).await;
        run.findings.iter().map(|f| f.check).collect()
    }

    #[tokio::test]
    async fn a_filesystem_that_keeps_the_contract_passes_and_says_what_it_left() {
        for writable in [false, true] {
            let fs = mem(writable, Fault::None);
            let run = suite(&fs, &FsCx::default()).await;
            assert_eq!(run.findings, Vec::new());
            assert_eq!(!run.left.is_empty(), writable, "{:?}", run.left);
        }
    }

    #[tokio::test]
    async fn each_break_of_the_contract_fails_its_own_check() {
        for (fault, check) in [
            (Fault::WrongSize, "stat_describes_what_read_returns"),
            (Fault::WrongText, "stat_describes_what_read_returns"),
            (Fault::StatsAbsent, "what_is_not_there_is_nothing"),
            (Fault::AbsentReadFails, "what_is_not_there_is_nothing"),
            (Fault::IgnoresOffset, "a_range_is_a_slice"),
            (Fault::RangePastEndFails, "a_range_is_a_slice"),
            (Fault::NoFolders, "the_whole_tree_names_every_folder"),
            (Fault::WholeTreeAsLevel, "a_folder_lists_its_own_level"),
            (Fault::FileTwice, "the_whole_tree_names_a_path_once"),
            (Fault::FolderHasBytes, "a_folder_is_one"),
            (Fault::WriteDropped, "a_write_reads_back_and_replaces"),
        ] {
            let failed = checks_failed(&mem(true, fault)).await;
            assert!(failed.contains(check), "{fault:?}: {failed:?}");
        }
    }

    /// Nothing to read is told, not passed; a file it wrote is enough.
    #[tokio::test]
    async fn an_empty_filesystem_is_not_a_pass() {
        let empty = |writable| Mem {
            files: Mutex::default(),
            writable,
            fault: Fault::None,
        };
        assert_eq!(
            checks_failed(&empty(false)).await,
            BTreeSet::from(["it_holds_a_file_to_check"])
        );
        assert_eq!(checks_failed(&empty(true)).await, BTreeSet::new());
    }
}
