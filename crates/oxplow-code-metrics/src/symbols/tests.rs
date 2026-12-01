use super::*;

#[test]
fn every_shipped_symbol_query_compiles_against_its_grammar() {
    for language in crate::for_tests::shipped().all() {
        if !language.analyzable() {
            continue;
        }
        let spec = language.check_symbols();
        assert!(spec.is_ok(), "{}: {}", language.name(), spec.err().unwrap());
    }
}

#[test]
fn a_definition_records_where_its_name_is_and_its_whole_extent() {
    let src = "struct A;\n\nimpl A {\n    pub fn go(&self) {\n        1;\n    }\n}\n";
    let go = extract(&crate::for_tests::shipped(), "a.rs", src)
        .into_iter()
        .find(|d| d.id == "A::go")
        .unwrap();
    assert_eq!(go.name, "go");
    assert_eq!(go.container, vec!["A".to_string()]);
    assert_eq!((go.name_line, go.name_col), (4, 12));
    assert_eq!((go.start_line, go.start_col), (4, 5));
    assert_eq!((go.end_line, go.end_col), (6, 6));
}

#[test]
fn an_unsupported_or_unparseable_file_has_no_definitions() {
    assert!(extract(&crate::for_tests::shipped(), "notes.txt", "fn a() {}").is_empty());
}

#[test]
fn a_query_capturing_an_unknown_name_is_refused() {
    let err = SymbolSpec::compile(
        &crate::for_tests::lang("rust")
            .tree_sitter_language()
            .unwrap(),
        "(function_item name: (identifier) @name) @definition.lambda",
        None,
    )
    .err()
    .unwrap();
    assert!(err.contains("`definition.lambda`"), "{err}");
    let err = SymbolSpec::compile(
        &crate::for_tests::lang("rust")
            .tree_sitter_language()
            .unwrap(),
        "(function_item name: (identifier) @title) @definition.function",
        None,
    )
    .err()
    .unwrap();
    assert!(err.contains("`title`"), "{err}");
}

/// A Rust `impl Trait for Type` is an implements relation from the type to
/// the trait; an inherent `impl Type` is none.
#[test]
fn a_rust_trait_impl_is_an_implements_relation() {
    let src = "struct LocalFs;\n\nimpl FileSystem for LocalFs {\n    fn read(&self) {}\n}\n\nimpl LocalFs {\n    fn new() {}\n}\n\nimpl<T> crate::fs::Store for Cache<T> {}\n";
    let rels = extract_relations(&crate::for_tests::shipped(), "a.rs", src);
    assert_eq!(
        rels.iter()
            .map(|r| (
                r.kind.as_str(),
                r.source.as_str(),
                r.target.as_str(),
                r.line
            ))
            .collect::<Vec<_>>(),
        vec![
            ("implements", "LocalFs", "FileSystem", 3),
            ("implements", "Cache<T>", "crate::fs::Store", 11)
        ]
    );
}

/// A TypeScript class extends its base and implements its interfaces; an
/// interface extends the interfaces it names.
#[test]
fn typescript_extends_and_implements_are_relations() {
    let src = "class Cache extends Store implements Reader, Writer {}\ninterface Reader extends Base {}\nabstract class Shape extends Base {}\n";
    let rels = extract_relations(&crate::for_tests::shipped(), "a.ts", src);
    let mut got: Vec<_> = rels
        .iter()
        .map(|r| (r.kind.as_str(), r.source.as_str(), r.target.as_str()))
        .collect();
    got.sort();
    assert_eq!(
        got,
        vec![
            ("extends", "Cache", "Store"),
            ("extends", "Reader", "Base"),
            ("extends", "Shape", "Base"),
            ("implements", "Cache", "Reader"),
            ("implements", "Cache", "Writer"),
        ]
    );
}

/// A query capturing an unknown relation kind is refused, like a symbol's.
#[test]
fn a_query_capturing_an_unknown_relation_is_refused() {
    let err = SymbolSpec::compile(
        &crate::for_tests::lang("rust")
            .tree_sitter_language()
            .unwrap(),
        "(impl_item trait: (_) @relation.target type: (_) @relation.source) @relation.mixes",
        None,
    )
    .err()
    .unwrap();
    assert!(err.contains("`relation.mixes`"), "{err}");
}
