use oxplow_code_metrics::ImportResolve;

use crate::resolve::{candidates, Candidates};

fn exact(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|p| p.to_string()).collect()
}

/// A relative module is a file beside the importer, with each extension
/// the language's files take, or a folder's index; a package is outside.
#[test]
fn a_relative_import_is_a_file_beside_its_importer() {
    let c = candidates(
        ImportResolve::RelativeFile,
        "apps/web/src/viz/a.ts",
        "../kit/range",
    );
    assert_eq!(
        c.exact,
        exact(&[
            "apps/web/src/kit/range",
            "apps/web/src/kit/range.ts",
            "apps/web/src/kit/range.tsx",
            "apps/web/src/kit/range.js",
            "apps/web/src/kit/range.jsx",
            "apps/web/src/kit/range/index.ts",
            "apps/web/src/kit/range/index.tsx",
            "apps/web/src/kit/range/index.js",
        ])
    );
    // A `.js` written for a `.ts` file (ESM style) is the `.ts` too.
    let js = candidates(ImportResolve::RelativeFile, "src/a.ts", "./b.js");
    assert!(js.exact.contains(&"src/b.ts".to_string()), "{:?}", js.exact);
    assert_eq!(
        candidates(ImportResolve::RelativeFile, "src/a.ts", "react"),
        Candidates::external()
    );
}

/// `crate::a::b::C` is the longest module path that is a file under the
/// crate's `src/`; `self::` and `super::` start from the importer's module;
/// another name is first a module of the importer's own crate, then
/// another crate's `src/lib.rs` in a folder of exactly that name; `std` is
/// outside.
#[test]
fn a_rust_use_is_a_module_file_of_its_crate() {
    let c = candidates(
        ImportResolve::RustModule,
        "crates/app/src/pages/runner.rs",
        "crate::store::Store",
    );
    assert_eq!(
        c.exact,
        exact(&[
            "crates/app/src/store/Store.rs",
            "crates/app/src/store/Store/mod.rs",
            "crates/app/src/store.rs",
            "crates/app/src/store/mod.rs",
        ])
    );
    // `pages/runner.rs` is `pages::runner`: its `super` is `pages`.
    let sup = candidates(
        ImportResolve::RustModule,
        "crates/app/src/pages/runner.rs",
        "super::spec",
    );
    assert_eq!(
        sup.exact[..2],
        exact(&[
            "crates/app/src/pages/spec.rs",
            "crates/app/src/pages/spec/mod.rs"
        ])[..]
    );
    let own = candidates(
        ImportResolve::RustModule,
        "crates/app/src/pages/mod.rs",
        "self::runner",
    );
    assert_eq!(
        own.exact[..1],
        exact(&["crates/app/src/pages/runner.rs"])[..]
    );
    let other = candidates(
        ImportResolve::RustModule,
        "crates/app/src/lib.rs",
        "oxplow_db::Store",
    );
    assert_eq!(other.suffix.as_deref(), Some("/oxplow-db/src/lib.rs"));
    assert_eq!(
        other.exact[..2],
        exact(&[
            "crates/app/src/oxplow_db.rs",
            "crates/app/src/oxplow_db/mod.rs"
        ])[..]
    );
    assert!(other.matches_suffix("crates/oxplow-db/src/lib.rs"));
    assert!(other.matches_suffix("oxplow-db/src/lib.rs"));
    let time = candidates(
        ImportResolve::RustModule,
        "crates/domain/src/lib.rs",
        "time::Timestamp",
    );
    assert!(!time.matches_suffix("crates/oxplow-runtime/src/lib.rs"));
    assert_eq!(
        candidates(ImportResolve::RustModule, "src/lib.rs", "std::fs"),
        Candidates::external()
    );
}

/// A dotted module is a file or a package's `__init__.py`, from the
/// importer's folder when it starts with a dot, else from the root: never
/// any `…/logging.py`.
#[test]
fn a_dotted_import_is_a_module_file_or_package() {
    let rel = candidates(ImportResolve::DottedPath, "pkg/a/b.py", ".c");
    assert_eq!(rel.exact, exact(&["pkg/a/c.py", "pkg/a/c/__init__.py"]));
    let abs = candidates(ImportResolve::DottedPath, "pkg/a/b.py", "pkg.store");
    assert_eq!(abs.exact, exact(&["pkg/store.py", "pkg/store/__init__.py"]));
    assert_eq!(abs.suffix, None);
}
