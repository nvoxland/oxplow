//! The one key a home's secrets are encrypted with, and where it comes from:
//! a file or a variable the person gives (a server without a keychain), else
//! the OS keychain, where oxplow keeps one it made.

use std::sync::OnceLock;

use chacha20poly1305::aead::rand_core::RngCore;
use chacha20poly1305::aead::OsRng;

use super::{SecretError, KEYCHAIN_SERVICE};

/// Names a file that holds the key.
pub const KEY_FILE_VAR: &str = "OXPLOW_SECRETS_KEY_FILE";
/// Holds the key itself.
pub const KEY_VAR: &str = "OXPLOW_SECRETS_KEY";

/// 256 random bits. Written as 64 hex characters; nothing else is a key, so
/// a password can't be mistaken for one.
#[derive(Clone)]
pub struct SecretKey([u8; 32]);

impl SecretKey {
    pub(super) fn generate() -> Self {
        let mut bytes = [0; 32];
        OsRng.fill_bytes(&mut bytes);
        Self(bytes)
    }

    fn parse(text: &str) -> Option<Self> {
        let mut bytes = [0; 32];
        hex::decode_to_slice(text.trim(), &mut bytes).ok()?;
        Some(Self(bytes))
    }

    fn text(&self) -> String {
        hex::encode(self.0)
    }

    pub(super) fn bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub(super) fn id(&self) -> String {
        super::sealed::key_id(&self.0)
    }
}

/// Where a store's key comes from.
pub(super) trait KeySource: Send + Sync {
    /// The key the person gives; it goes before a kept one.
    fn provided(&self) -> Result<Option<SecretKey>, SecretError>;
    /// The key oxplow keeps under `id`.
    fn kept(&self, id: &str) -> Result<Option<SecretKey>, SecretError>;
    /// Keep a key oxplow made.
    fn keep(&self, key: &SecretKey) -> Result<(), SecretError>;
    /// Drop a kept key no secret is under.
    fn drop_kept(&self, id: &str);
}

/// This machine's: the two variables, else the OS keychain.
pub(super) struct MachineKeys;

static PROVIDED: OnceLock<Result<Option<SecretKey>, SecretError>> = OnceLock::new();

/// Read the key this process was given, and take it out of its environment,
/// so no agent, language server or other program it starts inherits it. For
/// a process that starts such programs; its first act, before any thread.
pub fn take_provided_key() {
    PROVIDED.get_or_init(|| provided_by(|name| std::env::var(name).ok()));
    for name in [KEY_FILE_VAR, KEY_VAR] {
        std::env::remove_var(name);
    }
}

/// The key `env` gives: its file's, else its own. One that is there and
/// isn't a key is an error, never passed over.
pub(super) fn provided_by(
    env: impl Fn(&str) -> Option<String>,
) -> Result<Option<SecretKey>, SecretError> {
    let set = |name: &str| env(name).filter(|value| !value.trim().is_empty());
    if let Some(path) = set(KEY_FILE_VAR) {
        let text = std::fs::read_to_string(path.trim()).map_err(|e| {
            SecretError::NoKey(format!("the file {KEY_FILE_VAR} names can't be read ({e})"))
        })?;
        return SecretKey::parse(&text).map(Some).ok_or_else(|| {
            SecretError::NoKey(format!(
                "the file {KEY_FILE_VAR} names holds no key: 64 hex characters"
            ))
        });
    }
    let Some(text) = set(KEY_VAR) else {
        return Ok(None);
    };
    SecretKey::parse(&text)
        .map(Some)
        .ok_or_else(|| SecretError::NoKey(format!("{KEY_VAR} holds no key: 64 hex characters")))
}

impl KeySource for MachineKeys {
    fn provided(&self) -> Result<Option<SecretKey>, SecretError> {
        PROVIDED
            .get_or_init(|| provided_by(|name| std::env::var(name).ok()))
            .clone()
    }

    fn kept(&self, id: &str) -> Result<Option<SecretKey>, SecretError> {
        // The keychain may ask the person: logged, so a prompt can be traced.
        tracing::info!("reading the key of oxplow's secrets from the keychain");
        match entry(id)?.get_password() {
            Ok(text) => SecretKey::parse(&text)
                .map(Some)
                .ok_or_else(|| SecretError::NoKey("the keychain's item holds no key".into())),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(no_keychain(e)),
        }
    }

    fn keep(&self, key: &SecretKey) -> Result<(), SecretError> {
        entry(&key.id())?
            .set_password(&key.text())
            .map_err(no_keychain)
    }

    fn drop_kept(&self, id: &str) {
        // Left behind, it is an item nothing names.
        if let Err(error) = entry(id).and_then(|e| e.delete_credential().map_err(no_keychain)) {
            tracing::warn!(%error, "an unused key stays in the keychain");
        }
    }
}

fn entry(id: &str) -> Result<keyring::Entry, SecretError> {
    keyring::Entry::new(KEYCHAIN_SERVICE, &format!("secrets-key:{id}")).map_err(no_keychain)
}

fn no_keychain(error: keyring::Error) -> SecretError {
    SecretError::NoKey(format!("the system keychain didn't answer ({error})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given(vars: &[(&str, &str)]) -> Result<Option<SecretKey>, SecretError> {
        provided_by(|name| {
            vars.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.to_string())
        })
    }

    /// The file goes before the variable, and what is given but is no key is
    /// said, never passed over for another source.
    #[test]
    fn a_given_key_is_a_files_then_a_variables() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        let file = path.to_str().unwrap();
        let (one, two) = (SecretKey::generate(), SecretKey::generate());
        std::fs::write(&path, format!("{}\n", one.text())).unwrap();

        assert!(given(&[]).unwrap().is_none());
        assert!(given(&[(KEY_VAR, " ")]).unwrap().is_none());
        let both = given(&[(KEY_FILE_VAR, file), (KEY_VAR, &two.text())]);
        assert_eq!(both.unwrap().unwrap().id(), one.id());
        let variable = given(&[(KEY_VAR, &two.text())]);
        assert_eq!(variable.unwrap().unwrap().id(), two.id());

        for bad in ["correct horse battery staple", "abcd"] {
            std::fs::write(&path, bad).unwrap();
            for vars in [[(KEY_VAR, bad)], [(KEY_FILE_VAR, file)]] {
                let Err(error) = given(&vars) else {
                    panic!("{bad} is no key");
                };
                assert!(error.to_string().contains("64 hex"), "{error}");
                assert!(!error.to_string().contains(bad), "{error}");
            }
        }
        let missing = dir.path().join("none");
        assert!(given(&[(KEY_FILE_VAR, missing.to_str().unwrap())]).is_err());
    }

    /// A process that took the key leaves no program it starts a copy.
    #[cfg(unix)]
    #[test]
    fn a_taken_key_reaches_no_child() {
        const RUN: &str = "OXPLOW_TEST_TAKES_THE_KEY";
        if std::env::var_os(RUN).is_some() {
            take_provided_key();
            assert!(MachineKeys.provided().unwrap().is_some());
            let env = std::process::Command::new("env").output().unwrap();
            let env = String::from_utf8(env.stdout).unwrap();
            assert!(env.contains(RUN));
            assert!(!env.contains("OXPLOW_SECRETS_KEY"), "{env}");
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "secrets::key::tests::a_taken_key_reaches_no_child",
            ])
            .env(RUN, "1")
            .env(KEY_VAR, SecretKey::generate().text())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
    }
}
