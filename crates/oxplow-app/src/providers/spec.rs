//! The `providers:` kind of `extension.yaml`: a program that implements a capability over the
//! provider protocol.
//!
//! ```yaml
//! providers:
//!   - id: fake                     # the ref segment and command namespace
//!     capability: snapshots
//!     entry: bin/provider          # a program in the extension folder
//!     args: [--stdio]
//!     env: [TRACKER_URL]           # host variables passed through
//!     credentials: [API_TOKEN]     # secret settings of this extension, as env
//!     network: [api.example.com]   # hosts it may reach
//!     declarations: provider.json  # the InitializeResult, checked in
//! ```
//!
//! The declarations file is what a person approves (with the program):
//! the live `initialize` must equal it.

use oxplow_provider_protocol::model::InitializeResult;
use serde::{Deserialize, Serialize};

use oxplow_domain::capability::{self, ProviderContract};

/// The capabilities a provider may implement: the ones core gives a
/// contract (`oxplow_domain::capability::ProviderContract`).
pub fn capabilities() -> impl Iterator<Item = &'static str> {
    capability::CAPABILITIES
        .iter()
        .filter(|c| c.provider.is_some())
        .map(|c| c.id)
}

/// The contract of the capability a spec names; the loader refused any
/// other, so a loaded spec always has one.
pub fn contract_of(spec: &ProviderSpec) -> &'static ProviderContract {
    capability::contract(&spec.capability)
        .unwrap_or_else(|| panic!("`{}` was loaded without a contract", spec.capability))
}

/// One declared provider.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderSpec {
    /// The provider's id: its program's approval (`<extension>/<id>`) and
    /// the id of its default instance — an instance's id is its refs'
    /// segment (`oxplow:oxplow/task?id=…&provider=<id>`) and its commands' namespace
    /// (`<id>.estimate`).
    pub id: String,
    pub capability: String,
    /// The program, relative to the extension folder.
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    /// Host environment variables passed through by name.
    #[serde(default)]
    pub env: Vec<String>,
    /// Secrets it gets as environment variables: each the name of an
    /// `x-secret` property of this extension's `configuration:` (a value the
    /// person pastes, for one instance or for all of them) or
    /// `{ name, oauth }` (one they sign in for; the variable holds the
    /// access token).
    #[serde(default)]
    pub credentials: Vec<CredentialDecl>,
    /// Hosts it may reach (enforced where the OS can).
    #[serde(default)]
    pub network: Vec<String>,
    /// The checked-in `InitializeResult` (JSON), relative to the folder.
    pub declarations: String,
    /// The scopes it calls over the protocol (`host/call`,
    /// `sql.read` or `state.read`): part of what its approval covers, and the only ones it
    /// may call.
    #[serde(default)]
    pub needs: Vec<String>,
}

/// How a credential is obtained by signing in: OAuth 2.1's
/// authorization-code flow with PKCE, run by oxplow — the provider only
/// ever sees the access token.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct OAuthDecl {
    /// Where the person signs in.
    pub authorize_url: String,
    /// Where a code, or a refresh token, is exchanged for an access token.
    pub token_url: String,
    pub client_id: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    /// The **name** of another (static) credential of this provider that
    /// holds the client secret, for a service that requires one.
    #[serde(default)]
    pub client_secret: Option<String>,
    /// The loopback port the redirect comes back on, for a service that
    /// wants one registered; any free port otherwise.
    #[serde(default)]
    pub redirect_port: Option<u16>,
    /// How the client secret is sent with a token request: `basic` (an
    /// `Authorization` header, RFC 6749 §2.3.1 — what every service must
    /// take; the default) or `post` (in the form, for a service that wants
    /// that).
    #[serde(default)]
    pub client_auth: ClientAuth,
}

/// How a client authenticates to a token endpoint.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    specta::Type,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ClientAuth {
    #[default]
    Basic,
    Post,
}

/// One credential a provider declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
pub struct CredentialDecl {
    /// Its name: the environment variable the provider reads it from, and
    /// the secret setting it is (a signed-in one is no setting).
    pub name: String,
    /// Obtained by signing in rather than pasted (P9.B3).
    pub oauth: Option<OAuthDecl>,
}

impl CredentialDecl {
    /// What a person approves, and what the approval's hash covers: the
    /// name, and for a signed-in one where it signs in, where its tokens
    /// come from, as which client and for what — so changing any of them
    /// asks again.
    pub fn grant(&self) -> String {
        let Some(oauth) = &self.oauth else {
            return self.name.clone();
        };
        let mut parts = vec![
            format!("signs in at {}", oauth.authorize_url),
            format!("tokens from {}", oauth.token_url),
            format!("client {}", oauth.client_id),
        ];
        if !oauth.scopes.is_empty() {
            parts.push(format!("scopes {}", oauth.scopes.join(", ")));
        }
        if let Some(secret) = &oauth.client_secret {
            parts.push(match oauth.client_auth {
                ClientAuth::Basic => format!("client secret {secret}"),
                ClientAuth::Post => format!("client secret {secret}, sent in the form"),
            });
        }
        if let Some(port) = oauth.redirect_port {
            parts.push(format!("redirect port {port}"));
        }
        format!("{} ({})", self.name, parts.join("; "))
    }
}

/// A credential written out: `{ name, oauth? }`.
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct CredentialFile {
    /// The environment variable the provider reads it from.
    name: String,
    /// Obtained by signing in rather than pasted.
    #[serde(default)]
    oauth: Option<OAuthDecl>,
}

/// In the manifest a credential is a bare name or `{ name, oauth? }`.
impl<'de> Deserialize<'de> for CredentialDecl {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Either;
        impl<'de> serde::de::Visitor<'de> for Either {
            type Value = CredentialDecl;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a credential's name, or `{ name, oauth }`")
            }
            fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<CredentialDecl, E> {
                Ok(CredentialDecl {
                    name: name.to_string(),
                    oauth: None,
                })
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<CredentialDecl, A::Error> {
                let full =
                    CredentialFile::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
                Ok(CredentialDecl {
                    name: full.name,
                    oauth: full.oauth,
                })
            }
        }
        deserializer.deserialize_any(Either)
    }
}

/// The two shapes [`CredentialDecl`]'s `Deserialize` reads.
impl schemars::JsonSchema for CredentialDecl {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "CredentialDecl".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "description": "The name of an `x-secret` property of this extension's `configuration:` (a value the person pastes), or `{ name, oauth }` (one they sign in for).",
            "anyOf": [
                { "type": "string" },
                generator.subschema_for::<CredentialFile>(),
            ],
        })
    }
}

/// What's wrong with how `spec` declares its credentials: a name twice,
/// an OAuth endpoint that isn't https (plain http only on loopback), or a
/// `client_secret` that doesn't name a static credential of its own.
fn credentials_problem(spec: &ProviderSpec) -> Option<String> {
    let id = &spec.id;
    for (i, c) in spec.credentials.iter().enumerate() {
        if spec.credentials[..i].iter().any(|o| o.name == c.name) {
            return Some(format!(
                "provider `{id}`: credential `{}` is declared twice",
                c.name
            ));
        }
        let Some(oauth) = &c.oauth else { continue };
        for (key, value) in [
            ("authorize_url", &oauth.authorize_url),
            ("token_url", &oauth.token_url),
        ] {
            if secure_url(value).is_none() {
                return Some(format!(
                    "provider `{id}`: credential `{}`'s `{key}` must be https (http only on \
                     loopback): `{value}`",
                    c.name
                ));
            }
        }
        if let Some(secret) = &oauth.client_secret {
            let is_static = spec
                .credentials
                .iter()
                .any(|o| o.name == *secret && o.oauth.is_none());
            if !is_static {
                return Some(format!(
                    "provider `{id}`: credential `{}`'s `client_secret: {secret}` must name \
                     another credential of this provider whose value is pasted, not signed in for",
                    c.name
                ));
            }
        }
    }
    None
}

/// `value` as a URL a secret may be sent to: https, or plain http on
/// loopback (what a local service speaks).
fn secure_url(value: &str) -> Option<url::Url> {
    let url = url::Url::parse(value).ok()?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    (url.scheme() == "https" || (url.scheme() == "http" && loopback)).then_some(url)
}

/// An instance's name: `<namespace>/<instance id>` — its config key, its
/// health's key, what Settings → Integrations lists. Named in its
/// extension's namespace, so it keeps its config and health when the
/// provider moves to a sibling there.
pub fn instance_name(namespace: &str, id: &str) -> String {
    format!("{namespace}/{id}")
}

impl ProviderSpec {
    /// Its credentials' names.
    pub fn credential_names(&self) -> Vec<String> {
        self.credentials.iter().map(|c| c.name.clone()).collect()
    }

    /// The credentials whose value is pasted: each a secret setting of the
    /// extension, by name.
    pub fn pasted_credentials(&self) -> impl Iterator<Item = &str> {
        self.credentials
            .iter()
            .filter(|c| c.oauth.is_none())
            .map(|c| c.name.as_str())
    }

    /// Its credentials as an approval lists them ([`CredentialDecl::grant`]).
    pub fn credential_grants(&self) -> Vec<String> {
        self.credentials.iter().map(|c| c.grant()).collect()
    }

    /// Whether `name` is a client secret: a credential a signed-in one's
    /// token requests carry. It is the host's to use, never the
    /// provider's process's.
    pub fn is_client_secret(&self, name: &str) -> bool {
        self.credentials
            .iter()
            .filter_map(|c| c.oauth.as_ref())
            .any(|o| o.client_secret.as_deref() == Some(name))
    }

    /// Its program's approval key: `provider:<namespace>/<id>` — one
    /// approval however many instances run it (consent is about the code;
    /// instances differ in config and credential values, which it never
    /// covered).
    pub fn approval_name(&self, namespace: &str) -> String {
        format!("{namespace}/{}", self.id)
    }

    /// The program it runs, relative to the folder, and its arguments:
    /// its `entry` and `args` — what its approval names.
    pub fn program(&self) -> (String, Vec<String>) {
        (self.entry.clone().unwrap_or_default(), self.args.clone())
    }
}

/// A provider as declared: its spec and its checked-in declarations (`None`
/// when they can't be read).
#[derive(Debug, Clone, PartialEq)]
pub struct DeclaredProvider {
    pub spec: ProviderSpec,
    pub declarations: Option<InitializeResult>,
}

impl DeclaredProvider {
    /// `spec` as the files `read` reads declare it.
    pub fn read(spec: &ProviderSpec, read: &dyn Fn(&str) -> Option<String>) -> DeclaredProvider {
        DeclaredProvider {
            spec: spec.clone(),
            declarations: read_declarations(spec, read).ok(),
        }
    }
}

/// What's wrong with `spec`'s `needs`: the scopes its `host/call`s
/// reach, which are a script's ([`crate::scope_calls::check_callable`]).
fn needs_problem(spec: &ProviderSpec) -> Option<String> {
    spec.needs.iter().find_map(|need| {
        crate::scope_calls::check_callable(need)
            .err()
            .map(|e| format!("provider `{}`: {e}", spec.id))
    })
}

/// What's wrong with how `spec` names what runs: an `entry` inside the
/// folder, and args that stay inside it.
fn program_problem(spec: &ProviderSpec) -> Option<String> {
    let id = &spec.id;
    let Some(entry) = &spec.entry else {
        return Some(format!(
            "provider `{id}`: name an `entry` (the program it runs)"
        ));
    };
    if !inside(entry) {
        return Some(format!(
            "provider `{id}`: entry `{entry}` must be a path inside the extension folder"
        ));
    }
    spec.args.iter().find(|a| !arg_inside(a)).map(|bad| {
        format!(
            "provider `{id}`: arg `{bad}` names a path outside the extension folder (or its \
             manifest or pages); a provider runs only what its approval covers"
        )
    })
}

/// A path inside the extension folder that the approval's tree hash
/// covers: an extension-relative path, not the manifest, not under
/// `pages/`.
fn inside(path: &str) -> bool {
    oxplow_domain::extension_path::is_extension_relative(path)
        && path != "extension.yaml"
        && !std::path::Path::new(path).starts_with("pages")
}

/// An arg that names a path (it has a `/`, or is `.`/`..`; a flag's
/// `=value` counts) must stay inside the extension folder, since the
/// approval hashes that folder.
fn arg_inside(arg: &str) -> bool {
    let value = match arg.strip_prefix('-') {
        Some(flag) => match flag.split_once('=') {
            Some((_, v)) => v,
            None => return true,
        },
        None => arg,
    };
    let names_path = value.contains('/') || value == "." || value == "..";
    !names_path || inside(value)
}

/// Read and check the declarations a spec points at.
pub fn read_declarations(
    spec: &ProviderSpec,
    read: &dyn Fn(&str) -> Option<String>,
) -> Result<InitializeResult, String> {
    let text = read(&spec.declarations).ok_or_else(|| {
        format!(
            "provider `{}`: declarations `{}` doesn't exist in the extension",
            spec.id, spec.declarations
        )
    })?;
    let declared: InitializeResult = serde_json::from_str(&text).map_err(|e| {
        format!(
            "provider `{}`: `{}` isn't an initialize result: {e}",
            spec.id, spec.declarations
        )
    })?;
    check_declarations(spec, &declared)?;
    Ok(declared)
}

fn check_harness_settings(data: &oxplow_domain::agent::harness::HarnessData) -> Result<(), String> {
    let mut registry = oxplow_config::settings::SettingsRegistry::default();
    for setting in &data.settings {
        if setting.key == "enabled" {
            return Err("agent setting `enabled` is reserved for the host's feature switch".into());
        }
        registry
            .register(oxplow_config::settings::SettingDefinition {
                key: format!(
                    "provider.{}",
                    oxplow_config::settings::key_segment(&setting.key)
                ),
                title: setting.title.clone(),
                description: setting.hint.clone(),
                category: "agents".into(),
                schema: setting.schema.clone(),
                default: None,
                secret: false,
                order: 0,
                ui: Default::default(),
                mask: Default::default(),
                owner: "core".into(),
            })
            .map_err(|_| {
                "agent settings must have unique keys and valid offline schemas".to_string()
            })?;
    }
    Ok(())
}

/// What the host needs from a provider's declarations: the protocol
/// version, the capability the spec names, and the commands that
/// capability calls, each a valid `<id>.<name>` command.
pub fn check_declarations(spec: &ProviderSpec, declared: &InitializeResult) -> Result<(), String> {
    use oxplow_provider_protocol::model::PROTOCOL_VERSION;
    let id = &spec.id;
    if declared.protocol_version != PROTOCOL_VERSION {
        return Err(format!(
            "provider `{id}` speaks protocol {}, this oxplow speaks {PROTOCOL_VERSION}",
            declared.protocol_version
        ));
    }
    let Some(capability) = declared
        .capabilities
        .iter()
        .find(|c| c.capability == spec.capability)
    else {
        return Err(format!(
            "provider `{id}` doesn't declare the `{}` capability its manifest names",
            spec.capability
        ));
    };
    let Some(contract) = capability::contract(&spec.capability) else {
        return Err(format!(
            "provider `{id}`: `{}` isn't a capability a provider can implement",
            spec.capability
        ));
    };
    // Its capability's own events only — no other core type
    // (`contribution.enabled` would clear another contribution's disable),
    // and no types of its own yet.
    let allowed = contract.events;
    if let Some(t) = declared
        .event_types
        .iter()
        .find(|t| !allowed.contains(&(t.event_type.as_str(), t.v)))
    {
        return Err(format!(
            "provider `{id}` declares `{}@{}`, but a {} provider may emit only {}",
            t.event_type,
            t.v,
            spec.capability,
            allowed
                .iter()
                .map(|(t, v)| format!("`{t}@{v}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    for command in &declared.commands {
        // An operation name is one segment of a command id (`estimate`).
        if !crate::extension::extension_commands::valid_op(&command.name) {
            return Err(format!(
                "provider `{id}` command `{}`: an operation is lowercase letters, digits and \
                 underscores, starting with a letter",
                command.name
            ));
        }
        crate::providers::host::confirm_of(&command.confirm)
            .and(crate::providers::host::access_of(&command.access))
            .map_err(|e| format!("provider `{id}` command `{}`: {e}", command.name))?;
    }
    // Its features are the capability's, each on or off.
    let known = capability::spec(&spec.capability)
        .map(|c| c.features)
        .unwrap_or_default();
    match &capability.features {
        serde_json::Value::Null => {}
        serde_json::Value::Object(features) => {
            if let Some((name, _)) = features
                .iter()
                .find(|(name, on)| !known.contains(&name.as_str()) || !on.is_boolean())
            {
                return Err(format!(
                    "provider `{id}`: {} features: `{name}` isn't one of its features ({}), \
                     each true or false",
                    spec.capability,
                    known.join(", ")
                ));
            }
        }
        _ => {
            return Err(format!(
                "provider `{id}`: {} features are an object of flags",
                spec.capability
            ))
        }
    }
    // What it declares of itself beyond its features: the contract's
    // shape, or nothing.
    match (contract.data, &capability.data) {
        (_, serde_json::Value::Null) => {}
        (Some(schema), data) => {
            capability::check_against(schema, data, &format!("{} data", spec.capability))
                .map_err(|e| format!("provider `{id}`: {e}"))?;
        }
        (None, _) => {
            return Err(format!(
                "provider `{id}`: a {} provider declares no `data`",
                spec.capability
            ))
        }
    }
    if spec.capability == "agent_harness" {
        let data: oxplow_domain::agent::harness::HarnessData =
            serde_json::from_value(capability.data.clone()).unwrap_or_default();
        check_harness_settings(&data)?;
    }
    for name in contract.required(&capability.features) {
        if !declared.commands.iter().any(|c| c.name == name) {
            return Err(format!(
                "provider `{id}` implements {} but declares no `{name}` verb",
                spec.capability
            ));
        }
    }
    // Core's call of a verb — `task.<verb>`, a dispatcher — is what a
    // person confirms and what is gated: a verb
    // records and never asks on its own.
    for command in declared
        .commands
        .iter()
        .filter(|c| contract.verb(&c.name).is_some())
    {
        if command.confirm != "never" || command.access != "record" {
            return Err(format!(
                "provider `{id}` verb `{}`: a {} verb is `confirm: never` and `access: record` \
                 (core's call of it is what a person confirms)",
                command.name, spec.capability
            ));
        }
    }
    Ok(())
}

/// Parse an extension's `providers:` block. Valid specs, and a message
/// for each invalid one. `read` reads a file inside the extension folder.
pub fn parse_providers(
    value: &serde_yaml::Value,
    read: &dyn Fn(&str) -> Option<String>,
) -> (Vec<ProviderSpec>, Vec<String>) {
    let mut specs: Vec<ProviderSpec> = Vec::new();
    let mut errors = Vec::new();
    let Some(items) = value.as_sequence() else {
        return (specs, vec!["`providers` must be a list".into()]);
    };
    for item in items {
        let spec: ProviderSpec = match serde_yaml::from_value(item.clone()) {
            Ok(s) => s,
            Err(e) => {
                errors.push(format!("provider: {e}"));
                continue;
            }
        };
        let id = spec.id.clone();
        let problem = if let Some(why) = oxplow_domain::capability::instance_id_problem(&id) {
            Some(format!("provider id {why}"))
        } else if specs.iter().any(|s| s.id == id) {
            Some(format!("provider id `{id}` is declared twice"))
        } else if capability::contract(&spec.capability).is_none() {
            Some(format!(
                "provider `{id}`: capability `{}` isn't one a provider can implement ({})",
                spec.capability,
                capabilities().collect::<Vec<_>>().join(", ")
            ))
        } else if let Some(problem) = program_problem(&spec) {
            Some(problem)
        } else if let Some(problem) = credentials_problem(&spec) {
            Some(problem)
        } else if let Some(problem) = needs_problem(&spec) {
            Some(problem)
        } else if !inside(&spec.declarations) {
            Some(format!(
                "provider `{id}`: declarations `{}` must be a file inside the extension folder",
                spec.declarations
            ))
        } else if let Some(bad) = spec
            .network
            .iter()
            .find(|h| !crate::net_sandbox::valid_host_pattern(h))
        {
            Some(format!("provider `{id}`: `{bad}` isn't a host pattern"))
        } else {
            read_declarations(&spec, read).err()
        };
        match problem {
            Some(p) => errors.push(p),
            None => specs.push(spec),
        }
    }
    (specs, errors)
}

#[cfg(test)]
mod settings_tests {
    use super::*;
    #[test]
    fn harness_properties_are_encoded_and_invalid_schemas_are_refused_before_registration() {
        let data = |schema| {
            serde_json::from_value::<oxplow_domain::agent::harness::HarnessData>(serde_json::json!({"settings":[{"key":"api/url", "title":"Endpoint", "schema":schema}]})).unwrap()
        };
        assert!(check_harness_settings(&data(serde_json::json!({"type":"string"}))).is_ok());
        assert!(check_harness_settings(&data(serde_json::json!({"type":"invented"}))).is_err());
        let duplicate = serde_json::from_value(serde_json::json!({"settings":[{"key":"model","title":"Model"},{"key":"model","title":"Model again"}]})).unwrap();
        assert!(check_harness_settings(&duplicate).is_err());
    }

    /// The skill that teaches an agent to write a provider names the
    /// capabilities one may implement, and describes no other.
    #[test]
    fn the_extension_skill_teaches_the_capabilities_there_are() {
        let text = include_str!(
            "../../../oxplow-agent-text/assets/skills/oxplow-extension/references/scaffolding.md"
        );
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let choices = text
            .split_once("`--capability <cap>` picks what it implements: ")
            .and_then(|(_, rest)| rest.split_once(" (a harness"))
            .expect("the list of capabilities")
            .0;
        let quoted = |s: &str| {
            s.split('`')
                .skip(1)
                .step_by(2)
                .map(str::to_string)
                .collect()
        };
        let mut named: std::collections::BTreeSet<String> = quoted(choices);
        for at in text.match_indices("` provider answers ").map(|(at, _)| at) {
            named.extend(text[..at].rsplit('`').next().map(str::to_string));
        }
        let there_are: std::collections::BTreeSet<String> =
            capabilities().map(str::to_string).collect();
        assert_eq!(named, there_are);
    }
}
