//! Secrets (API keys) in the operating system's credential store: macOS
//! Keychain, Windows Credential Manager, Secret Service on Linux. Never in
//! the settings file, which the webview can read, and never returned to the
//! webview: commands report only whether a secret is set.
//!
//! Every secret lives under the service [`SERVICE`], one account per secret.

pub const SERVICE: &str = "com.fazer-ai.parrot";

/// Storage behind [`get_secret`], [`set_secret`] and [`delete_secret`].
/// Logic that handles secrets takes a backend so tests never touch the real
/// keychain.
pub trait SecretBackend: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    fn set(&self, account: &str, value: &str) -> Result<(), String>;
    fn delete(&self, account: &str) -> Result<(), String>;
}

pub struct KeyringBackend;

fn entry(account: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, account).map_err(describe)
}

/// Keyring errors carry no secret material, but keep the message generic
/// about where it came from.
fn describe(error: keyring::Error) -> String {
    format!("system keychain error: {error}")
}

impl SecretBackend for KeyringBackend {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        match entry(account)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(describe(e)),
        }
    }

    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        entry(account)?.set_password(value).map_err(describe)
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        match entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(describe(e)),
        }
    }
}

pub fn backend() -> &'static dyn SecretBackend {
    &KeyringBackend
}

// get_secret, set_secret and delete_secret are the shared interface for
// every secret; the preprocessing code goes through `backend()` so it can be
// tested, and the remote engine's settings screen will call these directly.
#[allow(dead_code)]
pub fn get_secret(account: &str) -> Result<Option<String>, String> {
    backend().get(account)
}

#[allow(dead_code)]
pub fn set_secret(account: &str, value: &str) -> Result<(), String> {
    backend().set(account, value)
}

#[allow(dead_code)]
pub fn delete_secret(account: &str) -> Result<(), String> {
    backend().delete(account)
}

#[cfg(test)]
pub mod testing {
    use super::SecretBackend;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct MemoryBackend {
        pub values: Mutex<HashMap<String, String>>,
    }

    impl MemoryBackend {
        pub fn with(account: &str, value: &str) -> Self {
            let backend = Self::default();
            backend
                .values
                .lock()
                .unwrap()
                .insert(account.into(), value.into());
            backend
        }

        pub fn value(&self, account: &str) -> Option<String> {
            self.values.lock().unwrap().get(account).cloned()
        }
    }

    impl SecretBackend for MemoryBackend {
        fn get(&self, account: &str) -> Result<Option<String>, String> {
            Ok(self.value(account))
        }
        fn set(&self, account: &str, value: &str) -> Result<(), String> {
            self.values
                .lock()
                .unwrap()
                .insert(account.into(), value.into());
            Ok(())
        }
        fn delete(&self, account: &str) -> Result<(), String> {
            self.values.lock().unwrap().remove(account);
            Ok(())
        }
    }

    /// A keychain that is locked or unavailable.
    pub struct FailingBackend;

    impl SecretBackend for FailingBackend {
        fn get(&self, _account: &str) -> Result<Option<String>, String> {
            Err("system keychain error: locked".into())
        }
        fn set(&self, _account: &str, _value: &str) -> Result<(), String> {
            Err("system keychain error: locked".into())
        }
        fn delete(&self, _account: &str) -> Result<(), String> {
            Err("system keychain error: locked".into())
        }
    }
}
