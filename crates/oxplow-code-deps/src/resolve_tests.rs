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

/// `lib.rs` and `main.rs` of one folder are two crates: an item of the one
/// is never looked for in the other.
#[test]
fn an_item_of_a_crates_root_is_the_roots_own() {
    for root in ["crates/d/src/lib.rs", "crates/d/src/main.rs"] {
        for own in ["self", "crate"] {
            let c = candidates(ImportResolve::RustModule, root, own);
            assert!(c.exact.is_empty(), "{root} {own}: {:?}", c.exact);
        }
        let item = candidates(ImportResolve::RustModule, root, "crate::Daemon");
        assert_eq!(
            item.exact,
            exact(&["crates/d/src/Daemon.rs", "crates/d/src/Daemon/mod.rs"])
        );
    }
}

/// `crate::a::b::C` is the longest module path that is a file under the
/// crate's `src/`; `self::` and `super::` start from the importer's module;
/// another name is first a module of the importer's own module (the only
/// one in scope), then another crate's `src/lib.rs` in a folder of exactly
/// that name; `::name` is always another crate; `std` is outside; a file
/// never names itself.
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
            "crates/app/src/lib.rs",
            "crates/app/src/main.rs",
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
        other.exact,
        exact(&[
            "crates/app/src/oxplow_db.rs",
            "crates/app/src/oxplow_db/mod.rs"
        ])
    );
    // A whole folder name: `time` is never `oxplow-runtime`.
    let time = candidates(
        ImportResolve::RustModule,
        "crates/domain/src/lib.rs",
        "time::Timestamp",
    );
    assert!(!"crates/oxplow-runtime/src/lib.rs".ends_with(time.suffix.as_deref().unwrap()));
    // A submodule sees its own children, not the crate root's.
    let sub = candidates(
        ImportResolve::RustModule,
        "crates/app/src/server/handler.rs",
        "http::StatusCode",
    );
    assert_eq!(
        sub.exact,
        exact(&[
            "crates/app/src/server/handler/http.rs",
            "crates/app/src/server/handler/http/mod.rs"
        ])
    );
    let rooted = candidates(
        ImportResolve::RustModule,
        "crates/domain/src/time.rs",
        "::time::OffsetDateTime",
    );
    assert!(rooted.exact.is_empty(), "{:?}", rooted.exact);
    assert_eq!(rooted.suffix.as_deref(), Some("/time/src/lib.rs"));
    let looped = candidates(
        ImportResolve::RustModule,
        "crates/domain/src/time/mod.rs",
        "self::time::X",
    );
    assert!(
        !looped
            .exact
            .contains(&"crates/domain/src/time/mod.rs".to_string()),
        "{:?}",
        looped.exact
    );
    assert_eq!(
        candidates(ImportResolve::RustModule, "src/lib.rs", "std::fs"),
        Candidates::external()
    );
    // An item of the module file itself is last: `crate::Services` in
    // `lib.rs` (or `main.rs`), `super::Handler` in the parent module's file.
    let item = candidates(
        ImportResolve::RustModule,
        "crates/app/src/pages/runner.rs",
        "crate::Services",
    );
    assert_eq!(
        item.exact[2..],
        exact(&["crates/app/src/lib.rs", "crates/app/src/main.rs"])[..]
    );
    let parent = candidates(
        ImportResolve::RustModule,
        "crates/app/src/commands/bus.rs",
        "super::Handler",
    );
    assert_eq!(
        parent.exact[2..],
        exact(&[
            "crates/app/src/commands.rs",
            "crates/app/src/commands/mod.rs"
        ])[..]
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

/// Each `super` is one module up.
#[test]
fn two_supers_are_two_modules_up() {
    let c = candidates(
        ImportResolve::RustModule,
        "crates/app/src/commands/agent_reads/refs.rs",
        "super::super::ops::Op",
    );
    assert_eq!(
        c.exact,
        exact(&[
            "crates/app/src/commands/ops/Op.rs",
            "crates/app/src/commands/ops/Op/mod.rs",
            "crates/app/src/commands/ops.rs",
            "crates/app/src/commands/ops/mod.rs",
            "crates/app/src/commands.rs",
            "crates/app/src/commands/mod.rs",
        ])
    );
}

/// A module that names a folder (`.`, `..`, a `/` at the end) is that
/// folder's index, never a file named like the folder.
#[test]
fn a_relative_import_of_a_folder_is_its_index() {
    let of = |importer: &str, module: &str| {
        candidates(ImportResolve::RelativeFile, importer, module).exact
    };
    let index = exact(&["src/a/index.ts", "src/a/index.tsx", "src/a/index.js"]);
    assert_eq!(of("src/a/b.ts", "."), index);
    assert_eq!(of("src/a/b.ts", "./"), index);
    assert_eq!(of("src/a/c/d.ts", ".."), index);
    assert_eq!(of("src/c/d.ts", "../a/"), index);
    assert_eq!(
        of("b.ts", "."),
        exact(&["index.ts", "index.tsx", "index.js"])
    );
}
