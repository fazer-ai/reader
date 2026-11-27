//! Secrets kept in the system credential store (Keychain on macOS, Credential
//! Manager on Windows, Secret Service on Linux), never in files the webview
//! can read. Each secret is an `account` under one fixed service.

const SERVICE: &str = "com.fazer-ai.parrot";

fn entry(account: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, account)
        .map_err(|e| format!("system credential store unavailable: {e}"))
}

/// The secret stored for `account`, or `None` when there is none.
pub fn get_secret(account: &str) -> Result<Option<String>, String> {
    match entry(account)?.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("system credential store: {e}")),
    }
}

pub fn set_secret(account: &str, value: &str) -> Result<(), String> {
    entry(account)?
        .set_password(value)
        .map_err(|e| format!("system credential store: {e}"))
}

/// Delete the secret for `account`. Deleting a missing secret succeeds.
pub fn delete_secret(account: &str) -> Result<(), String> {
    match entry(account)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("system credential store: {e}")),
    }
}
