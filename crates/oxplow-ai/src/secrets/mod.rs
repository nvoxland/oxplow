//! The secrets oxplow is entrusted with: API keys, credentials of extensions,
//! sign-in tokens, the tokens of paired hosts. They are kept encrypted in one
//! file of oxplow's home ([`SealedSecrets`]), never in a settings file or a
//! project. Behind a trait so tests never touch the real ones.

mod key;
mod old_keychain;
mod sealed;

use std::collections::HashMap;
use std::sync::Mutex;

pub use key::{take_provided_key, KEY_FILE_VAR, KEY_VAR};
pub use old_keychain::{OldKeychain, OldSecrets};
pub use sealed::{SealedSecrets, FILE};

/// The service name of oxplow's items in the OS keychain.
pub const KEYCHAIN_SERVICE: &str = "net.voxland.oxplow";

/// Why a secret can't be read or kept, in words for the person. None names a
/// secret or says anything of its value.
#[derive(Debug, Clone, thiserror::Error, PartialEq)]
pub enum SecretError {
    #[error("the key that opens oxplow's secrets isn't available: {0}")]
    NoKey(String),
    #[error(
        "oxplow's secrets are encrypted with another key than the one it has: give it that key \
         (`{KEY_FILE_VAR}`, `{KEY_VAR}` or the system keychain), or remove `{FILE}` from oxplow's \
         home and set them again"
    )]
    OtherKey,
    #[error("the stored value was changed or damaged: set it again")]
    Damaged,
    #[error("oxplow's secrets can't be read or saved: {0}")]
    Storage(String),
}

pub trait SecretStore: Send + Sync {
    /// The secret stored under `name`, if any.
    fn get(&self, name: &str) -> Result<Option<String>, SecretError>;
    fn set(&self, name: &str, value: &str) -> Result<(), SecretError>;
    /// [`Self::set`], unless one is there already, which stays; whether it
    /// was set.
    fn set_new(&self, name: &str, value: &str) -> Result<bool, SecretError> {
        if self.exists(name)? {
            return Ok(false);
        }
        self.set(name, value).map(|()| true)
    }
    /// Remove it; removing a missing secret is fine.
    fn delete(&self, name: &str) -> Result<(), SecretError>;
    /// Whether a secret is stored under `name`, without opening it where the
    /// store can tell (that needs the key, for which the keychain may ask
    /// the person).
    fn exists(&self, name: &str) -> Result<bool, SecretError> {
        Ok(self.get(name)?.is_some())
    }
}

/// In-process store, for tests.
#[derive(Default)]
pub struct MemorySecrets(Mutex<HashMap<String, String>>);

impl SecretStore for MemorySecrets {
    fn get(&self, name: &str) -> Result<Option<String>, SecretError> {
        Ok(self.lock().get(name).cloned())
    }
    fn set(&self, name: &str, value: &str) -> Result<(), SecretError> {
        self.lock().insert(name.to_string(), value.to_string());
        Ok(())
    }
    fn delete(&self, name: &str) -> Result<(), SecretError> {
        self.lock().remove(name);
        Ok(())
    }
}

impl MemorySecrets {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}
