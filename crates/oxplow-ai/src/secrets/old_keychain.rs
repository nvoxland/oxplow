//! The keychain items oxplow 0.10 and older kept each secret in, for the
//! one-time move into [`super::SealedSecrets`]. Goes with that move.

use std::collections::HashMap;

use super::{SecretError, KEYCHAIN_SERVICE};

/// Where secrets were.
pub trait OldSecrets: Send + Sync {
    /// The names of what is still there; asks the person nothing.
    fn names(&self) -> Result<Vec<String>, SecretError>;
    fn get(&self, name: &str) -> Result<Option<String>, SecretError>;
    fn delete(&self, name: &str) -> Result<(), SecretError>;
}

/// The OS keychain's items of oxplow's service.
pub struct OldKeychain;

impl OldSecrets for OldKeychain {
    fn names(&self) -> Result<Vec<String>, SecretError> {
        // Asking is what opens the platform's store.
        if let Err(e) = keyring::Entry::store_status() {
            return Err(SecretError::Storage(e.to_string()));
        }
        // Windows searches by a pattern alone; the filter below does for it.
        let spec = if cfg!(windows) {
            HashMap::new()
        } else {
            HashMap::from([("service", KEYCHAIN_SERVICE)])
        };
        let found = match keyring_core::Entry::search(&spec) {
            Ok(found) => found,
            Err(keyring_core::Error::NoEntry) => return Ok(Vec::new()),
            Err(e) => return Err(SecretError::Storage(e.to_string())),
        };
        Ok(found
            .iter()
            .filter_map(keyring_core::Entry::get_specifiers)
            .filter(|(service, _)| service == KEYCHAIN_SERVICE)
            .map(|(_, name)| name)
            .collect())
    }

    fn get(&self, name: &str) -> Result<Option<String>, SecretError> {
        // The keychain may ask the person: logged, so a prompt can be traced.
        tracing::info!(secret = name, "moving a secret out of the keychain");
        match entry(name)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(SecretError::Storage(e.to_string())),
        }
    }

    fn delete(&self, name: &str) -> Result<(), SecretError> {
        match entry(name)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(SecretError::Storage(e.to_string())),
        }
    }
}

fn entry(name: &str) -> Result<keyring::Entry, SecretError> {
    keyring::Entry::new(KEYCHAIN_SERVICE, name).map_err(|e| SecretError::Storage(e.to_string()))
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// The one test that meets the real keychain: names alone, which asks
    /// the person nothing. What it takes to open the store is the platform's
    /// to say, and a stand-in can't.
    #[test]
    fn the_real_keychain_lists_its_names() {
        OldKeychain.names().unwrap();
    }
}
