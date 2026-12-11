//! Where an import's module is in the workspace: the files it may name,
//! by the strategy the language's pack says (`imports.resolve` in its
//! `analysis.yaml`). Pure: what exists is the caller's to check (the symbol
//! collector resolves a stream's relations against its current files after
//! each snapshot, so a target added later resolves then).

use oxplow_code_metrics::ImportResolve;

/// The files an import may name, most specific first, and a path suffix
/// for one that may be in any folder (another crate's `/<name>/src/lib.rs`:
/// a whole folder name). Neither: it is outside the workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Candidates {
    pub exact: Vec<String>,
    pub suffix: Option<String>,
}

impl Candidates {
    /// Outside the workspace: nothing to look for.
    pub fn external() -> Self {
        Self::default()
    }

    pub fn is_external(&self) -> bool {
        self.exact.is_empty() && self.suffix.is_none()
    }
}

/// The files `module`, imported by the file at `importer`, may be.
pub fn candidates(strategy: ImportResolve, importer: &str, module: &str) -> Candidates {
    match strategy {
        ImportResolve::RelativeFile => relative_file(importer, module),
        ImportResolve::RustModule => rust_module(importer, module),
        ImportResolve::DottedPath => dotted_path(importer, module),
    }
}

/// `importer`'s folder (empty at the root).
fn folder(path: &str) -> &str {
    path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

/// `base` joined with `rel` (`/`-separated), `.` and `..` resolved; None
/// when `..` climbs out of the workspace.
fn join(base: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    for p in rel.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

const SCRIPT_EXTENSIONS: [&str; 4] = [".ts", ".tsx", ".js", ".jsx"];
const INDEX_FILES: [&str; 3] = ["/index.ts", "/index.tsx", "/index.js"];

fn relative_file(importer: &str, module: &str) -> Candidates {
    if !matches!(module.split('/').next(), Some("." | "..")) {
        return Candidates::external();
    }
    let Some(base) = join(folder(importer), module) else {
        return Candidates::external();
    };
    // `.`, `..` and `./x/` are a folder: its index, never `x.ts`.
    if matches!(module.rsplit('/').next(), Some("" | "." | "..")) {
        let index = |i: &&str| format!("{base}{i}").trim_start_matches('/').to_string();
        return Candidates {
            exact: INDEX_FILES.iter().map(index).collect(),
            suffix: None,
        };
    }
    let mut exact = vec![base.clone()];
    exact.extend(SCRIPT_EXTENSIONS.iter().map(|e| format!("{base}{e}")));
    exact.extend(INDEX_FILES.iter().map(|i| format!("{base}{i}")));
    // ESM writes the built name (`./b.js`) for the source `./b.ts`.
    for built in [".js", ".jsx", ".mjs"] {
        if let Some(stem) = base.strip_suffix(built) {
            exact.extend([".ts", ".tsx"].iter().map(|e| format!("{stem}{e}")));
        }
    }
    Candidates {
        exact,
        suffix: None,
    }
}

/// The crates whose modules are never the workspace's.
const RUST_OUTSIDE: [&str; 3] = ["std", "core", "alloc"];

fn rust_module(importer: &str, module: &str) -> Candidates {
    // `use a::{b, c}` and `use a::b as c`: the path before them.
    let path = module
        .split(['{', ' '])
        .next()
        .unwrap_or("")
        .trim_end_matches("::");
    // `::name` is always another crate, never a module in scope.
    let rooted = path.starts_with("::");
    let segs: Vec<&str> = path.split("::").filter(|s| !s.is_empty()).collect();
    let Some((&head, rest)) = segs.split_first() else {
        return Candidates::external();
    };
    // The crate's `src/`, and the importer's own module folder: `a/b.rs`
    // is the module `a/b`; `mod.rs`, `lib.rs` and `main.rs` are their folder's.
    let root = match importer.find("/src/") {
        Some(at) => &importer[..at + 5],
        None if importer.starts_with("src/") => "src/",
        None => "",
    };
    let own = {
        let dir = folder(importer);
        let file = importer.rsplit('/').next().unwrap_or(importer);
        match file {
            "mod.rs" | "lib.rs" | "main.rs" => dir.to_string(),
            f => join(dir, f.trim_end_matches(".rs")).unwrap_or_default(),
        }
    };
    let (base, segs) = match head {
        "crate" => (root.trim_end_matches('/').to_string(), rest),
        "self" => (own, rest),
        "super" => {
            // Each one more is one module up.
            let more = rest.iter().take_while(|s| **s == "super").count();
            let base = (0..=more).fold(own.as_str(), |at, _| folder(at));
            (base.to_string(), &rest[more..])
        }
        name if RUST_OUTSIDE.contains(&name) => return Candidates::external(),
        // A child module of the importer's own module by that name first
        // (the only one in scope since the 2018 edition), then another
        // crate: a folder of that name holding `src/lib.rs`.
        name => {
            let module = join(&own, name).unwrap_or_default();
            let exact = if rooted {
                Vec::new()
            } else {
                [format!("{module}.rs"), format!("{module}/mod.rs")]
                    .into_iter()
                    .filter(|c| c != importer)
                    .collect()
            };
            return Candidates {
                exact,
                suffix: Some(format!("/{}/src/lib.rs", name.replace('_', "-"))),
            };
        }
    };
    // The longest module path first: `a::b::C` may be the file `a/b/C.rs`
    // or the item `C` in `a/b.rs`.
    let mut exact = Vec::new();
    for k in (1..=segs.len()).rev() {
        let module = join(&base, &segs[..k].join("/")).unwrap_or_default();
        exact.push(format!("{module}.rs"));
        exact.push(format!("{module}/mod.rs"));
    }
    // An item of the module file itself (`crate::Services` in `lib.rs`,
    // `super::Handler` in the parent module's file) is last.
    // A crate has one root file: `lib.rs` and `main.rs` beside each other are
    // two crates, neither of them the other's.
    let is_root = [format!("{root}lib.rs"), format!("{root}main.rs")]
        .iter()
        .any(|file| file == importer);
    if base == root.trim_end_matches('/') && is_root {
        // The item is in the importer itself.
    } else if base == root.trim_end_matches('/') {
        exact.push(format!("{base}/lib.rs"));
        exact.push(format!("{base}/main.rs"));
    } else {
        exact.push(format!("{base}.rs"));
        exact.push(format!("{base}/mod.rs"));
    }
    // A file never names itself.
    exact.retain(|c| c != importer);
    Candidates {
        exact,
        suffix: None,
    }
}

fn dotted_path(importer: &str, module: &str) -> Candidates {
    let dots = module.chars().take_while(|c| *c == '.').count();
    let rest = module[dots..].replace('.', "/");
    if dots > 0 {
        // `.x` is beside the importer; each more dot one folder up.
        let mut base = folder(importer).to_string();
        for _ in 1..dots {
            base = folder(&base).to_string();
        }
        let Some(at) = join(&base, &rest) else {
            return Candidates::external();
        };
        return Candidates {
            exact: vec![format!("{at}.py"), format!("{at}/__init__.py")],
            suffix: None,
        };
    }
    if rest.is_empty() {
        return Candidates::external();
    }
    Candidates {
        exact: vec![format!("{rest}.py"), format!("{rest}/__init__.py")],
        suffix: None,
    }
}
