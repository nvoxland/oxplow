//! Extension declarations projected onto the shared settings registry.
//!
//! The declaration remains a convenient nested schema for `config('/pointer')`
//! consumers. Storage and precedence are per registered key: no object merge
//! happens here, and SQL/condition projections never resolve secret values.

use std::collections::BTreeMap;

use oxplow_config::settings::{SecretMask, SettingDefinition, SettingsRegistry, SettingsStore};
use serde_json::{Map, Value};

use super::extensions::{config_schema::ConfigurationFile, Extension};

const MAX_DEPTH: usize = 64;
const OWNER_PREFIX: &str = "extension/";

#[derive(Debug, thiserror::Error)]
pub(crate) enum ExtensionSettingsError {
    #[error("invalid extension setting declaration: {0}")]
    Declaration(&'static str),
    #[error("settings schema annotation `{0}` is unknown; the annotations are {ANNOTATIONS:?}")]
    UnknownAnnotation(String),
    #[error("extension settings could not be resolved")]
    Resolution,
    #[error("extension settings conflict with another registered definition")]
    Registry,
}

/// The key of the secret setting a credential named `name` is: the
/// `x-secret` property of that name in the `configuration:` of an extension
/// in `namespace`.
pub(crate) fn credential_key(namespace: &str, name: &str) -> String {
    format!("{namespace}.{}", key_segment(name))
}

/// Why `name` can't be a credential of `extension`: none when its
/// `configuration:` declares a secret text setting of that name.
pub(crate) fn credential_problem(extension: &Extension, name: &str) -> Option<String> {
    let key = credential_key(&extension.namespace, name);
    let declared = definitions(extension)
        .ok()?
        .into_iter()
        .find(|definition| definition.key == key);
    let wrong = match declared {
        None => "isn't a setting of this extension",
        Some(d) if !d.secret => "is a setting of this extension, but not a secret",
        Some(d) if d.schema.get("type").and_then(Value::as_str) != Some("string") => {
            "is a secret of this extension, but not a text"
        }
        Some(_) => return None,
    };
    Some(format!(
        "credential `{name}` {wrong}: declare `{name}: {{ type: string, x-secret: true }}` under \
         `configuration.schema.properties`"
    ))
}

/// The `x-` annotations a settings schema may carry.
const ANNOTATIONS: [&str; 6] = [
    "x-category",
    "x-secret",
    "x-atomic",
    "x-order",
    "x-ui",
    "x-mask",
];

struct Binding {
    definition: SettingDefinition,
    path: Vec<String>,
}

/// Translate fixed schema fields into independent settings. A schema node with
/// `x-atomic: true`, a dynamic object, or an array is one complete setting.
/// Metadata annotations are intentionally distinct from validation keywords.
pub(crate) fn definitions(
    extension: &Extension,
) -> Result<Vec<SettingDefinition>, ExtensionSettingsError> {
    let Some(declaration) = &extension.configuration else {
        return Ok(Vec::new());
    };
    definitions_for(&extension.namespace, declaration)
}

pub(crate) fn definitions_for(
    namespace: &str,
    declaration: &ConfigurationFile,
) -> Result<Vec<SettingDefinition>, ExtensionSettingsError> {
    Ok(bindings_for(namespace, declaration)?
        .into_iter()
        .map(|binding| binding.definition)
        .collect())
}

/// Replace the extension-owned portion of a registry in one swap. Shipped
/// extensions may share a namespace and therefore a merged declaration; those
/// identical definitions count once. Core definitions keep their own owner.
pub(crate) fn replace_extensions(
    registry: &mut SettingsRegistry,
    extensions: &[Extension],
) -> Result<(), ExtensionSettingsError> {
    let mut entries = BTreeMap::new();
    let mut categories = BTreeMap::new();
    for extension in extensions.iter().filter(|extension| extension.enabled) {
        if let Some(declaration) = &extension.configuration {
            for (id, category) in &declaration.categories {
                categories.entry(id.clone()).or_insert_with(|| {
                    oxplow_config::settings::SettingCategory {
                        id: id.clone(),
                        title: category.title.clone(),
                        description: category.description.clone(),
                        order: category.order,
                        owner: format!("{OWNER_PREFIX}{}", extension.namespace),
                    }
                });
            }
        }
        for definition in definitions(extension)? {
            if let Some(previous) = entries.get(&definition.key) {
                if serde_json::to_value(previous).ok() != serde_json::to_value(&definition).ok() {
                    return Err(ExtensionSettingsError::Registry);
                }
            } else {
                entries.insert(definition.key.clone(), definition);
            }
        }
    }
    let mut candidate = registry.clone();
    let owners: Vec<String> = candidate
        .definitions()
        .map(|definition| &definition.owner)
        .chain(candidate.categories().map(|category| &category.owner))
        .filter(|owner| owner.starts_with(OWNER_PREFIX))
        .cloned()
        .collect();
    for owner in owners {
        candidate.remove_owner(&owner);
    }
    candidate
        .register_many(entries.into_values())
        .map_err(|_| ExtensionSettingsError::Registry)?;
    candidate
        .register_categories(categories.into_values())
        .map_err(|_| ExtensionSettingsError::Registry)?;
    *registry = candidate;
    Ok(())
}

/// Reconstruct the extension's nested view from independently resolved values.
/// With `public`, omit secret settings before any secure-store read: SQL and
/// contribution conditions must never resolve a secret into a published value.
/// Only an authorized host consumer should request the secret-bearing view.
pub(crate) fn values_for(
    namespace: &str,
    declaration: &ConfigurationFile,
    store: &SettingsStore,
    public: bool,
) -> Result<Value, ExtensionSettingsError> {
    let mut root = Value::Object(Map::new());
    let bindings: Vec<_> = bindings_for(namespace, declaration)?
        .into_iter()
        .filter(|binding| !(public && binding.definition.secret))
        .collect();
    let keys: Vec<_> = bindings
        .iter()
        .map(|binding| binding.definition.key.as_str())
        .collect();
    let snapshot = store
        .snapshot()
        .map_err(|_| ExtensionSettingsError::Resolution)?;
    let settings = keys
        .iter()
        .map(|key| snapshot.get(key, None))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ExtensionSettingsError::Resolution)?;
    for (binding, setting) in bindings.iter().zip(settings) {
        if let Some(value) = setting.value {
            insert(&mut root, &binding.path, value)?;
        }
    }
    if !public {
        let schema = declaration
            .prepare()
            .map_err(|_| ExtensionSettingsError::Resolution)?;
        if !schema.validate_resolved(&root).is_empty() {
            return Err(ExtensionSettingsError::Resolution);
        }
    }
    Ok(root)
}

/// Preserve ordinary segments, reserving one prefix for reversible UTF-8 hex
/// escapes. Encoding the entire unusual segment keeps dots distinct from paths.
use oxplow_config::settings::key_segment;

fn insert(root: &mut Value, path: &[String], value: Value) -> Result<(), ExtensionSettingsError> {
    let Some((key, parents)) = path.split_last() else {
        return Err(ExtensionSettingsError::Declaration("empty key"));
    };
    let mut at = root;
    for parent in parents {
        at = at
            .as_object_mut()
            .ok_or(ExtensionSettingsError::Declaration("overlapping keys"))?
            .entry(parent.clone())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    at.as_object_mut()
        .ok_or(ExtensionSettingsError::Declaration("overlapping keys"))?
        .insert(key.clone(), value);
    Ok(())
}

fn bindings_for(
    namespace: &str,
    declaration: &ConfigurationFile,
) -> Result<Vec<Binding>, ExtensionSettingsError> {
    let mut out = Vec::new();
    let properties = declaration
        .schema
        .get("properties")
        .and_then(Value::as_object)
        .ok_or(ExtensionSettingsError::Declaration(
            "object properties required",
        ))?;
    for (key, schema) in properties {
        collect(
            namespace,
            declaration,
            schema,
            &mut vec![key.clone()],
            None,
            &mut out,
        )?;
    }
    Ok(out)
}

fn collect(
    namespace: &str,
    declaration: &ConfigurationFile,
    schema: &Value,
    path: &mut Vec<String>,
    category: Option<&str>,
    out: &mut Vec<Binding>,
) -> Result<(), ExtensionSettingsError> {
    if path.len() > MAX_DEPTH {
        return Err(ExtensionSettingsError::Declaration("nesting limit"));
    }
    let schema = dereference(&declaration.schema, schema)?;
    if let Some(unknown) = schema.as_object().and_then(|node| {
        node.keys()
            .find(|key| key.starts_with("x-") && !ANNOTATIONS.contains(&key.as_str()))
    }) {
        return Err(ExtensionSettingsError::UnknownAnnotation(unknown.clone()));
    }
    let category = text(&schema, "x-category").or(category);
    let secret = flag(&schema, "x-secret")?;
    let properties = schema.get("properties").and_then(Value::as_object);
    let dynamic = schema
        .get("additionalProperties")
        .is_some_and(|additional| additional != &Value::Bool(false));
    if schema.get("type").and_then(Value::as_str) == Some("object")
        && !dynamic
        && !secret
        && !flag(&schema, "x-atomic")?
    {
        if let Some(properties) = properties.filter(|properties| !properties.is_empty()) {
            for (key, property) in properties {
                path.push(key.clone());
                collect(namespace, declaration, property, path, category, out)?;
                path.pop();
            }
            return Ok(());
        }
    }

    // A secret is a setting of its own (it has no plain value in a file): one
    // inside a dynamic object, an array or an `x-atomic` setting would be
    // stored as plain YAML with the rest.
    if !secret && holds_secret(&declaration.schema, &schema, 0) {
        return Err(ExtensionSettingsError::Declaration(
            "x-secret inside a dynamic object, an array or an x-atomic setting isn't kept \
             secret: declare the secret as a property of its own",
        ));
    }
    let mut schema_with_defs = schema.clone();
    if let Some(definitions) = declaration.schema.get("$defs") {
        schema_with_defs
            .as_object_mut()
            .ok_or(ExtensionSettingsError::Declaration(
                "schema must be an object",
            ))?
            .insert("$defs".into(), definitions.clone());
    }
    let pointer = pointer(path);
    let default = declaration.defaults().pointer(&pointer).cloned();
    if secret && default.is_some() {
        return Err(ExtensionSettingsError::Declaration(
            "secret defaults are forbidden",
        ));
    }
    let title = text(&schema, "title")
        .map(str::to_owned)
        .unwrap_or_else(|| humanize(path.last().expect("a setting has a path")));
    let order = match schema.get("x-order") {
        None => 0,
        Some(value) => value
            .as_i64()
            .and_then(|number| i32::try_from(number).ok())
            .ok_or(ExtensionSettingsError::Declaration("invalid ordering"))?,
    };
    let ui: oxplow_config::settings::SettingUi = match schema.get("x-ui") {
        None => Default::default(),
        Some(ui) => serde_json::from_value(ui.clone()).map_err(|_| {
            ExtensionSettingsError::Declaration(
                "x-ui knows one hint, `editor: multiline` (a text area)",
            )
        })?,
    };
    let mask = match schema.get("x-mask") {
        None => SecretMask::default(),
        Some(_) if !secret => {
            return Err(ExtensionSettingsError::Declaration(
                "x-mask is for a secret (x-secret: true)",
            ))
        }
        Some(mask) => {
            let mask: SecretMask = serde_json::from_value(mask.clone()).map_err(|_| {
                ExtensionSettingsError::Declaration(
                    "x-mask is { prefix, suffix }: how many characters each end shows",
                )
            })?;
            mask.check().map_err(ExtensionSettingsError::Declaration)?;
            mask
        }
    };
    out.push(Binding {
        definition: SettingDefinition {
            key: format!(
                "{}.{}",
                namespace,
                path.iter()
                    .map(|segment| key_segment(segment))
                    .collect::<Vec<_>>()
                    .join(".")
            ),
            title,
            description: text(&schema, "description").unwrap_or_default().to_owned(),
            category: category.unwrap_or(namespace).to_owned(),
            schema: schema_with_defs,
            default,
            secret,
            order,
            ui,
            mask,
            owner: format!("{OWNER_PREFIX}{namespace}"),
        },
        path: path.clone(),
    });
    Ok(())
}

/// Does a schema below `schema` (through local `$ref`s) say `x-secret`?
fn holds_secret(root: &Value, schema: &Value, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    match schema {
        Value::Object(node) => node.iter().any(|(key, value)| {
            if key == "x-secret" {
                return value == &Value::Bool(true);
            }
            if key == "$ref" {
                return value
                    .as_str()
                    .and_then(|r| r.strip_prefix('#'))
                    .and_then(|r| root.pointer(r))
                    .is_some_and(|target| holds_secret(root, target, depth + 1));
            }
            holds_secret(root, value, depth + 1)
        }),
        Value::Array(items) => items.iter().any(|item| holds_secret(root, item, depth + 1)),
        _ => false,
    }
}

fn dereference(root: &Value, schema: &Value) -> Result<Value, ExtensionSettingsError> {
    let mut schema = schema.clone();
    for _ in 0..MAX_DEPTH {
        let Some(reference) = schema.get("$ref").and_then(Value::as_str) else {
            return Ok(schema);
        };
        let reference = reference
            .strip_prefix('#')
            .filter(|reference| reference.starts_with('/'))
            .ok_or(ExtensionSettingsError::Declaration(
                "only local schema references are supported",
            ))?;
        let referenced = root.pointer(reference).and_then(Value::as_object).ok_or(
            ExtensionSettingsError::Declaration("unresolved schema reference"),
        )?;
        let mut resolved = referenced.clone();
        for (key, value) in schema
            .as_object()
            .ok_or(ExtensionSettingsError::Declaration(
                "schema must be an object",
            ))?
        {
            if key != "$ref" {
                resolved.insert(key.clone(), value.clone());
            }
        }
        schema = Value::Object(resolved);
    }
    Err(ExtensionSettingsError::Declaration(
        "schema reference depth limit",
    ))
}

fn text<'a>(schema: &'a Value, key: &str) -> Option<&'a str> {
    schema.get(key).and_then(Value::as_str)
}

fn pointer(path: &[String]) -> String {
    path.iter()
        .map(|segment| format!("/{}", segment.replace('~', "~0").replace('/', "~1")))
        .collect()
}

fn flag(schema: &Value, key: &str) -> Result<bool, ExtensionSettingsError> {
    match schema.get(key) {
        None => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(ExtensionSettingsError::Declaration(
            "invalid boolean metadata",
        )),
    }
}

fn humanize(key: &str) -> String {
    let mut title = String::new();
    for (position, ch) in key.chars().enumerate() {
        if ch.is_uppercase() && position > 0 {
            title.push(' ');
        }
        if position == 0 {
            title.extend(ch.to_uppercase());
        } else {
            title.extend(ch.to_lowercase());
        }
    }
    title
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxplow_config::settings::{Level, SecretStore};
    use serde_json::json;
    use std::sync::{Arc, RwLock};

    struct NoSecrets;

    impl SecretStore for NoSecrets {
        fn get(&self, _: &str) -> Result<Option<String>, String> {
            panic!("a public projection must never read the keychain")
        }

        fn set(&self, _: &str, _: &str) -> Result<(), String> {
            panic!("these tests never store a secret")
        }

        fn delete(&self, _: &str) -> Result<(), String> {
            panic!("these tests never delete a secret")
        }
    }

    fn extension(schema: Value) -> Extension {
        let mut extension = super::super::extensions::empty_extension("example", "", "project");
        extension.enabled = true;
        extension.configuration = Some(ConfigurationFile {
            version: 1,
            schema,
            categories: Default::default(),
        });
        extension
    }

    fn projected(extension: &Extension, store: &SettingsStore, public: bool) -> Value {
        values_for(
            &extension.namespace,
            extension.configuration.as_ref().unwrap(),
            store,
            public,
        )
        .unwrap()
    }

    #[test]
    fn fixed_fields_are_independent_but_structured_values_remain_atomic() {
        let extension = extension(json!({"type":"object", "properties": {
            "tasks": {"type":"object", "additionalProperties":false,
                "x-category":"tasks.workflow", "properties": {
                    "workflow": {"type":"string", "enum":["off","agent_tracks"],
                        "title":"Task workflow", "description":"How tasks are tracked.",
                        "x-order":4, "default":"agent_tracks"},
                    "done": {"type":"string", "x-ui":{"editor":"multiline"}, "default":""}
                }},
            "ordered": {"type":"array", "items":{"type":"string"}, "default":[]},
            "servers": {"type":"object", "additionalProperties":{"type":"string"}, "default":{}},
            "point": {"type":"object", "x-atomic":true, "default":{"x":0,"y":0}, "properties": {
                "x":{"type":"number"},"y":{"type":"number"}
            }}
        }}));
        let definitions = definitions(&extension).unwrap();
        assert_eq!(definitions.len(), 5);
        let workflow = definitions
            .iter()
            .find(|setting| setting.key == "example.tasks.workflow")
            .unwrap();
        assert_eq!(workflow.title, "Task workflow");
        assert_eq!(workflow.category, "tasks.workflow");
        assert_eq!(workflow.default, Some(json!("agent_tracks")));
        assert_eq!(workflow.order, 4);
        assert_eq!(workflow.ui, Default::default());
        let done = definitions
            .iter()
            .find(|setting| setting.key == "example.tasks.done")
            .unwrap();
        assert_eq!(
            done.ui.editor,
            Some(oxplow_config::settings::SettingEditor::Multiline)
        );
        assert!(definitions
            .iter()
            .any(|setting| setting.key == "example.point"));
    }

    #[test]
    fn local_schema_references_keep_metadata_and_nested_defaults() {
        let extension = extension(
            json!({"type":"object", "$defs":{"choice":{"type":"string","enum":["a","b"]}},
                "properties":{"choice":{"$ref":"#/$defs/choice", "title":"Choose", "default":"b"}}}),
        );
        let definition = definitions(&extension).unwrap().remove(0);
        assert_eq!(definition.title, "Choose");
        assert_eq!(definition.schema["enum"], json!(["a", "b"]));
        assert_eq!(definition.default, Some(json!("b")));
    }

    /// A secret inside a dynamic object or an array would be stored as plain
    /// YAML with its setting, so it is refused at load.
    #[test]
    fn a_secret_inside_a_dynamic_or_array_setting_is_refused() {
        for nested in [
            json!({"type":"object","additionalProperties":{"type":"object","properties":{
                "token":{"type":"string","x-secret":true}}}}),
            json!({"type":"array","items":{"type":"string","x-secret":true}}),
            json!({"type":"object","x-atomic":true,"properties":{
                "token":{"type":"string","x-secret":true}}}),
        ] {
            let result = definitions(&extension(
                json!({"type":"object","properties":{"nested":nested.clone()}}),
            ));
            assert!(result.is_err(), "{nested}: {result:?}");
        }
        // A secret of its own beside them is fine.
        assert!(definitions(&extension(json!({"type":"object","properties":{
            "token":{"type":"string","x-secret":true},
            "hosts":{"type":"object","additionalProperties":{"type":"string"}}}})))
        .is_ok());
    }

    #[test]
    fn secrets_have_no_manifest_defaults() {
        let declaration = json!({"type":"object","properties":{
            "token":{"type":"string","x-secret":true}
        }});
        let extension = extension(declaration.clone());
        assert!(definitions(&extension).unwrap()[0].secret);
        let mut invalid = extension;
        invalid.configuration.as_mut().unwrap().schema["properties"]["token"]["default"] =
            json!("do not retain");
        assert!(definitions(&invalid).is_err());
    }

    /// `x-mask` says which ends of a secret an agent sees; it is refused on
    /// a setting that is not a secret, past eight characters an end, or
    /// incomplete. Left out, a secret shows its last four.
    #[test]
    fn a_secret_declares_its_mask() {
        let declared = |token: Value| {
            definitions(&extension(
                json!({"type":"object","properties":{"token":token}}),
            ))
        };
        let masked =
            declared(json!({"type":"string","x-secret":true,"x-mask":{"prefix":8,"suffix":4}}))
                .unwrap();
        assert_eq!(
            masked[0].mask,
            SecretMask {
                prefix: 8,
                suffix: 4
            }
        );
        assert_eq!(
            declared(json!({"type":"string","x-secret":true})).unwrap()[0].mask,
            SecretMask::default()
        );
        for refused in [
            json!({"type":"string","x-mask":{"prefix":8,"suffix":4}}),
            json!({"type":"string","x-secret":true,"x-mask":{"prefix":9,"suffix":0}}),
            json!({"type":"string","x-secret":true,"x-mask":{"prefix":8}}),
            json!({"type":"string","x-secret":true,"x-mask":"suffix"}),
        ] {
            assert!(
                declared(refused.clone()).is_err(),
                "{refused} must be refused"
            );
        }
    }

    #[test]
    fn unusual_property_names_have_distinct_canonical_keys_and_original_pointers() {
        let extension = extension(json!({"type":"object","properties": {
            "api/url":{"type":"string","default":"old"}, "my key":{"type":"integer","default":1},
            "a.b":{"type":"string","default":"flat"},
            "a":{"type":"object","properties":{"b":{"type":"string","default":"nested"}}},
            "__hex_612e62":{"type":"string","default":"literal"}
        }}));
        let project = tempfile::tempdir().unwrap();
        let global = tempfile::tempdir().unwrap();
        let mut registry = SettingsRegistry::default();
        replace_extensions(&mut registry, std::slice::from_ref(&extension)).unwrap();
        let store = SettingsStore::new(
            oxplow_config::layout::Layout::in_checkout(project.path()),
            global.path().into(),
            Arc::new(RwLock::new(registry)),
            Arc::new(NoSecrets),
        );
        store
            .set(
                "example.__hex_6170692f75726c",
                json!("new"),
                oxplow_config::settings::Level::Project,
            )
            .unwrap();
        store
            .set(
                "example.__hex_6d79206b6579",
                json!(9),
                oxplow_config::settings::Level::Local,
            )
            .unwrap();
        let values = projected(&extension, &store, false);
        assert_eq!(values["api/url"], "new");
        assert_eq!(values["my key"], 9);
        assert_eq!(values["a.b"], "flat");
        assert_eq!(values["a"]["b"], "nested");
        assert_eq!(values["__hex_612e62"], "literal");
    }

    #[test]
    fn pointer_projection_escapes_names_without_splitting_stored_keys() {
        let extension =
            extension(json!({"type":"object","properties":{"a/b":{"type":"integer","default":3}}}));
        let bindings = bindings_for(
            &extension.namespace,
            extension.configuration.as_ref().unwrap(),
        )
        .unwrap();
        assert_eq!(bindings[0].definition.default, Some(json!(3)));
        let mut projected = json!({});
        insert(&mut projected, &bindings[0].path, json!(5)).unwrap();
        assert_eq!(projected, json!({"a/b":5}));
    }

    #[test]
    fn public_projection_never_reads_secret_settings() {
        let extension = extension(json!({"type":"object","properties":{
            "token":{"type":"string","x-secret":true},
            "enabled":{"type":"boolean","default":true}
        }}));
        let mut registry = SettingsRegistry::default();
        replace_extensions(&mut registry, std::slice::from_ref(&extension)).unwrap();
        let project = tempfile::tempdir().unwrap();
        let global = tempfile::tempdir().unwrap();
        let store = SettingsStore::new(
            oxplow_config::layout::Layout::in_checkout(project.path()),
            global.path().into(),
            Arc::new(RwLock::new(registry)),
            Arc::new(NoSecrets),
        );
        assert_eq!(projected(&extension, &store, true), json!({"enabled":true}));
    }

    #[test]
    fn projections_keep_atomic_objects() {
        let extension = extension(
            json!({"type":"object","additionalProperties":false,"properties":{
                "tasks":{"type":"object","additionalProperties":false,"properties":{
                    "enabled":{"type":"boolean","default":true},"limit":{"type":"integer","default":5}
                }},
                "headers":{"type":"object","additionalProperties":{"type":"string"},
                    "default":{"first":"a","second":"b"}}
            }}),
        );
        let mut registry = SettingsRegistry::default();
        replace_extensions(&mut registry, std::slice::from_ref(&extension)).unwrap();
        let project = tempfile::tempdir().unwrap();
        let global = tempfile::tempdir().unwrap();
        let store = SettingsStore::new(
            oxplow_config::layout::Layout::in_checkout(project.path()),
            global.path().into(),
            Arc::new(RwLock::new(registry)),
            Arc::new(NoSecrets),
        );
        store
            .set("example.tasks.limit", json!(9), Level::Global)
            .unwrap();
        store
            .set("example.headers", json!({"local":"only"}), Level::Local)
            .unwrap();
        assert_eq!(
            projected(&extension, &store, false),
            json!({
                "tasks":{"enabled":true,"limit":9},"headers":{"local":"only"}
            })
        );
    }

    #[test]
    fn an_annotation_oxplow_does_not_know_is_refused() {
        let extension = extension(json!({"type":"object","properties":{
            "limit":{"type":"integer","default":3,"x-restart-required":true}
        }}));
        let error = definitions(&extension).unwrap_err().to_string();
        assert!(error.contains("x-restart-required"), "{error}");
    }

    #[test]
    fn an_extensions_categories_are_registered_as_its_own() {
        let mut extension = extension(json!({"type":"object","properties":{
            "note":{"type":"string","x-category":"notes"}
        }}));
        extension.configuration.as_mut().unwrap().categories = BTreeMap::from([(
            "notes".to_owned(),
            crate::extension::extensions::config_schema::CategoryDeclaration {
                title: "Notes".into(),
                description: "What notes keep.".into(),
                order: 15,
            },
        )]);
        let mut registry = SettingsRegistry::default();
        replace_extensions(&mut registry, std::slice::from_ref(&extension)).unwrap();
        let notes = registry.category("notes");
        assert_eq!((notes.title.as_str(), notes.order), ("Notes", 15));
        assert_eq!(notes.owner, "extension/example");
        replace_extensions(&mut registry, &[]).unwrap();
        assert_eq!(registry.category("notes").title, "Notes");
        assert!(registry.categories().next().is_none());
    }

    #[test]
    fn shared_namespace_registration_deduplicates_without_dropping_core() {
        let extension = extension(
            json!({"type":"object","properties":{"enabled":{"type":"boolean","default":true}}}),
        );
        let mut sibling = extension.clone();
        sibling.name = "sibling".into();
        let mut registry = SettingsRegistry::default();
        let mut core = definitions(&extension).unwrap().remove(0);
        core.key = "oxplow.enabled".into();
        core.owner = "core".into();
        registry.register_many([core.clone()]).unwrap();
        replace_extensions(&mut registry, &[extension, sibling]).unwrap();
        assert_eq!(registry.definitions().count(), 2);
        replace_extensions(&mut registry, &[]).unwrap();
        assert_eq!(registry.definitions().count(), 1);
        assert_eq!(registry.get("oxplow.enabled"), Some(&core));
    }
}
