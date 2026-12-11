use crate::{diff_edges, extract_imports};

#[test]
fn unsupported_extension_yields_empty() {
    assert!(extract_imports(
        &oxplow_code_metrics::for_tests::shipped(),
        "a.md",
        "import foo from 'bar';"
    )
    .is_empty());
}

#[test]
fn diff_added_and_removed() {
    let before = r#"
use std::fs;
use std::io;
"#;
    let after = r#"
use std::fs;
use std::path::Path;
"#;
    let b = extract_imports(&oxplow_code_metrics::for_tests::shipped(), "a.rs", before);
    let a = extract_imports(&oxplow_code_metrics::for_tests::shipped(), "a.rs", after);
    let (added, removed) = diff_edges(&b, &a);
    let added_mods: Vec<&str> = added.iter().map(|e| e.module.as_str()).collect();
    let removed_mods: Vec<&str> = removed.iter().map(|e| e.module.as_str()).collect();
    assert_eq!(added_mods, vec!["std::path::Path"]);
    assert_eq!(removed_mods, vec!["std::io"]);
}

/// `self` and `super` in a module written inside the file are that module
/// and the ones around it: what is read of them is said from the file's own
/// module, which is where an import is looked up.
#[test]
fn an_import_in_an_inline_module_is_said_from_the_file() {
    let source = r#"
use super::a;
mod declared_elsewhere;
mod tests {
    use super::*;
    use super::super::b::C;
    use self::helpers::x;
    use crate::d;
    mod deeper {
        use super::{e, super::f};
        use super::super::super::g;
    }
}
"#;
    let edges = extract_imports(&oxplow_code_metrics::for_tests::shipped(), "a.rs", source);
    let modules: Vec<&str> = edges.iter().map(|e| e.module.as_str()).collect();
    assert_eq!(
        modules,
        [
            "super::a",
            "self",
            "super::b::C",
            "self::tests::helpers::x",
            "crate::d",
            "self::tests::e",
            "self::f",
            "super::g",
        ]
    );
}
