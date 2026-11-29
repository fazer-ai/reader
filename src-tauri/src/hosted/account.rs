//! The fazer.ai account signed in on this computer: its session, the access
//! token, and every gateway call that needs one.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use specta::Type;

use super::gateway::{Gateway, Usage, Voice};
use super::login::{self, CallbackPage};
use super::HostedError;
use crate::secrets::SecretBackend;

pub const STATE_FILE: &str = "account.json";

/// Prefix of the credential store accounts holding refresh tokens.
pub const TOKEN_ACCOUNT_PREFIX: &str = "fazer_ai_voice_refresh_token";

/// How long the browser has to come back: the gateway's one-time code
/// lives 10 minutes.
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// An access token is renewed this long before it expires, so a read never
/// starts on one about to run out.
const TOKEN_MARGIN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session: Option<StoredSession>,
    /// The voice chosen in the app, kept across sign-ins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    voice: Option<String>,
    /// Credential store accounts of old refresh tokens not deleted yet;
    /// retried on every sign-in and sign-out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    stale_token_accounts: Vec<String>,
    /// Sessions signed out whose refresh token still has to be revoked at
    /// the gateway that issued it, then deleted. Kept here so a sign-out
    /// interrupted by a quit is finished by the next one or the next sign-in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_revocations: Vec<PendingRevocation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PendingRevocation {
    origin: String,
    token_account: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredSession {
    /// Gateway origin the refresh token was issued by: it is only ever
    /// sent there.
    origin: String,
    device_id: String,
    token_account: String,
    /// The gateway refused the refresh token: sign in again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    expired: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum AccountState {
    SignedOut,
    SignedIn,
    Expired,
}

/// What the account screen reads, with no token in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct AccountStatus {
    pub state: AccountState,
    /// The gateway this build talks to.
    pub origin: String,
    /// A development build pointed at another gateway.
    pub custom_origin: bool,
    pub voice: Option<String>,
    /// A sign-in is waiting for the browser.
    pub signing_in: bool,
}

struct CachedToken {
    token_account: String,
    access_token: String,
    renew_at: Instant,
}

pub struct HostedAccount {
    dir: PathBuf,
    gateway: Gateway,
    secrets: Arc<dyn SecretBackend>,
    /// Reads and writes of `account.json`.
    file_lock: Mutex<()>,
    /// One refresh at a time; held across the request.
    token: tokio::sync::Mutex<Option<CachedToken>>,
    /// Cancels the sign-in waiting for the browser.
    sign_in: Mutex<Option<(u64, tokio::sync::oneshot::Sender<()>)>>,
    sign_in_seq: AtomicU64,
    model_id: Mutex<Option<String>>,
    /// Called when the session changes on its own (it expired).
    on_change: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl HostedAccount {
    pub fn new(
        dir: &Path,
        origin: &str,
        secrets: Arc<dyn SecretBackend>,
    ) -> Result<Self, HostedError> {
        Ok(Self {
            dir: dir.to_path_buf(),
            gateway: Gateway::new(origin)?,
            secrets,
            file_lock: Mutex::new(()),
            token: tokio::sync::Mutex::new(None),
            sign_in: Mutex::new(None),
            sign_in_seq: AtomicU64::new(0),
            model_id: Mutex::new(None),
            on_change: Mutex::new(None),
        })
    }

    pub fn gateway(&self) -> &Gateway {
        &self.gateway
    }

    pub fn set_on_change(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.on_change.lock().unwrap_or_else(|p| p.into_inner()) = Some(Box::new(hook));
    }

    fn changed(&self) {
        if let Some(hook) = self
            .on_change
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            hook();
        }
    }

    /// `account.json` for reading: an unreadable file reads as empty.
    fn read_state(&self) -> StoredState {
        self.load_state().unwrap_or_else(|e| {
            log::warn!("fazer.ai account file: {e}");
            StoredState::default()
        })
    }

    /// `account.json`, or an empty state when there is none. A file that
    /// cannot be read is an error, so no change is written over it. One
    /// that does not parse is moved aside (`account.json.invalid`) and the
    /// account starts empty, so the feature is never stuck on it.
    fn load_state(&self) -> Result<StoredState, HostedError> {
        let path = self.dir.join(STATE_FILE);
        let raw = match std::fs::read(&path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(StoredState::default()),
            Err(e) => return Err(HostedError::Internal(format!("{STATE_FILE}: {e}"))),
        };
        match serde_json::from_slice(&raw) {
            Ok(state) => Ok(state),
            Err(e) => {
                log::warn!("{STATE_FILE} is not valid, moving it aside: {e}");
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or_default();
                let aside = self.dir.join(format!("{STATE_FILE}.invalid-{stamp}"));
                std::fs::rename(&path, &aside).map_err(|e| {
                    HostedError::Internal(format!("could not move {STATE_FILE} aside: {e}"))
                })?;
                Ok(StoredState::default())
            }
        }
    }

    fn write_state(&self, state: &StoredState) -> Result<(), HostedError> {
        let json = serde_json::to_string_pretty(state)
            .map_err(|e| HostedError::Internal(e.to_string()))?;
        crate::model_families::remote_config::write_file(
            &self.dir,
            STATE_FILE,
            &format!("{json}\n"),
        )
        .map_err(|e| HostedError::Internal(e.to_string()))
    }

    /// Reads, changes and writes `account.json` under the file lock.
    fn update_state<T>(
        &self,
        change: impl FnOnce(&mut StoredState) -> T,
    ) -> Result<T, HostedError> {
        let _guard = self.file_lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut state = self.load_state()?;
        let out = change(&mut state);
        self.write_state(&state)?;
        Ok(out)
    }

    /// The session of this gateway, if any.
    fn session(&self) -> Option<StoredSession> {
        let _guard = self.file_lock.lock().unwrap_or_else(|p| p.into_inner());
        self.read_state()
            .session
            .filter(|s| s.origin == self.gateway.origin())
    }

    pub fn status(&self) -> AccountStatus {
        let state = {
            let _guard = self.file_lock.lock().unwrap_or_else(|p| p.into_inner());
            self.read_state()
        };
        let session = state.session.filter(|s| s.origin == self.gateway.origin());
        AccountStatus {
            state: match session {
                None => AccountState::SignedOut,
                Some(s) if s.expired => AccountState::Expired,
                Some(_) => AccountState::SignedIn,
            },
            origin: self.gateway.origin().to_string(),
            custom_origin: self.gateway.origin() != super::DEFAULT_ORIGIN,
            voice: state.voice,
            signing_in: self
                .sign_in
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_some(),
        }
    }

    /// Whether the hosted voice shows up in the model list: while a session
    /// of this gateway exists, expired or not (an expired one keeps the
    /// selection and tells the person to sign in again).
    pub fn is_listed(&self) -> bool {
        self.session().is_some()
    }

    pub fn voice(&self) -> Option<String> {
        let _guard = self.file_lock.lock().unwrap_or_else(|p| p.into_inner());
        self.read_state().voice
    }

    pub fn set_voice(&self, voice: &str) -> Result<(), HostedError> {
        let voice = voice.trim().to_string();
        self.update_state(|state| state.voice = (!voice.is_empty()).then_some(voice))
    }

    /// Forgets the chosen voice only if it is still `voice`: one chosen
    /// meanwhile is kept.
    /// Answers whether it did, and tells the screen when so.
    pub fn forget_voice_if(&self, voice: &str) -> Result<bool, HostedError> {
        let forgot = self.replace_voice_if(voice, None)?;
        if forgot {
            self.changed();
        }
        Ok(forgot)
    }

    /// Sets the voice to `new` only if it is still `expected`, in one write.
    /// Answers whether it did.
    pub fn replace_voice_if(&self, expected: &str, new: Option<&str>) -> Result<bool, HostedError> {
        self.update_state(|state| {
            let same = state.voice.as_deref() == Some(expected);
            if same {
                state.voice = new.map(str::to_string).filter(|v| !v.trim().is_empty());
            }
            same
        })
    }

    /// Runs `call` on the credential store off the async workers: it may
    /// block (a locked keychain, Secret Service over D-Bus).
    async fn keychain<T: Send + 'static>(
        &self,
        call: impl FnOnce(&dyn SecretBackend) -> Result<T, String> + Send + 'static,
    ) -> Result<T, HostedError> {
        let secrets = Arc::clone(&self.secrets);
        tauri::async_runtime::spawn_blocking(move || call(secrets.as_ref()))
            .await
            .map_err(|e| HostedError::Internal(e.to_string()))?
            .map_err(HostedError::Keychain)
    }

    async fn secret_get(&self, account: &str) -> Result<Option<String>, HostedError> {
        let account = account.to_string();
        self.keychain(move |s| s.get(&account)).await
    }

    /// Deletes every stale refresh token it can, and forgets those it did.
    async fn clean_stale_tokens(&self) {
        let stale: Vec<String> = {
            let _guard = self.file_lock.lock().unwrap_or_else(|p| p.into_inner());
            let state = self.read_state();
            // A token still waiting to be revoked is never deleted first.
            state
                .stale_token_accounts
                .into_iter()
                .filter(|a| {
                    !state
                        .pending_revocations
                        .iter()
                        .any(|p| &p.token_account == a)
                })
                .collect()
        };
        if stale.is_empty() {
            return;
        }
        let deleted: Vec<String> = self
            .keychain(move |secrets| {
                Ok(stale
                    .into_iter()
                    .filter(|account| match secrets.delete(account) {
                        Ok(()) => true,
                        Err(e) => {
                            log::warn!("Could not delete an old fazer.ai sign-in: {e}");
                            false
                        }
                    })
                    .collect())
            })
            .await
            .unwrap_or_default();
        let _ = self.update_state(|state| {
            state.stale_token_accounts.retain(|a| !deleted.contains(a));
        });
    }

    /// Signs in through the browser: `open` is handed the consent page's
    /// URL. Resolves once the browser comes back and the code is exchanged,
    /// or with [`HostedError::SignInCancelled`] when
    /// [`HostedAccount::cancel_sign_in`] or a newer sign-in stops it.
    pub async fn sign_in(
        &self,
        open: impl FnOnce(&str) -> Result<(), String>,
        page: &CallbackPage,
        device_name: &str,
        timeout: Duration,
    ) -> Result<AccountStatus, HostedError> {
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        let seq = self.sign_in_seq.fetch_add(1, Ordering::SeqCst) + 1;
        {
            // The slot changes under the file lock, where a sign-in commits:
            // a commit and a cancel or newer sign-in never interleave.
            let _file = self.file_lock.lock().unwrap_or_else(|p| p.into_inner());
            let mut slot = self.sign_in.lock().unwrap_or_else(|p| p.into_inner());
            // A newer sign-in replaces one still waiting.
            if let Some((_, previous)) = slot.replace((seq, cancel_tx)) {
                let _ = previous.send(());
            }
        }
        let outcome = self
            .sign_in_inner(seq, open, page, device_name, timeout, cancel_rx)
            .await;
        {
            let mut slot = self.sign_in.lock().unwrap_or_else(|p| p.into_inner());
            if slot.as_ref().is_some_and(|(s, _)| *s == seq) {
                *slot = None;
            }
        }
        outcome?;
        // Old tokens and an interrupted sign-out are the caller's to clean
        // up afterwards (`finish_sign_out`), off the sign-in's path.
        Ok(self.status())
    }

    /// Whether sign-in `seq` is still the one waiting: a cancel, a sign-out
    /// or a newer sign-in ends it.
    fn attempt_current(&self, seq: u64) -> bool {
        self.sign_in
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|(s, _)| *s == seq)
    }

    async fn sign_in_inner(
        &self,
        seq: u64,
        open: impl FnOnce(&str) -> Result<(), String>,
        page: &CallbackPage,
        device_name: &str,
        timeout: Duration,
        cancel: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<(), HostedError> {
        let pkce = login::new_pkce()?;
        let listener = login::bind().await?;
        let redirect_uri = listener.redirect_uri.clone();
        let url =
            self.gateway
                .connect_url(&redirect_uri, &pkce.challenge, &pkce.state, device_name);
        // Cancelled or replaced while the listener was set up: no browser
        // tab for a sign-in that cannot finish.
        if !self.attempt_current(seq) {
            return Err(HostedError::SignInCancelled);
        }
        open(&url).map_err(HostedError::Internal)?;
        let (code, reply) = tokio::select! {
            back = listener.wait(&pkce.state) => back,
            _ = cancel => return Err(HostedError::SignInCancelled),
            _ = tokio::time::sleep(timeout) => return Err(HostedError::SignInTimedOut),
        };
        // The browser waits on its request until the sign-in is settled, so
        // its page says how it ended.
        let outcome = match code {
            Ok(code) => {
                self.finish_sign_in(seq, &code, &pkce.verifier, &redirect_uri)
                    .await
            }
            Err(e) => Err(e),
        };
        reply.finish(page, outcome.is_ok()).await;
        outcome
    }

    /// Exchanges the code and stores the session, unless the sign-in was
    /// cancelled or replaced meanwhile: then what the gateway issued is
    /// revoked and deleted.
    async fn finish_sign_in(
        &self,
        seq: u64,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> Result<(), HostedError> {
        // Before the exchange: without randomness no unique slot exists, and
        // nothing should be issued.
        let token_account = new_token_account(self.gateway.origin())?;
        let issued = self
            .gateway
            .exchange_code(code, verifier, redirect_uri)
            .await?;
        if !self.attempt_current(seq) {
            self.discard_issued(&issued.refresh_token, None).await;
            return Err(HostedError::SignInCancelled);
        }
        // The token goes to the keychain before the file names it: a failure
        // here leaves the previous session as it was.
        {
            let account = token_account.clone();
            let refresh = issued.refresh_token.clone();
            if let Err(e) = self.keychain(move |s| s.set(&account, &refresh)).await {
                self.discard_issued(&issued.refresh_token, Some(&token_account))
                    .await;
                return Err(e);
            }
        }
        let origin = self.gateway.origin().to_string();
        // Checked again under the file lock, where a sign-out clears the
        // session: a cancel, a sign-out or a newer sign-in after this point
        // finds the session written and replaces or removes it.
        let written = self.update_state(|state| {
            if !self.attempt_current(seq) {
                return false;
            }
            if let Some(old) = state.session.take() {
                state.stale_token_accounts.push(old.token_account);
            }
            state.session = Some(StoredSession {
                origin,
                device_id: issued.device_id.clone(),
                token_account: token_account.clone(),
                expired: false,
            });
            true
        });
        match written {
            Ok(true) => {}
            Ok(false) => {
                self.discard_issued(&issued.refresh_token, Some(&token_account))
                    .await;
                return Err(HostedError::SignInCancelled);
            }
            Err(e) => {
                self.discard_issued(&issued.refresh_token, Some(&token_account))
                    .await;
                return Err(e);
            }
        }
        // Cached only if nothing holds the cache (a renewal of the old
        // session may, across a request) and the session is still this one:
        // otherwise the first call renews it.
        if let Ok(mut cached) = self.token.try_lock() {
            if self.is_session(&token_account) {
                *cached = Some(CachedToken {
                    token_account,
                    access_token: issued.access_token,
                    renew_at: renew_at(issued.expires_in),
                });
            }
        }
        Ok(())
    }

    /// Revokes a refresh token no session will use, and deletes it from the
    /// credential store when it was written there.
    async fn discard_issued(&self, refresh: &str, stored_as: Option<&str>) {
        if let Err(e) = self.gateway.revoke(refresh).await {
            log::warn!("Could not revoke an abandoned fazer.ai sign-in: {e}");
        }
        if let Some(account) = stored_as {
            let owned = account.to_string();
            if self.keychain(move |s| s.delete(&owned)).await.is_err() {
                // Retried by the next cleanup.
                let account = account.to_string();
                let _ = self.update_state(|state| state.stale_token_accounts.push(account));
            }
        }
    }

    pub fn cancel_sign_in(&self) {
        // Under the file lock, like a commit (see `sign_in`).
        let _file = self.file_lock.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, cancel)) = self
            .sign_in
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = cancel.send(());
        }
    }

    /// Revokes the device at the gateway (best effort: offline, the token
    /// is still removed here) and deletes the refresh token. The app splits
    /// it in two around the engine change (`commands::hosted`).
    #[cfg(test)]
    pub async fn sign_out(&self) -> Result<(), HostedError> {
        self.forget_session().await?;
        self.finish_sign_out().await;
        Ok(())
    }

    /// The local half of a sign-out, quick, with no network and no
    /// credential store: no read can use the session once it returns.
    /// The session moves to `pending_revocations` in the same write, for
    /// [`HostedAccount::finish_sign_out`]. Answers whether there was one.
    pub async fn forget_session(&self) -> Result<bool, HostedError> {
        // Not behind the token mutex: a renewal in flight holds it across a
        // request. The cached token names its session, so once the session
        // is gone no call can use it (`bound_access_token` checks). The
        // sign-in waiting is cancelled in the same file lock acquisition, so
        // none can start in between and commit after the sign-out.
        let forgot = self.update_state(|state| {
            if let Some((_, cancel)) = self
                .sign_in
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
            {
                let _ = cancel.send(());
            }
            match state.session.take() {
                Some(session) => {
                    // One queue per token: the revocation deletes it afterwards.
                    state
                        .stale_token_accounts
                        .retain(|a| a != &session.token_account);
                    state.pending_revocations.push(PendingRevocation {
                        origin: session.origin,
                        token_account: session.token_account,
                    });
                    true
                }
                None => false,
            }
        })?;
        if let Ok(mut cached) = self.token.try_lock() {
            *cached = None;
        }
        Ok(forgot)
    }

    /// The other half, for every pending sign-out: reads the refresh token,
    /// revokes it at the gateway that issued it (never another one: a
    /// development build does not send a production token to its own
    /// gateway), and deletes it.
    pub async fn finish_sign_out(&self) {
        let pending = {
            let _guard = self.file_lock.lock().unwrap_or_else(|p| p.into_inner());
            self.read_state().pending_revocations
        };
        for entry in pending {
            // Another gateway's sign-out waits until the app runs against
            // the gateway that issued it, which alone can revoke it.
            if entry.origin != self.gateway.origin() {
                continue;
            }
            {
                match self.secret_get(&entry.token_account).await {
                    Ok(Some(refresh)) => {
                        if let Err(e) = self.gateway.revoke(&refresh).await {
                            log::warn!("Could not revoke the fazer.ai sign-in at the gateway: {e}");
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        // Kept pending: a later cleanup retries the
                        // revocation once the credential store answers.
                        log::warn!("Could not read the fazer.ai sign-in to revoke it: {e}");
                        continue;
                    }
                }
            }
            // Revoked (or tried): the token joins the deletion retry list.
            let _ = self.update_state(|state| {
                state.pending_revocations.retain(|p| p != &entry);
                state.stale_token_accounts.push(entry.token_account.clone());
            });
        }
        self.clean_stale_tokens().await;
    }

    /// A valid access token, renewed when it is about to expire.
    #[cfg(test)]
    pub async fn access_token(&self) -> Result<String, HostedError> {
        self.bound_access_token().await.map(|(token, _)| token)
    }

    /// [`HostedAccount::access_token`] and the session it belongs to (its
    /// credential store account), so a retry never crosses to another one.
    pub async fn bound_access_token(&self) -> Result<(String, String), HostedError> {
        self.bound_access_token_for(None).await
    }

    /// [`HostedAccount::bound_access_token`], refusing with
    /// [`HostedError::SignedOut`] before any keychain read or renewal when
    /// the session is no longer `expected`.
    async fn bound_access_token_for(
        &self,
        expected: Option<&str>,
    ) -> Result<(String, String), HostedError> {
        let mut cached = self.token.lock().await;
        let session = self.session().ok_or(HostedError::SignedOut)?;
        if expected.is_some_and(|e| e != session.token_account) {
            return Err(HostedError::SignedOut);
        }
        if session.expired {
            return Err(HostedError::SessionExpired);
        }
        if let Some(token) = cached.as_ref() {
            if token.token_account == session.token_account && Instant::now() < token.renew_at {
                return Ok((token.access_token.clone(), session.token_account));
            }
        }
        *cached = None;
        let Some(refresh) = self.secret_get(&session.token_account).await? else {
            // The keychain lost the token (deleted by hand): nothing to renew.
            self.expire(&session.token_account).await;
            return Err(HostedError::SessionExpired);
        };
        // The keychain may take a while: a sign-out or another sign-in
        // meanwhile never gets this session's token sent.
        if !self.is_session(&session.token_account) {
            return Err(HostedError::SignedOut);
        }
        match self.gateway.refresh(&refresh).await {
            Ok(grant) => {
                // The session may have ended during the request.
                if self.session().map(|s| s.token_account) != Some(session.token_account.clone()) {
                    return Err(HostedError::SignedOut);
                }
                *cached = Some(CachedToken {
                    token_account: session.token_account.clone(),
                    access_token: grant.access_token.clone(),
                    renew_at: renew_at(grant.expires_in),
                });
                Ok((grant.access_token, session.token_account))
            }
            Err(HostedError::SessionExpired) => {
                self.expire(&session.token_account).await;
                Err(HostedError::SessionExpired)
            }
            Err(e) => Err(e),
        }
    }

    /// Marks the session expired, if it is still the one named
    /// `token_account`. Its refresh token stays in the credential store: a
    /// sign-out revokes and deletes it, a new sign-in queues it for deletion.
    pub(crate) async fn expire(&self, token_account: &str) {
        let marked = self.update_state(|state| match state.session.as_mut() {
            Some(s) if s.token_account == token_account && !s.expired => {
                // The token stays with the session: a sign-out revokes and
                // deletes it, a new sign-in moves it to the deletion list.
                s.expired = true;
                true
            }
            _ => false,
        });
        match marked {
            Ok(true) => {
                // No credential store work here, where a locked one would
                // hold up a read's engine.
                log::info!("The fazer.ai sign-in expired");
                self.changed();
            }
            Ok(false) => {}
            Err(e) => log::warn!("Could not record the expired fazer.ai sign-in: {e}"),
        }
    }

    /// [`HostedAccount::expire`], unless another call already holds a newer
    /// token of the same session than the one refused (a late 401 never
    /// ends a session that works). With the cache busy, it does not expire.
    pub(crate) async fn expire_if_rejected_current(&self, token_account: &str, rejected: &str) {
        let newer = match self.token.try_lock() {
            Ok(cached) => cached
                .as_ref()
                .is_some_and(|t| t.token_account == token_account && t.access_token != rejected),
            Err(_) => true,
        };
        if !newer {
            self.expire(token_account).await;
        }
    }

    /// Drops the cached access token (the gateway refused it).
    #[cfg(test)]
    pub async fn invalidate_access_token(&self) {
        *self.token.lock().await = None;
    }

    /// Drops the cached access token only if it is still `rejected`: a
    /// newer one another call already got is kept.
    pub async fn invalidate_access_token_if(&self, rejected: &str) {
        let mut cached = self.token.lock().await;
        if cached.as_ref().is_some_and(|t| t.access_token == rejected) {
            *cached = None;
        }
    }

    /// A new access token after `rejected` was refused, for the same session:
    /// one that changed meanwhile (sign-out, another sign-in) answers
    /// [`HostedError::SignedOut`] instead of lending its token.
    pub async fn renew_after_rejection(
        &self,
        rejected: &str,
        token_account: &str,
    ) -> Result<String, HostedError> {
        if !self.is_session(token_account) {
            return Err(HostedError::SignedOut);
        }
        self.invalidate_access_token_if(rejected).await;
        let (token, _) = self.bound_access_token_for(Some(token_account)).await?;
        Ok(token)
    }

    /// Runs `call` with an access token, and once more with a new one of the
    /// same session when the gateway refuses the first (revoked on another
    /// replica, clock skew). Refused twice, the session is expired.
    pub async fn with_token<T, F, Fut>(&self, call: F) -> Result<T, HostedError>
    where
        F: Fn(String) -> Fut,
        Fut: std::future::Future<Output = Result<T, HostedError>>,
    {
        let (token, token_account) = self.bound_access_token().await?;
        let outcome = match call(token.clone()).await {
            Err(HostedError::SessionExpired) => {
                let renewed = self.renew_after_rejection(&token, &token_account).await?;
                match call(renewed.clone()).await {
                    Err(HostedError::SessionExpired) => {
                        self.expire_if_rejected_current(&token_account, &renewed)
                            .await;
                        Err(HostedError::SessionExpired)
                    }
                    other => other,
                }
            }
            other => other,
        };
        // An answer for a session that ended meanwhile (a Checkout link, a
        // balance) is not handed to the screen.
        if outcome.is_ok() && !self.is_session(&token_account) {
            return Err(HostedError::SignedOut);
        }
        outcome
    }

    /// Whether `token_account` is still the session of this gateway.
    pub fn is_session(&self, token_account: &str) -> bool {
        self.session()
            .is_some_and(|s| s.token_account == token_account && !s.expired)
    }

    pub async fn usage(&self) -> Result<Usage, HostedError> {
        self.with_token(|t| async move { self.gateway.usage(&t).await })
            .await
    }

    pub async fn checkout_url(&self) -> Result<String, HostedError> {
        let session = self.session().map(|s| s.token_account);
        self.with_token(|t| {
            let session = session.clone();
            async move {
                self.gateway
                    .checkout(&t, || {
                        session.as_deref().is_some_and(|s| self.is_session(s))
                    })
                    .await
            }
        })
        .await
    }

    pub async fn portal_url(&self) -> Result<String, HostedError> {
        self.with_token(|t| async move { self.gateway.portal(&t).await })
            .await
    }

    pub async fn refresh_billing(&self) -> Result<(), HostedError> {
        self.with_token(|t| async move { self.gateway.refresh_billing(&t).await })
            .await
    }

    pub async fn voices(&self) -> Result<Vec<Voice>, HostedError> {
        self.gateway.voices().await
    }

    /// The model id reads send, asked once per run.
    pub async fn model_id(&self) -> Result<String, HostedError> {
        if let Some(id) = self
            .model_id
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        {
            return Ok(id);
        }
        let id = self.gateway.model_id().await?;
        *self.model_id.lock().unwrap_or_else(|p| p.into_inner()) = Some(id.clone());
        Ok(id)
    }

    pub fn forget_model_id(&self) {
        *self.model_id.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}

/// Longest access token lifetime trusted from the gateway (it issues 15
/// minutes): a larger or absurd value never overflows the clock.
const MAX_TOKEN_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

fn renew_at(expires_in: u64) -> Instant {
    let lifetime = Duration::from_secs(expires_in).min(MAX_TOKEN_LIFETIME);
    Instant::now() + lifetime.saturating_sub(TOKEN_MARGIN)
}

/// A fresh credential store account for a refresh token of `origin`.
fn new_token_account(origin: &str) -> Result<String, HostedError> {
    use sha2::{Digest, Sha256};
    let origin_hash = format!("{:x}", Sha256::digest(origin.as_bytes()));
    let mut nonce = [0_u8; 16];
    getrandom::fill(&mut nonce).map_err(|e| HostedError::Internal(e.to_string()))?;
    let nonce: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!(
        "{TOKEN_ACCOUNT_PREFIX}:{}:{nonce}",
        &origin_hash[..16]
    ))
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::secrets::testing::MemoryBackend;

    /// An account signed in on `origin` with the refresh token `rdr_rt_test`
    /// and no access token yet (the first call renews it).
    pub fn signed_in_account(origin: &str) -> (tempfile::TempDir, HostedAccount) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("fazer-ai-voice");
        let token_account = new_token_account(origin).unwrap();
        let secrets = Arc::new(MemoryBackend::with(&token_account, "rdr_rt_test"));
        let account = HostedAccount::new(&dir, origin, secrets).unwrap();
        let origin = account.gateway.origin().to_string();
        account
            .update_state(|state| {
                state.session = Some(StoredSession {
                    origin,
                    device_id: "1".into(),
                    token_account,
                    expired: false,
                })
            })
            .unwrap();
        (tmp, account)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosted::test_server::{Recorded, Reply, TestServer};
    use crate::secrets::testing::{FailingBackend, MemoryBackend};
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    /// A gateway that issues `rdr_rt_<n>` refresh tokens and `at_<n>`
    /// access tokens, and answers the account routes to any `at_` token.
    fn fake_gateway(refresh_ok: Arc<std::sync::atomic::AtomicBool>) -> TestServer {
        fake_gateway_with(refresh_ok, Arc::default())
    }

    /// `refuse_routes`: the account routes refuse every access token.
    fn fake_gateway_with(
        refresh_ok: Arc<std::sync::atomic::AtomicBool>,
        refuse_routes: Arc<std::sync::atomic::AtomicBool>,
    ) -> TestServer {
        let issued = Arc::new(AtomicUsize::new(0));
        TestServer::start(move |r: &Recorded| {
            let body: serde_json::Value = serde_json::from_str(&r.body).unwrap_or(json!({}));
            match r.path.as_str() {
                "/api/v1/auth/token" => match body["grant_type"].as_str() {
                    Some("authorization_code")
                        if body["code"] == "good" || body["code"] == "slow" =>
                    {
                        if body["code"] == "slow" {
                            std::thread::sleep(Duration::from_millis(400));
                        }
                        let n = issued.fetch_add(1, Ordering::SeqCst);
                        Reply::json(
                            200,
                            json!({"access_token":format!("at_{n}"),"token_type":"Bearer",
                                   "expires_in":900,"refresh_token":format!("rdr_rt_{n}"),
                                   "device_id":format!("{n}")}),
                        )
                    }
                    Some("refresh_token") if refresh_ok.load(Ordering::SeqCst) => {
                        let n = issued.fetch_add(1, Ordering::SeqCst);
                        Reply::json(
                            200,
                            json!({"access_token":format!("at_{n}"),"token_type":"Bearer",
                                   "expires_in":900,"device_id":"0"}),
                        )
                    }
                    _ => Reply::json(400, json!({"error":"invalid_grant"})),
                },
                "/api/v1/auth/revoke" => Reply::json(200, json!({"ok":true})),
                "/api/v1/usage" => match r.header("authorization") {
                    Some(auth)
                        if auth.starts_with("Bearer at_")
                            && !refuse_routes.load(Ordering::SeqCst) =>
                    {
                        Reply::json(200, json!({"usedSeconds":60,"limitSeconds":3600}))
                    }
                    _ => Reply::json(401, json!({"error":{"code":"invalid_token"}})),
                },
                "/api/v1/billing/portal" => {
                    Reply::json(200, json!({"url":"https://billing.stripe.com/p/session/x"}))
                }
                _ => Reply::json(404, json!({"error":"Not found"})),
            }
        })
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        dir: PathBuf,
        server: TestServer,
        secrets: Arc<MemoryBackend>,
        refresh_ok: Arc<std::sync::atomic::AtomicBool>,
        refuse_routes: Arc<std::sync::atomic::AtomicBool>,
        account: HostedAccount,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("fazer-ai-voice");
        let refresh_ok = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let refuse_routes = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let server = fake_gateway_with(Arc::clone(&refresh_ok), Arc::clone(&refuse_routes));
        let secrets = Arc::new(MemoryBackend::default());
        let account = HostedAccount::new(&dir, &server.origin, secrets.clone()).unwrap();
        Fixture {
            _dir: tmp,
            dir,
            server,
            secrets,
            refresh_ok,
            refuse_routes,
            account,
        }
    }

    /// Plays the browser: follows the consent page's redirect with `code`.
    fn browser(code: &'static str) -> impl FnOnce(&str) -> Result<(), String> {
        move |url: &str| {
            let url = reqwest::Url::parse(url).unwrap();
            let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            let target = format!(
                "{}?code={code}&state={}",
                pairs["redirect_uri"], pairs["state"]
            );
            tokio::spawn(async move {
                let client = reqwest::Client::builder().no_proxy().build().unwrap();
                let _ = client.get(target).send().await;
            });
            Ok(())
        }
    }

    /// Plays the browser with `query` after the redirect, and hands back
    /// the page it was shown.
    fn browser_seeing(
        query: &'static str,
    ) -> (
        impl FnOnce(&str) -> Result<(), String>,
        tokio::sync::oneshot::Receiver<String>,
    ) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let open = move |url: &str| {
            let url = reqwest::Url::parse(url).unwrap();
            let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            let target = format!("{}?{query}&state={}", pairs["redirect_uri"], pairs["state"]);
            tokio::spawn(async move {
                let client = reqwest::Client::builder().no_proxy().build().unwrap();
                let text = client
                    .get(target)
                    .send()
                    .await
                    .unwrap()
                    .text()
                    .await
                    .unwrap();
                let _ = tx.send(text);
            });
            Ok(())
        };
        (open, rx)
    }

    fn page() -> CallbackPage {
        CallbackPage {
            title: "Pronto".into(),
            message: "Volte ao app.".into(),
            failed_title: "Não deu".into(),
            failed_message: "Tente de novo no app.".into(),
        }
    }

    /// Signs in and runs the cleanup the app runs after it.
    async fn signed_in(f: &Fixture) {
        f.account
            .sign_in(browser("good"), &page(), "Mac", SIGN_IN_TIMEOUT)
            .await
            .unwrap();
        f.account.finish_sign_out().await;
    }

    fn file(f: &Fixture) -> String {
        std::fs::read_to_string(f.dir.join(STATE_FILE)).unwrap_or_default()
    }

    fn stored_tokens(f: &Fixture) -> Vec<(String, String)> {
        let mut all: Vec<_> = f
            .secrets
            .values
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        all.sort();
        all
    }

    #[tokio::test]
    async fn starts_signed_out() {
        let f = fixture();
        let status = f.account.status();
        assert_eq!(status.state, AccountState::SignedOut);
        assert_eq!(status.origin, f.server.origin);
        assert!(status.custom_origin);
        assert!(!f.account.is_listed());
        assert_eq!(f.account.usage().await.unwrap_err(), HostedError::SignedOut);
    }

    #[tokio::test]
    async fn signs_in_through_the_browser_and_keeps_the_token_in_the_keychain() {
        let f = fixture();
        signed_in(&f).await;
        let status = f.account.status();
        assert_eq!(status.state, AccountState::SignedIn);
        assert!(!status.signing_in);
        assert!(f.account.is_listed());
        let tokens = stored_tokens(&f);
        assert_eq!(tokens.len(), 1);
        assert!(tokens[0].0.starts_with(TOKEN_ACCOUNT_PREFIX));
        assert_eq!(tokens[0].1, "rdr_rt_0");
        // The file never holds a token.
        assert!(!file(&f).contains("rdr_rt_"));
        assert!(!file(&f).contains("at_0"));
        // The first access token is used as is, with no refresh.
        assert_eq!(f.account.usage().await.unwrap().used_seconds, 60.0);
        assert_eq!(
            f.server.paths(),
            vec!["POST /api/v1/auth/token", "GET /api/v1/usage"]
        );
    }

    #[tokio::test]
    async fn the_consent_page_gets_a_pkce_challenge_and_a_loopback_redirect() {
        let f = fixture();
        let seen = Arc::new(Mutex::new(String::new()));
        let seen_url = Arc::clone(&seen);
        let open = move |url: &str| {
            *seen_url.lock().unwrap() = url.to_string();
            browser("good")(url)
        };
        f.account
            .sign_in(open, &page(), "Mac de Ana", SIGN_IN_TIMEOUT)
            .await
            .unwrap();
        let url = reqwest::Url::parse(&seen.lock().unwrap()).unwrap();
        assert!(url
            .as_str()
            .starts_with(&format!("{}/connect/reader?", f.server.origin)));
        let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(pairs["code_challenge_method"], "S256");
        assert_eq!(pairs["device_name"], "Mac de Ana");
        assert!(pairs["redirect_uri"].starts_with("http://127.0.0.1:"));
        // The verifier sent with the code matches the challenge.
        let exchange = &f.server.recorded()[0];
        let body: serde_json::Value = serde_json::from_str(&exchange.body).unwrap();
        assert_eq!(
            login::challenge_for(body["code_verifier"].as_str().unwrap()),
            pairs["code_challenge"]
        );
        assert_eq!(body["redirect_uri"], pairs["redirect_uri"].as_str());
    }

    #[tokio::test]
    async fn a_denied_sign_in_changes_nothing() {
        let f = fixture();
        let open = |url: &str| {
            let url = reqwest::Url::parse(url).unwrap();
            let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            let target = format!(
                "{}?error=access_denied&state={}",
                pairs["redirect_uri"], pairs["state"]
            );
            tokio::spawn(async move {
                let _ = reqwest::Client::builder()
                    .no_proxy()
                    .build()
                    .unwrap()
                    .get(target)
                    .send()
                    .await;
            });
            Ok(())
        };
        let err = f
            .account
            .sign_in(open, &page(), "Mac", SIGN_IN_TIMEOUT)
            .await
            .unwrap_err();
        assert_eq!(err, HostedError::SignInDenied);
        assert_eq!(f.account.status().state, AccountState::SignedOut);
        assert!(stored_tokens(&f).is_empty());
    }

    #[tokio::test]
    async fn a_sign_in_can_be_cancelled_and_times_out() {
        let f = Arc::new(fixture());
        let waiting = Arc::clone(&f);
        let task = tokio::spawn(async move {
            waiting
                .account
                .sign_in(|_| Ok(()), &page(), "Mac", SIGN_IN_TIMEOUT)
                .await
        });
        // Wait until it listens, then cancel.
        for _ in 0..100 {
            if f.account.status().signing_in {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(f.account.status().signing_in);
        f.account.cancel_sign_in();
        assert_eq!(
            task.await.unwrap().unwrap_err(),
            HostedError::SignInCancelled
        );
        assert!(!f.account.status().signing_in);

        let err = f
            .account
            .sign_in(|_| Ok(()), &page(), "Mac", Duration::from_millis(50))
            .await
            .unwrap_err();
        assert_eq!(err, HostedError::SignInTimedOut);
    }

    #[tokio::test]
    async fn a_failing_keychain_leaves_no_session() {
        let tmp = tempfile::tempdir().unwrap();
        let refresh_ok = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let server = fake_gateway(refresh_ok);
        let account = HostedAccount::new(
            &tmp.path().join("x"),
            &server.origin,
            Arc::new(FailingBackend),
        )
        .unwrap();
        let err = account
            .sign_in(browser("good"), &page(), "Mac", SIGN_IN_TIMEOUT)
            .await
            .unwrap_err();
        assert!(matches!(err, HostedError::Keychain(_)), "{err:?}");
        assert_eq!(account.status().state, AccountState::SignedOut);
    }

    #[tokio::test]
    async fn a_missing_access_token_is_renewed_before_the_call() {
        let f = fixture();
        signed_in(&f).await;
        // Expire the cached token by hand: the next call renews it.
        f.account.invalidate_access_token().await;
        assert_eq!(f.account.usage().await.unwrap().limit_seconds, 3600.0);
        assert_eq!(
            f.server.paths(),
            vec![
                "POST /api/v1/auth/token",
                "POST /api/v1/auth/token",
                "GET /api/v1/usage"
            ]
        );
        let refresh: serde_json::Value =
            serde_json::from_str(&f.server.recorded()[1].body).unwrap();
        assert_eq!(refresh["grant_type"], "refresh_token");
        assert_eq!(refresh["refresh_token"], "rdr_rt_0");
    }

    #[tokio::test]
    async fn a_401_from_a_route_renews_the_token_and_retries() {
        let f = fixture();
        signed_in(&f).await;
        // Force the cached token to one the routes refuse.
        {
            let mut cached = f.account.token.lock().await;
            cached.as_mut().unwrap().access_token = "revoked".into();
        }
        assert_eq!(f.account.usage().await.unwrap().used_seconds, 60.0);
        let paths = f.server.paths();
        assert_eq!(
            paths,
            vec![
                "POST /api/v1/auth/token",
                "GET /api/v1/usage",
                "POST /api/v1/auth/token",
                "GET /api/v1/usage"
            ]
        );
    }

    #[tokio::test]
    async fn a_refused_refresh_token_expires_the_session() {
        let f = fixture();
        signed_in(&f).await;
        let changed = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&changed);
        f.account.set_on_change(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        f.refresh_ok.store(false, Ordering::SeqCst);
        f.account.invalidate_access_token().await;
        assert_eq!(
            f.account.usage().await.unwrap_err(),
            HostedError::SessionExpired
        );
        assert_eq!(f.account.status().state, AccountState::Expired);
        // Still listed, so the selection stays and the screen asks to sign in.
        assert!(f.account.is_listed());
        // The dead token stays with the session until a sign-out or a
        // new sign-in takes care of it.
        assert_eq!(stored_tokens(&f).len(), 1);
        assert_eq!(changed.load(Ordering::SeqCst), 1);
        // And it does not ask the gateway again.
        let asked = f.server.recorded().len();
        assert_eq!(
            f.account.access_token().await.unwrap_err(),
            HostedError::SessionExpired
        );
        assert_eq!(f.server.recorded().len(), asked);
        // Signing in again recovers.
        f.refresh_ok.store(true, Ordering::SeqCst);
        signed_in(&f).await;
        assert_eq!(f.account.status().state, AccountState::SignedIn);
        assert_eq!(stored_tokens(&f).len(), 1);
    }

    #[tokio::test]
    async fn signing_in_again_replaces_the_old_token() {
        let f = fixture();
        signed_in(&f).await;
        signed_in(&f).await;
        let tokens = stored_tokens(&f);
        assert_eq!(tokens.len(), 1, "{tokens:?}");
        assert_eq!(tokens[0].1, "rdr_rt_1");
    }

    #[tokio::test]
    async fn signs_out_revoking_the_device_and_keeps_the_voice() {
        let f = fixture();
        signed_in(&f).await;
        f.account.set_voice("ryan").unwrap();
        f.account.sign_out().await.unwrap();
        assert_eq!(f.account.status().state, AccountState::SignedOut);
        assert!(!f.account.is_listed());
        assert!(stored_tokens(&f).is_empty());
        assert_eq!(f.account.voice().as_deref(), Some("ryan"));
        let revoke = f
            .server
            .recorded()
            .into_iter()
            .find(|r| r.path == "/api/v1/auth/revoke")
            .expect("revoked at the gateway");
        assert!(revoke.body.contains("rdr_rt_0"));
        assert_eq!(f.account.usage().await.unwrap_err(), HostedError::SignedOut);
    }

    #[tokio::test]
    async fn signs_out_offline_too() {
        let f = fixture();
        signed_in(&f).await;
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        // Same keychain and file, a gateway that is not there.
        let offline_origin = format!("http://127.0.0.1:{port}");
        let raw = file(&f).replace(&f.server.origin, &offline_origin);
        std::fs::write(f.dir.join(STATE_FILE), raw).unwrap();
        let offline = HostedAccount::new(&f.dir, &offline_origin, f.secrets.clone()).unwrap();
        assert_eq!(offline.status().state, AccountState::SignedIn);
        offline.sign_out().await.unwrap();
        assert_eq!(offline.status().state, AccountState::SignedOut);
        assert!(stored_tokens(&f).is_empty());
    }

    #[tokio::test]
    async fn signing_out_from_another_gateway_never_sends_it_the_token() {
        let f = fixture();
        signed_in(&f).await;
        let other_server = fake_gateway(Arc::new(std::sync::atomic::AtomicBool::new(true)));
        let other = HostedAccount::new(&f.dir, &other_server.origin, f.secrets.clone()).unwrap();
        other.sign_out().await.unwrap();
        assert!(other_server
            .recorded()
            .iter()
            .all(|r| !r.body.contains("rdr_rt_")));
        // Left for the gateway that issued it, which revokes it.
        assert_eq!(stored_tokens(&f).len(), 1);
        f.account.finish_sign_out().await;
        assert!(stored_tokens(&f).is_empty());
        assert!(f
            .server
            .paths()
            .iter()
            .any(|p| p == "POST /api/v1/auth/revoke"));
    }

    #[tokio::test]
    async fn a_sign_out_cut_short_is_finished_later() {
        let f = fixture();
        signed_in(&f).await;
        // The app quit between the two halves.
        assert!(f.account.forget_session().await.unwrap());
        assert!(file(&f).contains("pending_revocations"));
        let again = HostedAccount::new(&f.dir, &f.server.origin, f.secrets.clone()).unwrap();
        again.finish_sign_out().await;
        assert!(stored_tokens(&f).is_empty());
        assert!(!file(&f).contains("pending_revocations"));
        let revoke = f
            .server
            .recorded()
            .into_iter()
            .find(|r| r.path == "/api/v1/auth/revoke")
            .expect("revoked");
        assert!(revoke.body.contains("rdr_rt_0"));
    }

    #[tokio::test]
    async fn a_keychain_that_cannot_be_read_keeps_the_revocation_pending() {
        let f = fixture();
        signed_in(&f).await;
        assert!(f.account.forget_session().await.unwrap());
        let locked =
            HostedAccount::new(&f.dir, &f.server.origin, Arc::new(FailingBackend)).unwrap();
        locked.finish_sign_out().await;
        assert!(file(&f).contains("pending_revocations"));
        // Once it answers, the revocation goes through.
        f.account.finish_sign_out().await;
        assert!(!file(&f).contains("pending_revocations"));
        assert!(f
            .server
            .paths()
            .iter()
            .any(|p| p == "POST /api/v1/auth/revoke"));
    }

    /// Reads fail, deletes work.
    struct UnreadableBackend(Arc<MemoryBackend>);

    impl SecretBackend for UnreadableBackend {
        fn get(&self, _account: &str) -> Result<Option<String>, String> {
            Err("system keychain error: locked".into())
        }
        fn set(&self, account: &str, value: &str) -> Result<(), String> {
            self.0.set(account, value)
        }
        fn delete(&self, account: &str) -> Result<(), String> {
            self.0.delete(account)
        }
    }

    #[tokio::test]
    async fn an_expired_token_waiting_for_revocation_is_not_deleted_first() {
        let f = fixture();
        signed_in(&f).await;
        f.refresh_ok.store(false, Ordering::SeqCst);
        f.account.invalidate_access_token().await;
        let _ = f.account.usage().await;
        assert_eq!(f.account.status().state, AccountState::Expired);
        assert!(f.account.forget_session().await.unwrap());
        let unreadable = HostedAccount::new(
            &f.dir,
            &f.server.origin,
            Arc::new(UnreadableBackend(f.secrets.clone())),
        )
        .unwrap();
        unreadable.finish_sign_out().await;
        // Still there for the revocation a later cleanup retries.
        assert_eq!(stored_tokens(&f).len(), 1);
        assert!(file(&f).contains("pending_revocations"));
    }

    #[tokio::test]
    async fn a_session_of_another_gateway_is_not_used() {
        let f = fixture();
        signed_in(&f).await;
        let other =
            HostedAccount::new(&f.dir, "https://reader.fazer.ai", f.secrets.clone()).unwrap();
        assert_eq!(other.status().state, AccountState::SignedOut);
        assert!(!other.is_listed());
        assert!(!other.status().custom_origin);
        assert_eq!(other.usage().await.unwrap_err(), HostedError::SignedOut);
    }

    #[tokio::test]
    async fn opens_the_portal_with_the_access_token() {
        let f = fixture();
        signed_in(&f).await;
        assert_eq!(
            f.account.portal_url().await.unwrap(),
            "https://billing.stripe.com/p/session/x"
        );
        let portal = f.server.recorded().pop().unwrap();
        assert_eq!(portal.header("authorization"), Some("Bearer at_0"));
    }

    #[tokio::test]
    async fn the_browser_page_says_how_the_sign_in_ended() {
        let f = fixture();
        let (open, page_shown) = browser_seeing("code=good");
        f.account
            .sign_in(open, &page(), "Mac", SIGN_IN_TIMEOUT)
            .await
            .unwrap();
        assert!(page_shown.await.unwrap().contains("Volte ao app."));

        let (open, page_shown) = browser_seeing("error=access_denied");
        let _ = f
            .account
            .sign_in(open, &page(), "Mac", SIGN_IN_TIMEOUT)
            .await;
        let shown = page_shown.await.unwrap();
        assert!(shown.contains("Tente de novo no app."), "{shown}");

        // A code the gateway refuses: the page does not claim success.
        let (open, page_shown) = browser_seeing("code=bad");
        let err = f
            .account
            .sign_in(open, &page(), "Mac", SIGN_IN_TIMEOUT)
            .await
            .unwrap_err();
        assert_eq!(err, HostedError::SignInTimedOut);
        assert!(page_shown.await.unwrap().contains("Tente de novo no app."));
    }

    #[tokio::test]
    async fn a_cancel_while_the_code_is_exchanged_leaves_no_session() {
        let f = Arc::new(fixture());
        let waiting = Arc::clone(&f);
        let task = tokio::spawn(async move {
            waiting
                .account
                .sign_in(browser("slow"), &page(), "Mac", SIGN_IN_TIMEOUT)
                .await
        });
        // Cancel once the exchange is under way.
        for _ in 0..200 {
            if f.server
                .paths()
                .iter()
                .any(|p| p == "POST /api/v1/auth/token")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        f.account.cancel_sign_in();
        assert_eq!(
            task.await.unwrap().unwrap_err(),
            HostedError::SignInCancelled
        );
        assert_eq!(f.account.status().state, AccountState::SignedOut);
        assert!(stored_tokens(&f).is_empty());
        // What the gateway issued is revoked.
        let revoke = f
            .server
            .recorded()
            .into_iter()
            .find(|r| r.path == "/api/v1/auth/revoke")
            .expect("revoked");
        assert!(revoke.body.contains("rdr_rt_0"));
    }

    #[tokio::test]
    async fn a_sign_out_during_the_exchange_wins() {
        let f = Arc::new(fixture());
        let waiting = Arc::clone(&f);
        let task = tokio::spawn(async move {
            waiting
                .account
                .sign_in(browser("slow"), &page(), "Mac", SIGN_IN_TIMEOUT)
                .await
        });
        for _ in 0..200 {
            if f.server
                .paths()
                .iter()
                .any(|p| p == "POST /api/v1/auth/token")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        f.account.sign_out().await.unwrap();
        assert!(task.await.unwrap().is_err());
        assert_eq!(f.account.status().state, AccountState::SignedOut);
        assert!(stored_tokens(&f).is_empty());
    }

    #[tokio::test]
    async fn a_route_that_refuses_a_fresh_token_expires_the_session() {
        let f = fixture();
        signed_in(&f).await;
        f.refuse_routes.store(true, Ordering::SeqCst);
        assert_eq!(
            f.account.usage().await.unwrap_err(),
            HostedError::SessionExpired
        );
        assert_eq!(f.account.status().state, AccountState::Expired);
    }

    #[tokio::test]
    async fn a_retry_never_crosses_to_another_session() {
        let f = fixture();
        signed_in(&f).await;
        let (token, account) = f.account.bound_access_token().await.unwrap();
        // Another sign-in replaced the session while a call was refused.
        signed_in(&f).await;
        assert_eq!(
            f.account
                .renew_after_rejection(&token, &account)
                .await
                .unwrap_err(),
            HostedError::SignedOut
        );
    }

    #[test]
    fn an_absurd_token_lifetime_does_not_overflow() {
        let at = renew_at(u64::MAX);
        assert!(at <= Instant::now() + MAX_TOKEN_LIFETIME);
    }

    #[tokio::test]
    async fn a_keychain_that_fails_on_write_revokes_what_was_issued() {
        let tmp = tempfile::tempdir().unwrap();
        let server = fake_gateway(Arc::new(std::sync::atomic::AtomicBool::new(true)));
        let account = HostedAccount::new(
            &tmp.path().join("x"),
            &server.origin,
            Arc::new(FailingBackend),
        )
        .unwrap();
        let _ = account
            .sign_in(browser("good"), &page(), "Mac", SIGN_IN_TIMEOUT)
            .await;
        assert!(server
            .paths()
            .iter()
            .any(|p| p == "POST /api/v1/auth/revoke"));
    }

    #[tokio::test]
    async fn a_sign_out_does_not_wait_for_a_renewal_in_flight() {
        let f = fixture();
        signed_in(&f).await;
        // A renewal holds the token mutex across its request.
        let _held = f.account.token.lock().await;
        let forgotten = tokio::time::timeout(Duration::from_secs(2), f.account.forget_session())
            .await
            .expect("sign-out waited for the token mutex");
        assert!(forgotten.unwrap());
        assert_eq!(f.account.status().state, AccountState::SignedOut);
    }

    #[test]
    fn an_invalid_account_file_is_moved_aside() {
        let f = fixture();
        std::fs::create_dir_all(&f.dir).unwrap();
        std::fs::write(f.dir.join(STATE_FILE), b"{not json \xff").unwrap();
        assert_eq!(f.account.status().state, AccountState::SignedOut);
        f.account.set_voice("ryan").unwrap();
        let moved = std::fs::read_dir(&f.dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("account.json.invalid-")
            });
        assert!(moved);
        assert_eq!(f.account.voice().as_deref(), Some("ryan"));
    }

    #[test]
    fn the_voice_survives_a_restart() {
        let f = fixture();
        f.account.set_voice("ryan").unwrap();
        let again = HostedAccount::new(&f.dir, &f.server.origin, f.secrets.clone()).unwrap();
        assert_eq!(again.voice().as_deref(), Some("ryan"));
        assert_eq!(again.status().voice.as_deref(), Some("ryan"));
    }
}
