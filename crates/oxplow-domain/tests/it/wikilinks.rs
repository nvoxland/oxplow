//! `[[…]]` authoring sugar against oxplow-foundation's declared resources.

use oxplow_domain::uri::resources::{RecordIds, ResourceRegistry};
use oxplow_domain::uri::{canonical_wikilink, classify_wikilinks, OxplowUri, Reference};

fn ids(
    resource: &str,
    store: &str,
    store_param: &str,
    pattern: Option<&str>,
    loose: bool,
) -> RecordIds {
    RecordIds {
        resource: resource.into(),
        store: store.into(),
        store_param: store_param.into(),
        key: "id".into(),
        pattern: pattern.map(str::to_string),
        loose,
    }
}

/// oxplow-foundation's resources with oxtask as a task store (`tsk<n>`,
/// loose) and oxwiki and a vault as the knowledge stores.
fn tasks() -> ResourceRegistry {
    oxplow_domain::uri::resources::foundation()
        .clone()
        .with_record_ids(ids(
            "oxplow/task",
            "oxtask",
            "provider",
            Some(r"tsk\d+"),
            true,
        ))
        .expect("the pattern compiles")
        .with_record_ids(ids(
            "oxplow/knowledge",
            "oxwiki",
            "store",
            Some("[a-z0-9]+(-[a-z0-9]+)*"),
            false,
        ))
        .expect("the pattern compiles")
        .with_record_ids(ids("oxplow/knowledge", "vault", "store", None, false))
        .expect("a store with no pattern")
}

#[test]
fn wikilink_sugar_translates_to_uris() {
    let cases = [
        ("tsk42", "oxplow:oxplow/task?id=tsk42&provider=oxtask"),
        ("git:abc1234", "oxplow:oxplow/commit?sha=abc1234"),
        ("abc1234", "oxplow:oxplow/commit?sha=abc1234"),
        // A resource's own name with its key.
        ("commit:abc1234", "oxplow:oxplow/commit?sha=abc1234"),
        (
            "oxwiki:architecture",
            "oxplow:oxplow/knowledge?id=architecture&store=oxwiki",
        ),
        (
            "vault:Notes/Design.md",
            "oxplow:oxplow/knowledge?id=Notes/Design.md&store=vault",
        ),
        ("request:req3", "oxplow:oxplow/request?id=req3"),
        ("dir:src/", "oxplow:oxplow/dir?path=src"),
        ("dir:src", "oxplow:oxplow/dir?path=src"),
        ("finding:f-9", "oxplow:oxplow/finding?id=f-9"),
        (
            "architecture",
            "oxplow:oxplow/knowledge?id=architecture&store=oxwiki",
        ),
        ("src/a.rs", "oxplow:oxplow/file?path=src/a.rs"),
        ("file:src/a.rs", "oxplow:oxplow/file?path=src/a.rs"),
        (
            "src/a.rs:42",
            "oxplow:oxplow/file?path=src/a.rs#lines=42-42",
        ),
        (
            "src/a.rs@HEAD",
            "oxplow:oxplow/file?path=src/a.rs&rev=git:HEAD",
        ),
        (
            "src/a.rs@HEAD:42",
            "oxplow:oxplow/file?path=src/a.rs&rev=git:HEAD#lines=42-42",
        ),
        ("src/a.rs@disk", "oxplow:oxplow/file?path=src/a.rs"),
        (
            "src/a.rs@local:7",
            "oxplow:oxplow/file?path=src/a.rs#lines=7-7",
        ),
        // A URI itself, of a declared resource.
        (
            "oxplow:oxplow/thread?id=thr3",
            "oxplow:oxplow/thread?id=thr3",
        ),
        (
            "oxplow:oxplow/file?path=src/a@b.rs&rev=git:HEAD#lines=1",
            "oxplow:oxplow/file?path=src/a@b.rs&rev=git:HEAD#lines=1",
        ),
    ];
    for (interior, expected) in cases {
        let got = canonical_wikilink(&tasks(), interior)
            .unwrap_or_else(|| panic!("[[{interior}]] should translate"));
        assert_eq!(got.to_string(), expected, "[[{interior}]]");
    }
    for bad in [
        "",
        "#13",
        "not a ref!",
        "Unknown_Kind:1",
        "oxplow:acme/pr?id=1",
        "request:3",
    ] {
        assert!(
            canonical_wikilink(&tasks(), bad).is_none(),
            "[[{bad}]] should not translate"
        );
    }
}

#[test]
fn classify_wikilinks_reports_the_uri_beside_the_typed_view() {
    let body = "See [[tsk42]], [[git:abc1234]], [[abc1234]], [[dir:src]] and [[missing thing]].";
    let links = classify_wikilinks(&tasks(), body);
    let uris: Vec<Option<String>> = links
        .iter()
        .map(|l| l.canonical.as_ref().map(ToString::to_string))
        .collect();
    let item = "oxplow:oxplow/task?id=tsk42&provider=oxtask";
    assert_eq!(
        uris,
        vec![
            Some(item.into()),
            Some("oxplow:oxplow/commit?sha=abc1234".into()),
            Some("oxplow:oxplow/commit?sha=abc1234".into()),
            Some("oxplow:oxplow/dir?path=src".into()),
            None
        ]
    );
    // The typed view is derived from the URI, never parsed twice.
    assert_eq!(
        links[0].reference,
        Some(Reference::Record {
            resource: "oxplow/task".into(),
            store: "oxtask".into(),
            id: "tsk42".into()
        })
    );
    let uri = |s: &str| OxplowUri::parse(s).unwrap();
    assert_eq!(
        Reference::of(&tasks(), &uri("oxplow:oxplow/commit?sha=abc1234")).unwrap(),
        Reference::Commit("abc1234".into())
    );
    assert!(
        Reference::of(&tasks(), &uri("oxplow:oxplow/request?id=req3")).is_none(),
        "no typed view yet"
    );
}
