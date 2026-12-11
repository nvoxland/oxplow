//! The one-time move of what oxplow 0.10 and older kept as one keychain item
//! each into the home's encrypted store. An item goes only once its value is
//! read back from there; one that can't be moved stays for the next start.
//! To go, with its two callers and `oxplow_ai::secrets::OldKeychain`, once a
//! release has had it.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use oxplow_ai::secrets::{OldKeychain, OldSecrets, SecretStore};
use oxplow_config::settings::{key_segment, read_layer, secret_name, Level};
use sha2::{Digest, Sha256};

/// Move the home's settings and sign-ins, then let what lacked them start.
/// In the background: the keychain may wait for the person's answer.
pub fn of_the_home(svc: &Arc<crate::Services>) {
    let svc = svc.clone();
    tokio::spawn(async move {
        let (home, secrets) = (svc.global_config_dir.clone(), svc.secrets.clone());
        let move_them = move || move_home(&home, &OldKeychain, &*secrets);
        if let Err(error) = tokio::task::spawn_blocking(move_them).await {
            tracing::warn!(%error, "moving secrets out of the keychain stopped");
        }
        // Also when none was left: another project's daemon moves this one's
        // too, perhaps after this one's providers looked for theirs.
        svc.events.emit(crate::events::OxplowEvent::ConfigChanged);
        svc.providers.reconcile().await;
    });
}

/// Move the tokens of the hosts at `origins`, whose names stay as they are.
/// The app's own: the daemon reads none.
pub fn of_hosts(origins: Vec<String>, secrets: Arc<dyn SecretStore>) {
    if origins.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        move_all(&OldKeychain, &*secrets, |name| {
            let origin = name.strip_prefix("oxplow-host:")?;
            origins
                .iter()
                .any(|o| o == origin)
                .then(|| name.to_string())
        })
    });
}

fn move_home(home: &Path, old: &dyn OldSecrets, new: &dyn SecretStore) -> usize {
    let names = Names::of(home);
    move_all(old, new, |name| names.new_name(name))
}

/// Move each item `new_name` names; how many went.
fn move_all(
    old: &dyn OldSecrets,
    new: &dyn SecretStore,
    new_name: impl Fn(&str) -> Option<String>,
) -> usize {
    let names = match old.names() {
        Ok(names) => names,
        // A machine without a keychain has nothing to move.
        Err(error) => {
            tracing::info!(%error, "no keychain to move older secrets from");
            return 0;
        }
    };
    let mut moved = 0;
    for name in names {
        let Some(to) = new_name(&name) else { continue };
        match move_one(old, new, &name, &to) {
            Ok(()) => moved += 1,
            Err(error) => {
                tracing::warn!(%error, "a secret stays in the keychain until the next start");
            }
        }
    }
    moved
}

fn move_one(
    old: &dyn OldSecrets,
    new: &dyn SecretStore,
    from: &str,
    to: &str,
) -> Result<(), oxplow_ai::secrets::SecretError> {
    // One already there was set since: it is the newer.
    if !new.exists(to)? {
        let Some(value) = old.get(from)? else {
            return Ok(());
        };
        // The keychain may have waited for the person, who may have set one
        // meanwhile: that one stays.
        new.set_new(to, &value)?;
        if new.get(to)?.is_none() {
            return Err(oxplow_ai::secrets::SecretError::Damaged);
        }
    }
    old.delete(from)
}

/// What tells which old item is this home's, and its name now.
struct Names {
    home: String,
    /// Each checkout's path, as the old names had it, with its project.
    projects: BTreeMap<String, String>,
    /// The person's provider instances, whose sign-ins named no home.
    instances: Vec<String>,
}

impl Names {
    fn of(home: &Path) -> Self {
        let projects = oxplow_config::local_state::list(home).unwrap_or_default();
        let layout = oxplow_config::layout::Layout::new(home, home);
        let global = read_layer(&layout, home, Level::Global).unwrap_or_default();
        Self {
            home: home
                .canonicalize()
                .unwrap_or_else(|_| home.to_path_buf())
                .to_string_lossy()
                .into_owned(),
            projects: projects
                .into_iter()
                .map(|state| (state.checkout.to_string_lossy().into_owned(), state.id))
                .collect(),
            instances: global
                .get("oxplow.extensionInstances")
                .and_then(|v| v.as_object())
                .map(|v| v.keys().cloned().collect())
                .unwrap_or_default(),
        }
    }

    fn new_name(&self, old: &str) -> Option<String> {
        if let Some(identity) = old.strip_prefix("settings:v1:") {
            type Identity = (String, Level, Option<String>, String);
            let (home, level, project, key): Identity = serde_json::from_str(identity).ok()?;
            if home != self.home {
                return None;
            }
            let project = match &project {
                Some(path) => Some(self.projects.get(path)?.as_str()),
                None => None,
            };
            return Some(secret_name(level, project, &declared_key(&key)));
        }
        let rest = old.strip_prefix("instance:")?;
        let (scope, credential) = rest.split_once(':')?;
        if scope == "global" {
            let instance = credential.split_once(':')?.0;
            return self
                .instances
                .iter()
                .any(|i| i == instance)
                .then(|| old.to_string());
        }
        let (_, id) = self
            .projects
            .iter()
            .find(|(path, _)| hex::encode(Sha256::digest(path.as_bytes()))[..16] == *scope)?;
        Some(format!("instance:{id}:{credential}"))
    }
}

/// A collector's credential was a setting oxplow made up,
/// `<namespace>.credentials.<hex of its name>`; it is now the one its
/// extension declares by that name.
fn declared_key(old: &str) -> String {
    let declared = || {
        let (namespace, name) = old.split_once(".credentials.")?;
        let name = String::from_utf8(hex::decode(name).ok()?).ok()?;
        Some(format!("{namespace}.{}", key_segment(&name)))
    };
    declared().unwrap_or_else(|| old.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxplow_ai::secrets::{MemorySecrets, SecretError};

    /// A keychain in memory; `stuck` items can't be read.
    #[derive(Default)]
    struct Old {
        items: MemorySecrets,
        names: Vec<String>,
        stuck: Option<String>,
    }

    impl Old {
        fn with(items: &[(&str, &str)]) -> Self {
            let old = Self {
                names: items.iter().map(|(name, _)| name.to_string()).collect(),
                ..Self::default()
            };
            for (name, value) in items {
                old.items.set(name, value).unwrap();
            }
            old
        }
        fn left(&self) -> Vec<&str> {
            self.names
                .iter()
                .filter(|name| self.items.exists(name).unwrap())
                .map(String::as_str)
                .collect()
        }
    }

    impl OldSecrets for Old {
        fn names(&self) -> Result<Vec<String>, SecretError> {
            Ok(self.left().into_iter().map(str::to_string).collect())
        }
        fn get(&self, name: &str) -> Result<Option<String>, SecretError> {
            if self.stuck.as_deref() == Some(name) {
                return Err(SecretError::Storage("denied".into()));
            }
            self.items.get(name)
        }
        fn delete(&self, name: &str) -> Result<(), SecretError> {
            self.items.delete(name)
        }
    }

    /// Every name 0.10 gave a secret of this home is found under its name
    /// now, and another home's stays.
    #[test]
    fn each_old_item_of_the_home_moves_to_its_new_name() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (home, checkout) = (root.join("home"), root.join("app"));
        for d in [&home, &checkout] {
            std::fs::create_dir_all(d).unwrap();
        }
        let id = oxplow_config::local_state::resolve(&home, &checkout)
            .unwrap()
            .id;
        std::fs::write(
            home.join("global.yaml"),
            "oxplow.extensionInstances:\n  tracker/shared: { enabled: true }\n",
        )
        .unwrap();
        let (h, c) = (home.to_str().unwrap(), checkout.to_str().unwrap());
        let hash = &hex::encode(Sha256::digest(c.as_bytes()))[..16];
        let token = hex::encode("TOKEN");
        let setting = |home: &str, level: &str, project: &str, key: &str| {
            format!(r#"settings:v1:["{home}","{level}",{project},"{key}"]"#)
        };
        let ours = [
            (
                setting(h, "global", "null", "oxplow.ai.anthropic.apiKey"),
                secret_name(Level::Global, None, "oxplow.ai.anthropic.apiKey"),
            ),
            (
                setting(
                    h,
                    "local",
                    &format!("\"{c}\""),
                    &format!("acme.credentials.{token}"),
                ),
                secret_name(Level::Local, Some(&id), "acme.TOKEN"),
            ),
            (
                format!("instance:{hash}:tracker/one:TOKEN"),
                format!("instance:{id}:tracker/one:TOKEN"),
            ),
            (
                "instance:global:tracker/shared:TOKEN".to_string(),
                "instance:global:tracker/shared:TOKEN".to_string(),
            ),
        ];
        let others = [
            setting("/another/home", "global", "null", "oxplow.ai.openai.apiKey"),
            setting(h, "project", "\"/gone\"", "acme.token"),
            "instance:global:tracker/elsewhere:TOKEN".to_string(),
            "instance:0123456789abcdef:tracker/one:TOKEN".to_string(),
            "oxplow-host:https://server".to_string(),
            "secrets-key:0011223344556677".to_string(),
        ];
        let items: Vec<(&str, &str)> = ours
            .iter()
            .map(|(old, _)| (old.as_str(), old.as_str()))
            .chain(others.iter().map(|old| (old.as_str(), "other")))
            .collect();
        let (old, new) = (Old::with(&items), MemorySecrets::default());

        assert_eq!(move_home(&home, &old, &new), ours.len());
        for (from, to) in &ours {
            assert_eq!(new.get(to).unwrap().as_deref(), Some(from.as_str()), "{to}");
        }
        assert_eq!(old.left(), others.iter().collect::<Vec<_>>());
        assert_eq!(move_home(&home, &old, &new), 0, "once");
    }

    /// One that can't be read stays, and hinders no other; one set since is
    /// not overwritten by the old.
    #[test]
    fn a_stuck_item_stays_and_a_newer_value_wins() {
        let mut old = Old::with(&[("stuck", "a"), ("changed", "old"), ("plain", "c")]);
        old.stuck = Some("stuck".into());
        let new = MemorySecrets::default();
        new.set("changed", "new").unwrap();
        assert_eq!(move_all(&old, &new, |name| Some(name.to_string())), 2);
        assert_eq!(old.left(), ["stuck"]);
        assert_eq!(new.get("changed").unwrap().as_deref(), Some("new"));
        assert_eq!(new.get("plain").unwrap().as_deref(), Some("c"));
    }

    /// The person saves a new value while the keychain waits for their
    /// answer about the old one.
    #[test]
    fn a_value_set_while_the_old_one_is_read_wins() {
        struct Waiting<'a>(Old, &'a MemorySecrets);
        impl OldSecrets for Waiting<'_> {
            fn names(&self) -> Result<Vec<String>, SecretError> {
                self.0.names()
            }
            fn get(&self, name: &str) -> Result<Option<String>, SecretError> {
                self.1.set(name, "new")?;
                self.0.get(name)
            }
            fn delete(&self, name: &str) -> Result<(), SecretError> {
                self.0.delete(name)
            }
        }
        let new = MemorySecrets::default();
        let old = Waiting(Old::with(&[("token", "old")]), &new);
        assert_eq!(move_all(&old, &new, |name| Some(name.to_string())), 1);
        assert_eq!(new.get("token").unwrap().as_deref(), Some("new"));
        assert!(old.0.left().is_empty());
    }

    /// A store that keeps nothing costs no secret.
    #[test]
    fn what_the_store_does_not_hold_afterwards_stays_in_the_keychain() {
        struct Leaky;
        impl SecretStore for Leaky {
            fn get(&self, _: &str) -> Result<Option<String>, SecretError> {
                Ok(None)
            }
            fn set(&self, _: &str, _: &str) -> Result<(), SecretError> {
                Ok(())
            }
            fn delete(&self, _: &str) -> Result<(), SecretError> {
                Ok(())
            }
        }
        let old = Old::with(&[("a", "1")]);
        assert_eq!(move_all(&old, &Leaky, |name| Some(name.to_string())), 0);
        assert_eq!(old.left(), ["a"]);
    }
}
