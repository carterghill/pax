pub(crate) mod browser;
mod credentials;
#[cfg(test)]
pub(crate) use credentials::read_only as read_credentials_for_smoke_test;
pub mod discovery;
mod email;
pub(crate) mod interaction;
pub(super) mod password_change;
mod signup;
pub use signup::RegistrationError;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::authentication::SessionTokens;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::{Client, HttpError, RefreshTokenError, SessionMeta};
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, State};
use tokio::time::timeout;

use crate::{
    avatars::AvatarCache,
    crypto_store::{self, OpenMode},
    AppState,
};

use super::fmt_error_chain;
use super::pax_auth::{self, AccountMode, Descriptor, Enrollment};

pub(crate) const CREDENTIALS_FILENAME: &str = "credentials.json";
static CREDENTIALS_LOCK: Mutex<()> = Mutex::new(());
const PAX_SETUP_REQUIRED: &str = "Sign in with your password to finish encrypted account setup.";
const PAX_RECOVERY_REQUIRED: &str = "Sign in with your Pax password to restore encrypted history.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedSession {
    pub user_id: String,
    pub device_id: String,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
}

impl SavedSession {
    pub(super) fn from_client(client: &Client) -> Result<Self, String> {
        let meta = client.session_meta().ok_or("Missing session identity")?;
        let tokens = client.session_tokens().ok_or("Missing session tokens")?;
        Ok(Self {
            user_id: meta.user_id.to_string(),
            device_id: meta.device_id.to_string(),
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
        })
    }

    pub(crate) fn tokens(&self) -> SessionTokens {
        SessionTokens {
            access_token: self.access_token.clone(),
            refresh_token: self.refresh_token.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedCredentials {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) browser: Option<browser::BrowserSession>,
    pub homeserver: String,
    #[serde(default)]
    pub session: Option<SavedSession>,
    /// Relative path under app data dir for the Matrix SDK SQLite store.
    #[serde(default)]
    pub sqlite_store_dir: Option<String>,
    #[serde(default)]
    pub account_mode: AccountMode,
    #[serde(default)]
    pub pax_enrollment_pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reauthentication: Option<Reauthentication>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SessionEnd {
    SoftLogout,
    Revoked,
    AccountLocked,
}

impl SessionEnd {
    fn message(self) -> &'static str {
        match self {
            Self::SoftLogout => {
                "Your session expired. Sign in again to continue on this device."
            }
            Self::Revoked => "Your session ended. Sign in again to continue.",
            Self::AccountLocked => {
                "Your homeserver locked this account. You can sign in once it is unlocked."
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Reauthentication {
    user_id: String,
    device_id: String,
    reason: SessionEnd,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginDetails {
    homeserver: String,
    user_id: Option<String>,
    remember_me: bool,
    message: Option<&'static str>,
}

impl SavedCredentials {
    fn store_dir(&self) -> &str {
        self.sqlite_store_dir.as_deref().unwrap_or("matrix_store")
    }

    fn reusable_device(&self, home: &str) -> Option<(&str, &str)> {
        if self.homeserver.trim_end_matches('/') != home.trim_end_matches('/') {
            return None;
        }
        match (&self.reauthentication, &self.session) {
            (Some(ended), _) if ended.reason != SessionEnd::Revoked => {
                Some((&ended.user_id, &ended.device_id))
            }
            (None, Some(session)) => Some((&session.user_id, &session.device_id)),
            _ => None,
        }
    }

    fn user_id(&self) -> Option<&str> {
        self.reauthentication
            .as_ref()
            .map(|r| r.user_id.as_str())
            .or_else(|| self.session.as_ref().map(|s| s.user_id.as_str()))
    }

    fn login_details(&self, remember_me: bool) -> LoginDetails {
        LoginDetails {
            homeserver: self.homeserver.clone(),
            user_id: self.user_id().map(str::to_owned),
            remember_me,
            message: self.reauthentication.as_ref().map(|r| r.reason.message()),
        }
    }
}

fn credentials_path(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data dir: {e}"))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create app data dir: {e}"))?;
    Ok(dir.join(CREDENTIALS_FILENAME))
}

#[tauri::command]
pub async fn get_access_token(state: State<'_, Arc<AppState>>) -> Result<String, String> {
    let client = super::get_client(&state).await?;
    client
        .access_token()
        .ok_or_else(|| "No access token for the current session".to_string())
}

#[tauri::command]
pub async fn logout(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
    android_push_key: Option<String>,
) -> Result<(), String> {
    #[cfg(not(target_os = "android"))]
    let _ = android_push_key;
    let _operation = state.encryption.operation.lock().await;
    #[cfg(target_os = "android")]
    let _push_registration = super::push::android::REGISTRATION_LOCK.lock().await;
    #[cfg(target_os = "android")]
    let _cold_store = crate::call_notifications::android::COLD_STORE.lock().await;
    let client = state.client.lock().await.clone();
    let store_dir = state.session_store_dir.lock().await.clone();
    let mut remotely_signed_out = true;
    if let Some(client) = &client {
        // Publish the leave while the access token is still valid. A failed
        // request is covered by the session's delayed leave or lease expiry.
        let active_call = state.voice_room.lock().await.clone();
        if let Some(room_id) = active_call {
            let _ = timeout(
                Duration::from_secs(6),
                super::voice_matrix::disconnect_from_room(
                    &app,
                    &state,
                    &app.state::<crate::voice::VoiceManager>(),
                    room_id,
                ),
            ).await;
        }
        let backups = client.encryption().backups();
        if backups.are_enabled().await {
            let _ = timeout(Duration::from_secs(10), async {
                backups.wait_for_steady_state().await
            })
            .await;
        }
        // Stop sync before revoking the token to avoid racing a refresh.
        state.stop_sync_task().await;
        #[cfg(target_os = "android")]
        if let Ok(base) = app.path().app_data_dir() {
            let _ = timeout(
                Duration::from_secs(8),
                super::push::android::unregister(&base, client, android_push_key),
            )
            .await;
        }
        if let Some(user_id) = client.user_id() {
            let request = matrix_sdk::ruma::api::client::presence::set_presence::v3::Request::new(
                user_id.to_owned(),
                matrix_sdk::ruma::presence::PresenceState::Offline,
            );
            let _ = timeout(Duration::from_secs(3), client.send(request)).await;
        }
        remotely_signed_out = if client.oauth().client_id().is_some() {
            matches!(timeout(Duration::from_secs(8), client.oauth().logout()).await, Ok(Ok(_)))
        } else {
            match timeout(Duration::from_secs(8), client.matrix_auth().logout()).await {
                Ok(Ok(_)) => true,
                Ok(Err(error)) => {
                    log_refresh_failure(&error);
                    session_end(&error) == Some(SessionEnd::Revoked)
                }
                Err(_) => false,
            }
        };
    }
    let mut ended = None;
    if let (Some(client), Some(store_dir)) = (&client, store_dir) {
        if let Ok(session) = SavedSession::from_client(client) {
            let mode = *state.account_mode.lock().await;
            let credentials = ended_credentials(
                client.homeserver().to_string(),
                &session,
                store_dir,
                mode,
                SessionEnd::Revoked,
                None,
            );
            if let Err(error) = remember_session_end(&app, &credentials, &session) {
                log::error!("Could not record Matrix sign-out: {error}");
                // Removing an unreadable session does not require vault access.
                if let Err(error) = clear_saved_credentials(app.clone()) {
                    log::error!("Could not remove the saved login: {error}");
                }
            }
            ended = Some(credentials);
        }
    }
    drop(client);
    clear_local_session(&state, &app).await;
    *state.reauthentication.lock().await = ended.clone();
    if let Some(ended) = ended.as_ref() {
        discard_revoked_device(&app, ended)?;
    }
    clear_saved_credentials(app)?;
    state.reauthentication.lock().await.take();
    if remotely_signed_out {
        Ok(())
    } else {
        Err("Signed out on this device. Pax could not confirm sign-out with the homeserver.".into())
    }
}

async fn clear_local_session(state: &Arc<AppState>, app: &tauri::AppHandle) {
    state.audio_recording.lock().await.take();
    state.stop_sync_task().await;
    state.direct_calls.lock().await.clear();
    state.group_calls.lock().await.clear();
    state.matrix_voip.reset().await;
    state.notifications.reset();
    state.voice_presence.reset();
    state.attachments.reset().await;
    state.stop_heartbeat_loop();
    if let Ok(mut g) = state.voice_livekit_jwt_service_url.lock() {
        *g = None;
    }
    if let Ok(mut delayed_leave) = state.delayed_leave_id.lock() {
        delayed_leave.take();
    }
    if state.voice_room.lock().await.take().is_some() {
        app.state::<crate::voice::VoiceManager>().disconnect().await;
    }
    state.rtc_session.lock().unwrap().take();
    *state.client.lock().await = None;
    state.browser_login.store(false, std::sync::atomic::Ordering::Release);
    *state.session_store_dir.lock().await = None;
    state.avatars.reset(AvatarCache::Clear).await;
    super::unread::clear_unread_cache(state).await;
    if let Ok(mut active) = state.active_room.lock() {
        *active = None;
    }
    #[cfg(desktop)]
    super::notifications::desktop::dismiss_all(app);

    if let Err(error) = crate::app_badge::set_notification_count(app, 0, false) {
        log::warn!("[badge] failed to clear badge at sign-out: {error}");
    }
}

fn log_refresh_failure(error: &HttpError) {
    let HttpError::RefreshToken(RefreshTokenError::MatrixAuth(error)) = error else {
        return;
    };
    if let Some(response) = error.as_client_api_error() {
        log::warn!(
            "Matrix access token refresh failed (HTTP {})",
            response.status_code.as_u16()
        );
    } else {
        log::warn!("Matrix access token refresh failed (no usable HTTP response)");
    }
}

fn session_end(error: &HttpError) -> Option<SessionEnd> {
    let (error, refreshing) = match error {
        HttpError::RefreshToken(RefreshTokenError::MatrixAuth(error)) => (error.as_ref(), true),
        HttpError::RefreshToken(RefreshTokenError::OAuth(error)) => {
            use matrix_sdk::authentication::oauth::OAuthError;
            use oauth2::{basic::BasicErrorResponseType, RequestTokenError};
            return matches!(
                error.as_ref(),
                OAuthError::RefreshToken(RequestTokenError::ServerResponse(response))
                    if response.error() == &BasicErrorResponseType::InvalidGrant
            ).then_some(SessionEnd::Revoked);
        }
        _ => (error, false),
    };
    let response = error.as_client_api_error()?;
    match (response.status_code.as_u16(), response.error_kind()) {
        (401, Some(ErrorKind::UnknownToken(data))) if data.soft_logout => Some(SessionEnd::SoftLogout),
        (401, Some(ErrorKind::UnknownToken(_))) => Some(SessionEnd::Revoked),
        (401, Some(ErrorKind::UserLocked)) => Some(SessionEnd::AccountLocked),
        (401, Some(_)) if refreshing => Some(SessionEnd::Revoked),
        _ => None,
    }
}

fn ended_credentials(
    home: String,
    session: &SavedSession,
    store_dir: String,
    mode: AccountMode,
    reason: SessionEnd,
    browser: Option<browser::BrowserSession>,
) -> SavedCredentials {
    SavedCredentials {
        browser: browser.filter(|_| reason != SessionEnd::Revoked),
        homeserver: home,
        session: None,
        sqlite_store_dir: Some(store_dir),
        account_mode: mode,
        pax_enrollment_pending: false,
        reauthentication: Some(Reauthentication {
            user_id: session.user_id.clone(),
            device_id: session.device_id.clone(),
            reason,
        }),
    }
}

fn remember_session_end(
    app: &tauri::AppHandle,
    ended: &SavedCredentials,
    session: &SavedSession,
) -> Result<bool, String> {
    let path = credentials_path(app)?;
    let _guard = CREDENTIALS_LOCK.lock().map_err(|e| e.to_string())?;
    if credentials::read_locked(&path, crypto_store::session_key)?.is_some_and(|saved| {
        saved.homeserver.trim_end_matches('/') == ended.homeserver.trim_end_matches('/')
            && saved
                .session
                .is_some_and(|s| s.user_id == session.user_id && s.device_id == session.device_id)
    }) {
        write_credentials(&path, ended)?;
        return Ok(true);
    }
    Ok(false)
}

fn discard_revoked_device(app: &tauri::AppHandle, creds: &SavedCredentials) -> Result<(), String> {
    let Some(ended) = creds
        .reauthentication
        .as_ref()
        .filter(|ended| ended.reason == SessionEnd::Revoked)
    else {
        return Ok(());
    };
    let home = &creds.homeserver;
    let user_id = &ended.user_id;
    let device_id = &ended.device_id;
    let enrollment = pax_auth::read_enrollment(app, home, user_id).and_then(|record| {
        if let Some(mut record) = record.filter(|r| r.device_id.as_ref() == Some(device_id)) {
            // The account's authentication mode is still pinned after its device is gone.
            record.device_id = None;
            pax_auth::save_enrollment(app, &record)
        } else {
            Ok(())
        }
    });
    let conversion =
        super::account_conversion::discard_device_binding(app, home, user_id, device_id);
    let store = discard_session_store(
        &app_data_dir(app)?,
        creds.sqlite_store_dir.as_deref().unwrap_or("matrix_store"),
    );
    enrollment.and(conversion).and(store)
}

fn discard_session_store(base: &Path, store_dir: &str) -> Result<(), String> {
    use std::path::Component::Normal;
    let mut parts = Path::new(store_dir).components();
    let safe = match (parts.next(), parts.next(), parts.next()) {
        (Some(Normal(directory)), None, None) => directory == "matrix_store",
        (Some(Normal(parent)), Some(Normal(_)), None) => parent == "matrix_sessions",
        _ => false,
    };
    if !safe {
        return Err("Invalid Matrix session store path".into());
    }
    let path = base.join(store_dir);
    let canonical = match path.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "Could not locate the Matrix session store: {error}"
            ))
        }
    };
    let expected = base
        .canonicalize()
        .map_err(|e| e.to_string())?
        .join(store_dir);
    if canonical != expected {
        return Err("Invalid Matrix session store location".into());
    }
    std::fs::remove_dir_all(canonical)
        .map_err(|e| format!("Could not discard the Matrix session store: {e}"))
}

pub(super) fn handle_sync_session_error(
    error: &matrix_sdk::Error,
    state: &Arc<AppState>,
    app: &Arc<tauri::AppHandle>,
    client: &Client,
) -> bool {
    let matrix_sdk::Error::Http(error) = error else {
        return false;
    };
    log_refresh_failure(error);
    let Some(reason) = session_end(error) else {
        return false;
    };
    // Teardown joins the sync task, so it must run in a separate task.
    let (state, app, client) = (Arc::clone(state), Arc::clone(app), client.clone());
    tokio::spawn(async move {
        let _operation = state.encryption.operation.lock().await;
        #[cfg(target_os = "android")]
        let _cold_store = crate::call_notifications::android::COLD_STORE.lock().await;
        let active = state
            .client
            .lock()
            .await
            .as_ref()
            .and_then(|current| current.session_meta().zip(client.session_meta()))
            .is_some_and(|(current, ended)| std::ptr::eq(current, ended));
        if !active {
            return;
        }
        let (Ok(session), Some(store_dir)) = (
            SavedSession::from_client(&client),
            state.session_store_dir.lock().await.clone(),
        ) else {
            return;
        };
        let mode = *state.account_mode.lock().await;
        let method = state
            .browser_login
            .load(std::sync::atomic::Ordering::Acquire)
            .then(|| browser::BrowserSession::from_client(&client));
        let ended = ended_credentials(
            client.homeserver().to_string(),
            &session,
            store_dir,
            mode,
            reason,
            method,
        );
        let remembered = match remember_session_end(&app, &ended, &session) {
            Ok(remembered) => remembered,
            Err(error) => {
                log::error!("Could not clear invalidated Matrix credentials: {error}");
                false
            }
        };
        let details = ended.login_details(remembered);
        *state.reauthentication.lock().await = Some(ended.clone());
        drop(client);
        clear_local_session(&state, &app).await;
        if let Err(error) = discard_revoked_device(&app, &ended) {
            log::error!("Failed to discard invalidated Matrix device: {error}");
        }
        let _ = app.emit("session-ended", details);
    });
    true
}

// Run before fallible sync/recovery. A non-remembered login must never leave
// a pending token on disk, even if recovery fails or Pax exits mid-setup.
fn stage_password_session(
    path: &Path,
    homeserver: &str,
    session: &SavedSession,
    store_dir: &str,
    account_mode: AccountMode,
    persist_session: bool,
) -> Result<(), String> {
    if !persist_session {
        return clear_credentials_at(path);
    }
    let creds = SavedCredentials {
        browser: None,
        homeserver: homeserver.to_owned(),
        session: Some(session.clone()),
        sqlite_store_dir: Some(store_dir.to_owned()),
        account_mode,
        pax_enrollment_pending: account_mode == AccountMode::Pax,
        reauthentication: None,
    };
    let _guard = CREDENTIALS_LOCK.lock().map_err(|e| e.to_string())?;
    write_credentials(path, &creds)
}

pub(super) fn save_client_session(
    app: &tauri::AppHandle,
    client: &Client,
    store_dir: &str,
    account_mode: AccountMode,
) -> Result<(), String> {
    save_session(app, client, store_dir, account_mode, None)
}

fn save_session(
    app: &tauri::AppHandle,
    client: &Client,
    store_dir: &str,
    account_mode: AccountMode,
    browser: Option<browser::BrowserSession>,
) -> Result<(), String> {
    let path = credentials_path(app)?;
    let _guard = CREDENTIALS_LOCK.lock().map_err(|e| e.to_string())?;
    write_credentials(
        &path,
        &SavedCredentials {
            browser,
            homeserver: client.homeserver().to_string(),
            session: Some(SavedSession::from_client(client)?),
            sqlite_store_dir: Some(store_dir.to_owned()),
            account_mode,
            pax_enrollment_pending: false,
            reauthentication: None,
        },
    )
}

fn write_credentials(path: &Path, creds: &SavedCredentials) -> Result<(), String> {
    credentials::write_locked(path, creds, crypto_store::session_key)
}

/// Persist just the homeserver URL before login.
#[tauri::command]
pub fn save_credentials(app: tauri::AppHandle, homeserver: String) -> Result<(), String> {
    let path = credentials_path(&app)?;
    let creds = SavedCredentials {
        browser: None,
        homeserver,
        session: None,
        sqlite_store_dir: None,
        account_mode: AccountMode::Matrix,
        pax_enrollment_pending: false,
        reauthentication: None,
    };
    let _guard = CREDENTIALS_LOCK.lock().map_err(|e| e.to_string())?;
    write_credentials(&path, &creds)
}

pub(super) fn read_credentials(app: &tauri::AppHandle) -> Result<Option<SavedCredentials>, String> {
    read_credentials_at(&credentials_path(app)?)
}

async fn previous_credentials(
    state: &AppState,
    app: &tauri::AppHandle,
) -> Result<Option<SavedCredentials>, String> {
    // A session without "remember me" can still be resumed in this process.
    if let Some(ended) = state.reauthentication.lock().await.clone() {
        return Ok(Some(ended));
    }
    read_credentials(app)
}

pub(crate) fn read_credentials_at(path: &Path) -> Result<Option<SavedCredentials>, String> {
    let _guard = CREDENTIALS_LOCK.lock().map_err(|e| e.to_string())?;
    credentials::discard_unfinished_writes(path)?;
    credentials::read_locked(path, crypto_store::session_key)
}

#[tauri::command]
pub fn clear_saved_credentials(app: tauri::AppHandle) -> Result<(), String> {
    clear_credentials_at(&credentials_path(&app)?)
}

fn clear_credentials_at(path: &Path) -> Result<(), String> {
    let _guard = CREDENTIALS_LOCK.lock().map_err(|e| e.to_string())?;
    match std::fs::remove_file(path) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(format!("Failed to remove credentials: {e}")),
    }
    credentials::discard_unfinished_writes(path)
}

pub(crate) fn persist_refreshed_tokens(
    client: &Client,
    path: std::path::PathBuf,
    saved: &SavedSession,
) -> Result<(), String> {
    persist_refreshed_tokens_with(client, path, saved, crypto_store::session_key)
}

fn persist_refreshed_tokens_with(
    client: &Client,
    path: std::path::PathBuf,
    saved: &SavedSession,
    load: credentials::LoadKey,
) -> Result<(), String> {
    if saved.refresh_token.is_none() {
        return Ok(());
    }
    let previous = Mutex::new(saved.access_token.clone());
    client
        .set_session_callbacks(
            Box::new(|_| Err("Matrix sessions are restored explicitly".into())),
            Box::new(move |client| {
                log::info!("Matrix access token refreshed successfully");
                let _guard = CREDENTIALS_LOCK.lock().map_err(|e| e.to_string())?;
                let mut previous = previous.lock().map_err(|e| e.to_string())?;
                let updated = SavedSession::from_client(&client)?;
                // A request from a replaced client can still finish refreshing.
                // Write only if the file still contains this client's previous token.
                credentials::read_and_update_locked(&path, load, |creds| {
                    if creds.homeserver.trim_end_matches('/')
                        == client.homeserver().as_str().trim_end_matches('/')
                        && creds.session.as_ref().is_some_and(|saved| {
                            saved.user_id == updated.user_id
                                && saved.device_id == updated.device_id
                                && saved.access_token == *previous
                        })
                    {
                        creds.session = Some(updated.clone());
                        return true;
                    }
                    false
                })?;
                *previous = updated.access_token;
                Ok(())
            }),
        )
        .map_err(|e| format!("Could not set up session refresh: {e}"))
}

/* ------------------------------------------------------------------ */
/*  Login / Register / Restore                                         */
/* ------------------------------------------------------------------ */

/// A soft logout removes tokens, but the original device still holds room keys.
/// Only the newly authenticated client may use the network during recovery.
async fn transfer_previous_room_keys(
    base: &Path,
    new_client: &Client,
    new_store_dir: &str,
    live_previous: Option<Client>,
    saved: Option<SavedCredentials>,
) -> Result<(), String> {
    use super::history_backup::WorkingArchive;
    use matrix_sdk_crypto::store::CryptoStore;
    use zeroize::Zeroizing;

    let meta = new_client.session_meta().ok_or("Missing account ID")?;
    let home = new_client.homeserver();
    let previous = saved.as_ref().and_then(|creds| {
        let (user, device) = creds.reusable_device(home.as_str())?;
        (user == meta.user_id.as_str()).then_some((creds.store_dir(), device))
    });
    if previous.is_some_and(|(dir, _)| dir == new_store_dir)
        || saved.as_ref().and_then(|c| c.reauthentication.as_ref())
            .is_some_and(|ended| ended.reason == SessionEnd::Revoked)
    {
        return Ok(());
    }

    let passphrase = Zeroizing::new(format!("{}{}", uuid::Uuid::new_v4(), uuid::Uuid::new_v4()));
    if let Some(old) = live_previous.filter(|old| {
        old.user_id() == new_client.user_id()
            && old.homeserver() == home
            && old.device_id() != new_client.device_id()
    }) {
        let archive = WorkingArchive::new(base)?;
        return transfer_room_keys_between_clients(&old, new_client, &archive.path, &passphrase)
            .await
            .map_err(|e| format!("Could not transfer your previous encryption keys. Your original store has been kept: {e}"));
    }

    let Some((dir, device)) = previous else {
        return Ok(());
    };
    let root = crypto_store::session_path(base, dir)?;
    // A saved login may predate the creation of its first store. A soft
    // logout, on the other hand, must never silently lose its recovery path.
    if saved.as_ref().is_some_and(|c| c.reauthentication.is_none()) && !root.exists() {
        return Ok(());
    }
    let store = crypto_store::existing_device(base, &root, meta.user_id.as_str(), device).await?;
    let sessions = store
        .get_inbound_group_sessions()
        .await
        .map_err(|_| "Could not read the original device's room keys.")?;
    if sessions.is_empty() {
        return Ok(());
    }
    let mut keys = Vec::with_capacity(sessions.len());
    for session in sessions {
        keys.push(session.export().await);
    }

    // Use the SDK's encrypted archive format without restoring an expired
    // session or starting any network or identity tasks for the source device.
    let secret = passphrase.clone();
    let encrypted = tokio::task::spawn_blocking(move || {
        matrix_sdk_crypto::encrypt_room_key_export(&keys, &secret, 500_000)
    })
    .await
    .map_err(|_| "Room key transfer was interrupted.")?
    .map_err(|_| "Could not export the original device's room keys.")?;
    let archive = WorkingArchive::new(base)?;
    tokio::fs::write(&archive.path, encrypted)
        .await
        .map_err(|_| "Could not write the temporary encrypted archive.")?;
    new_client
        .encryption()
        .import_room_keys(archive.path.clone(), &passphrase)
        .await
        .map_err(|_| "Could not transfer your previous encryption keys. Your original store has been kept.")?;
    Ok(())
}

async fn transfer_room_keys_between_clients(
    previous: &Client,
    next: &Client,
    path: &std::path::Path,
    passphrase: &str,
) -> Result<(), String> {
    if previous.user_id().is_none()
        || previous.user_id() != next.user_id()
        || previous.homeserver() != next.homeserver()
    {
        return Err(
            "Encryption keys can only be transferred between sessions of the same account.".into(),
        );
    }
    previous
        .encryption()
        .export_room_keys(path.to_owned(), passphrase, |_| true)
        .await
        .map_err(|e| fmt_error_chain(&e))?;
    next.encryption()
        .import_room_keys(path.to_owned(), passphrase)
        .await
        .map_err(|e| fmt_error_chain(&e))?;
    Ok(())
}

fn app_data_dir(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    app.path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data dir: {e}"))
}

fn sqlite_path_for_restore(
    app: &tauri::AppHandle,
    creds: &SavedCredentials,
) -> Result<std::path::PathBuf, String> {
    let base = app_data_dir(app)?;
    crypto_store::session_path(
        &base,
        creds.sqlite_store_dir.as_deref().unwrap_or("matrix_store"),
    )
}

fn reusable_login_store(
    creds: &SavedCredentials,
    homeserver: &str,
    username: &str,
) -> Option<(String, String)> {
    let (user, device) = creds.reusable_device(homeserver)?;
    let user_id = matrix_sdk::ruma::UserId::parse(user).ok()?;
    let username = username.trim();
    if username != user_id.as_str() && username != user_id.localpart() {
        return None;
    }
    Some((creds.store_dir().to_owned(), device.to_owned()))
}

/// Keep foreground, recovery and background clients on the same privacy and TLS settings.
pub(crate) fn client_builder() -> Result<matrix_sdk::ClientBuilder, String> {
    let builder = Client::builder()
        // Only share room keys with devices cross-signed by their owner's identity.
        // Let the SDK recheck recipients and rotate overshared sessions on send.
        .with_room_key_recipient_strategy(matrix_sdk_crypto::CollectStrategy::IdentityBasedStrategy)
        .with_enable_share_history_on_invite(false);

    // reqwest 0.13 defaults to a JVM verifier on Android. Use the bundled
    // Mozilla roots as before, including for cold notification starts.
    #[cfg(target_os = "android")]
    let builder = {
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|cert| reqwest13::Certificate::from_der(cert.as_ref()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "Could not load the bundled Matrix TLS certificates.")?;
        builder
            .disable_built_in_root_certificates()
            .add_root_certificates(roots)
    };
    Ok(builder)
}

/// Build a matrix-sdk Client with automatic retries for transient failures
/// (DNS hiccups, brief network outages). Tries up to 3 times with increasing
/// delays before giving up.
async fn build_client_for_mode(
    homeserver: &str,
    store: matrix_sdk::config::StoreConfig,
    mode: AccountMode,
    auto_enable_backups: bool,
) -> Result<Client, String> {
    let mut last_err = String::new();
    for attempt in 0u64..3 {
        match client_builder()?
            .homeserver_url(homeserver)
            .store_config(store.clone())
            .handle_refresh_tokens()
            .with_encryption_settings(EncryptionSettings {
                // Pax must recover the existing identity before doing anything
                // that could create or replace server-side encryption state.
                auto_enable_cross_signing: mode == AccountMode::Matrix,
                auto_enable_backups,
                // Fetch keys as rooms are read, rather than downloading an
                // unbounded account-wide archive in one response.
                backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
            })
            .build()
            .await
        {
            Ok(c) => return Ok(c),
            Err(e) => {
                last_err = format!("Failed to create client: {}", fmt_error_chain(&e));
                log::warn!(
                    "build_client attempt {}/3 failed: {}",
                    attempt + 1,
                    last_err
                );
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_millis(500 * (attempt + 1))).await;
                }
            }
        }
    }
    Err(format!("{} (retried 3 times)", last_err))
}

#[derive(Debug)]
pub(super) enum PasswordLoginError {
    Rejected,
    Other(String),
}
impl PasswordLoginError {
    pub(super) fn message(self) -> String {
        match self {
            Self::Rejected => "Incorrect username or password.".into(),
            Self::Other(message) => message,
        }
    }

    fn matrix_message(self) -> String {
        match self {
            Self::Rejected => {
                "The homeserver rejected your standard Matrix username or password.".into()
            }
            other => other.message(),
        }
    }
}

// Conversion resumption needs to distinguish credential rejection from
// timeouts, malformed responses and rate limits.
pub(super) async fn request_password_session(
    http: &reqwest::Client,
    home: &str,
    user: &str,
    credential: &str,
    device: Option<&str>,
) -> Result<SavedSession, PasswordLoginError> {
    let mut body = serde_json::json!({
        "type": "m.login.password", "identifier": { "type": "m.id.user", "user": user },
        "password": credential, "initial_device_display_name": "Pax", "refresh_token": true,
    });
    if let Some(device) = device {
        body["device_id"] = device.into();
    }
    let response = http
        .post(format!(
            "{}/_matrix/client/v3/login",
            home.trim_end_matches('/')
        ))
        .timeout(Duration::from_secs(30))
        .json(&body)
        .send()
        .await
        .map_err(|_| {
            PasswordLoginError::Other(
                "Could not contact the homeserver. Check your connection and try again.".into(),
            )
        })?;
    let status = response.status();
    let value: serde_json::Value = response.json().await.map_err(|_| {
        PasswordLoginError::Other("Invalid sign-in response from the homeserver.".into())
    })?;
    if status.as_u16() == 403 && value["errcode"] == "M_FORBIDDEN" {
        // Only log the status, never credentials, response bodies or tokens.
        log::info!("login: password authentication rejected (HTTP 403)");
        return Err(PasswordLoginError::Rejected);
    }
    if !status.is_success() {
        // Do not echo server-controlled error text which could contain secrets.
        return Err(PasswordLoginError::Other(if status.as_u16() == 429 {
            "Too many sign-in attempts. Wait a moment and try again.".into()
        } else {
            format!("The homeserver could not complete sign-in (HTTP {status}).")
        }));
    }
    session_from_response(&value).map_err(PasswordLoginError::Other)
}

fn session_from_response(value: &serde_json::Value) -> Result<SavedSession, String> {
    let field = |name| {
        value[name]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "Incomplete authentication response from the homeserver.".to_string())
    };
    let user_id = field("user_id")?;
    matrix_sdk::ruma::UserId::parse(&user_id)
        .map_err(|_| "Invalid account ID in authentication response")?;
    Ok(SavedSession {
        user_id,
        device_id: field("device_id")?,
        access_token: field("access_token")?,
        refresh_token: value["refresh_token"]
            .as_str()
            .filter(|token| !token.is_empty())
            .map(str::to_owned),
    })
}

/// Registration UIAA always receives the actual Matrix credential, never a
/// Pax account's memorable password. Unsupported challenges fail explicitly.
#[cfg(test)]
pub(super) async fn submit_registration(
    http: &reqwest::Client, home: &str, username: &str, credential: &str, token: &str,
) -> Result<SavedSession, String> {
    register_with_steps(None, http, home, username, credential, token).await
}

async fn register_with_steps(
    app: Option<&tauri::AppHandle>,
    http: &reqwest::Client,
    home: &str,
    username: &str,
    credential: &str,
    token: &str,
) -> Result<SavedSession, String> {
    let url = format!("{}/_matrix/client/v3/register", home.trim_end_matches('/'));
    let mut body = serde_json::json!({ "username": username, "password": credential, "initial_device_display_name": "Pax", "refresh_token": true });
    let mut active_session = None;
    for _ in 0..16 {
        let response = http.post(&url).timeout(Duration::from_secs(30)).json(&body).send().await
            .map_err(|_| "Registration could not reach the homeserver. If the account was created, sign in with the same password to finish setup.")?;
        let status = response.status();
        let challenge: serde_json::Value = response
            .json()
            .await
            .map_err(|_| "Invalid registration response")?;
        if status.is_success() {
            return session_from_response(&challenge);
        }
        if status.as_u16() != 401 {
            return Err(match challenge["errcode"].as_str() {
                Some("M_USER_IN_USE") => {
                    "This username is already registered. Sign in or choose another username."
                        .into()
                }
                Some("M_INVALID_USERNAME") => {
                    "This username is not allowed by the homeserver.".into()
                }
                Some("M_WEAK_PASSWORD") => {
                    "The homeserver did not accept this account password.".into()
                }
                Some("M_FORBIDDEN") => {
                    "This homeserver has disabled registration or rejected this signup.".into()
                }
                _ => format!("Registration failed (HTTP {status})."),
            });
        }
        let session = challenge["session"]
            .as_str()
            .ok_or("Missing registration authentication session")?;
        if active_session.get_or_insert_with(|| session.to_owned()) != session {
            return Err("The registration session expired. Please start again.".into());
        }
        body["auth"] = interaction::registration_auth(
            app, home.trim_end_matches('/'), &challenge, token, body["auth"]["type"].as_str(),
        ).await?;
    }
    Err("Registration did not complete. Start again or contact the homeserver administrator.".into())
}

async fn stop_previous_session(state: &AppState) {
    state.stop_sync_task().await;
    state.direct_calls.lock().await.clear();
    state.group_calls.lock().await.clear();
    state.matrix_voip.reset().await;
    state.notifications.reset();
    state.voice_presence.reset();
    state.attachments.reset().await;
    *state.client.lock().await = None;
}

pub(super) async fn restore_authenticated_client(
    app: &tauri::AppHandle,
    home: &str,
    session: &SavedSession,
    rel: &str,
    mode: AccountMode,
    store_mode: OpenMode,
    browser_session: Option<&browser::BrowserSession>,
) -> Result<Client, String> {
    let base = app_data_dir(app)?;
    let root = crypto_store::session_path(&base, rel)?;
    if store_mode == OpenMode::Migrate && crypto_store::has_legacy_store(&root)? {
        super::account_conversion::check_store_migration(app, home, session).await?;
        progress(app, "Protecting your local encryption store…");
    }
    let store = if store_mode == OpenMode::Existing {
        let crypto = crypto_store::existing_device(
            &base, &root, &session.user_id, &session.device_id,
        ).await?;
        crypto_store::config_with_crypto(&root, crypto).await?
    } else {
        crypto_store::config(&base, &root, store_mode).await?
    };
    let backup_pref = if mode == AccountMode::Matrix {
        super::encryption::fetch_key_backup_preference(home, &session.user_id, &session.access_token).await
    } else {
        None
    };
    let auto_enable_backups =
        super::encryption::auto_enable_backups_for_mode(mode, backup_pref);
    let client = build_client_for_mode(home, store, mode, auto_enable_backups).await?;
    persist_refreshed_tokens(&client, credentials_path(app)?, session)?;
    browser::restore(&client, session, browser_session).await.map_err(|_| {
        "Could not open the encryption store. The original files have been preserved."
    })?;
    // Capture the existing device's cached identity before sync or recovery
    // imports the current signing keys from the homeserver.
    if let Err(error) = super::encryption::identity::current(app, &client).await {
        log::warn!("Could not remember the cached encryption identity: {error}");
    }
    Ok(client)
}

pub(super) async fn initial_sync(client: &Client) -> Result<(), String> {
    let mut recency = super::room_recency::RoomRecency::open(client).await;
    let (response, _) = timeout(
        Duration::from_secs(30),
        crate::room_relationships::SpaceChildSync::default().sync_once(
            client,
            SyncSettings::default()
                .set_presence(matrix_sdk::ruma::presence::PresenceState::Offline),
        ),
    )
    .await
    .map_err(|_| "Initial sync timed out. Sign in again to continue.".to_string())?
    .map_err(|_| "Initial sync failed. Check your connection and sign in again.".to_string())?;
    recency.record_sync(&response).await;
    Ok(())
}

async fn install_session(
    state: &AppState,
    client: Client,
    mode: AccountMode,
    store_dir: String,
    browser_login: bool,
    avatar_cache: AvatarCache,
) -> Result<String, String> {
    state.browser_login.store(browser_login, std::sync::atomic::Ordering::Release);
    let user = client.user_id().ok_or("Missing account ID")?.to_string();
    state.avatars.reset(avatar_cache).await;
    *state.account_mode.lock().await = mode;
    *state.session_store_dir.lock().await = Some(store_dir);
    *state.client.lock().await = Some(client);
    state.reauthentication.lock().await.take();
    state.notifications.start_session();
    state.voice_presence.start_session();
    state.attachments.start_session();
    *state.sync_running.lock().await = false;
    Ok(user)
}

fn progress(app: &tauri::AppHandle, message: &str) {
    let _ = app.emit("auth-progress", message);
}

#[tauri::command]
pub async fn register(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
    homeserver: String,
    username: String,
    password: String,
    account_mode: Option<AccountMode>,
    server_name: Option<String>,
    persist_session: bool,
) -> Result<String, RegistrationError> {
    let _operation = state.encryption.operation.lock().await;
    #[cfg(target_os = "android")]
    let _cold_store = crate::call_notifications::android::COLD_STORE.lock().await;
    let password = zeroize::Zeroizing::new(password);
    let homeserver = discovery::destination(&homeserver, &state.auth_config)?;
    let registration_token = state.auth_config.default_homeserver.as_ref()
        .and(state.auth_config.registration_token.as_deref()).unwrap_or_default();
    let mode = account_mode.unwrap_or(AccountMode::Pax);
    if username.is_empty() || password.is_empty() {
        return Err("Username and password are required.".into());
    }
    let rel = format!("matrix_sessions/pw_{}", uuid::Uuid::new_v4());
    if mode == AccountMode::Matrix {
        progress(&app, "Creating account…");
        let session = register_with_steps(
            Some(&app),
            &state.http_client,
            &homeserver,
            &username,
            &password,
            registration_token,
        )
        .await?;
        stop_previous_session(&state).await;
        stage_password_session(
            &credentials_path(&app)?,
            &homeserver,
            &session,
            &rel,
            mode,
            persist_session,
        )?;
        let client =
            restore_authenticated_client(&app, &homeserver, &session, &rel, mode, OpenMode::Migrate, None)
                .await?;
        initial_sync(&client).await?;
        // Explicit standard markers are helpful, but legacy servers without
        // custom profile support remain fully usable.
        if pax_auth::check_profile_support(&state.http_client, &homeserver)
            .await
            .is_ok()
        {
            let _ = pax_auth::publish(
                &state.http_client,
                &client,
                &Descriptor::new(&session.user_id, mode, true),
            )
            .await;
        }
        if persist_session {
            save_client_session(&app, &client, &rel, mode)?;
        }
        return Ok(install_session(&state, client, mode, rel, false, AvatarCache::Clear).await?);
    }
    pax_auth::ensure_trusted(&homeserver, &state.auth_config)?;
    if password.chars().count() < 12 {
        return Err(
            "Use at least 12 characters for your Pax password. A few unrelated words work well."
                .into(),
        );
    }
    progress(&app, "Checking homeserver…");
    pax_auth::check_profile_support(&state.http_client, &homeserver).await?;
    let user = pax_auth::resolved_account(&state, &homeserver, &username, server_name.as_deref()).await?;
    let existing = pax_auth::password_enrollment(&app, &homeserver, &user)?;
    if existing.as_ref().is_some_and(|e| e.registered || e.ready) {
        return Err(
            "This account was already created. Sign in with the same password to continue setup."
                .into(),
        );
    }
    progress(&app, "Protecting your password…");
    let keys = pax_auth::derive(&user, &password).await?;
    progress(&app, "Creating account…");
    let session = register_with_steps(
        Some(&app),
        &state.http_client,
        &homeserver,
        &username,
        &keys.credential,
        registration_token,
    )
    .await?;
    let record = signup::registered(&homeserver, &user, &session, rel);
    if record.mapped_signup.is_some()
        && (pax_auth::read_enrollment(&app, &homeserver, &record.user_id)?
            .is_some_and(|r| r.registered || r.ready)
            || super::account_conversion::read_journal(&app, &homeserver, &record.user_id)?.is_some())
    {
        return Err(format!(
            "The server returned an existing account ({}). Pax preserved its setup. Contact the homeserver administrator.",
            record.user_id
        ).into());
    }
    let assigned = record.user_id.clone();
    let created = |message: String| RegistrationError::Created {
        user_id: assigned.clone(),
        message,
    };
    // Persist the actual account and original device before deriving its
    // permanent credential or attempting any further network operation.
    pax_auth::save_enrollment(&app, &record).map_err(created)?;
    signup::finish(
        &state, &app, record, session, signup::Credential::Registration(keys),
        &password, persist_session, server_name.as_deref(),
    ).await.map_err(created)
}

pub(super) struct PasswordAuthentication {
    pub session: SavedSession,
    pub mode: AccountMode,
    pub keys: Option<pax_auth::PaxKeys>,
    pub descriptor: Option<Descriptor>,
}

#[derive(Clone, Copy)]
pub(super) enum ProfileUse {
    SignIn,
    Restore,
    PasswordVerification,
}

async fn discover_sign_in(
    http: &reqwest::Client,
    home: &str,
    user: &str,
    pinned: bool,
    purpose: ProfileUse,
) -> Result<Option<Descriptor>, String> {
    // Keep restricted profiles blocked for separate password challenges.
    // A readable profile with no marker is handled by the caller.
    let descriptor = match pax_auth::discover(http, home, user).await {
        Ok(d) => d,
        Err(pax_auth::DiscoveryError::NoPublicProfile)
            if pinned || matches!(purpose, ProfileUse::SignIn | ProfileUse::Restore) =>
        {
            None
        }
        Err(pax_auth::DiscoveryError::Unavailable(_)) if pinned => None,
        Err(pax_auth::DiscoveryError::Unavailable(_)) if matches!(purpose, ProfileUse::Restore) => {
            return Err(RESTORE_UNAVAILABLE.into());
        }
        Err(e) => return Err(e.into()),
    };
    if descriptor.as_ref().is_some_and(|d| d.state == "converting") {
        return Err(super::account_conversion::PENDING_MESSAGE.into());
    }
    if pinned
        && descriptor
            .as_ref()
            .is_some_and(|d| d.mode == AccountMode::Matrix)
    {
        return Err("This account's sign-in settings changed unexpectedly. Pax has kept your password private. Check with your homeserver administrator.".into());
    }
    Ok(descriptor)
}

/// Poll the one-shot prompt only when neither the profile nor a local pin
/// identifies the method. Never retry one method with the other's password.
pub(super) async fn password_mode(
    http: &reqwest::Client,
    home: &str,
    user: &str,
    pinned: bool,
    purpose: ProfileUse,
    prompt: impl std::future::Future<Output = Result<String, String>>,
) -> Result<(AccountMode, Option<Descriptor>), String> {
    let descriptor = discover_sign_in(http, home, user, pinned, purpose).await?;
    if matches!(purpose, ProfileUse::PasswordVerification)
        && descriptor.as_ref().is_some_and(|d| d.state == "pending")
    {
        return Err(PAX_SETUP_REQUIRED.into());
    }
    let mode = if pinned {
        AccountMode::Pax
    } else if let Some(descriptor) = &descriptor {
        descriptor.mode
    } else {
        match prompt.await?.as_str() {
            "pax-password" => AccountMode::Pax,
            "send-matrix-password" => AccountMode::Matrix,
            _ => return Err("Choose a sign-in method to continue.".into()),
        }
    };
    Ok((mode, descriptor))
}

pub(super) async fn authenticate_password(
    http: &reqwest::Client,
    home: &str,
    user: &str,
    matrix_identifier: &str,
    password: &str,
    device: Option<&str>,
    config: &crate::AuthConfig,
    pinned: bool,
    prompt: impl std::future::Future<Output = Result<String, String>>,
) -> Result<PasswordAuthentication, String> {
    let (mode, descriptor) =
        password_mode(http, home, user, pinned, ProfileUse::SignIn, prompt).await?;
    log::info!("login: account={user}, mode={mode:?}, local_pax_pin={pinned}");
    let (session, keys) = match mode {
        AccountMode::Matrix => (
            request_password_session(http, home, matrix_identifier, password, device)
                .await
                .map_err(PasswordLoginError::matrix_message)?,
            None,
        ),
        AccountMode::Pax => {
            pax_auth::ensure_trusted(home, config)?;
            let keys = pax_auth::derive(user, password).await?;
            let session = request_password_session(http, home, user, &keys.credential, device)
                .await
                .map_err(PasswordLoginError::message)?;
            (session, Some(keys))
        }
    };
    validate_password_session(&session, user, device)?;
    Ok(PasswordAuthentication {
        session,
        mode,
        keys,
        descriptor,
    })
}

fn validate_password_session(
    session: &SavedSession,
    user: &str,
    device: Option<&str>,
) -> Result<(), String> {
    if session.user_id != user {
        return Err(
            "The homeserver authenticated a different account. Sign-in was stopped.".into(),
        );
    }
    if device.is_some_and(|device| device != session.device_id) {
        return Err("The homeserver returned a different device. Your original encryption store has been preserved.".into());
    }
    Ok(())
}

#[tauri::command]
pub async fn login(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
    homeserver: String,
    username: String,
    password: String,
    persist_session: bool,
    server_name: Option<String>,
) -> Result<String, String> {
    let homeserver = discovery::destination(&homeserver, &state.auth_config)?;
    let _operation = state.encryption.operation.lock().await;
    #[cfg(target_os = "android")]
    let _cold_store = crate::call_notifications::android::COLD_STORE.lock().await;
    let password = zeroize::Zeroizing::new(password);
    let previous_credentials = previous_credentials(&state, &app).await?;
    let previous_client = state.client.lock().await.clone();
    let reusable = previous_credentials
        .as_ref()
        .and_then(|c| reusable_login_store(c, &homeserver, &username));
    let user = if reusable.is_some() {
        previous_credentials
            .as_ref()
            .and_then(SavedCredentials::user_id)
            .ok_or("Missing device account")?
            .to_owned()
    } else {
        pax_auth::resolved_account(&state, &homeserver, &username, server_name.as_deref()).await?
    };
    let record = pax_auth::password_enrollment(&app, &homeserver, &user)?;
    if super::account_conversion::read_journal(&app, &homeserver, &user)?
        .is_some_and(|j| !j.record.complete)
    {
        return Err(super::account_conversion::PENDING_MESSAGE.into());
    }
    let pinned = record.as_ref().is_some_and(|e| e.registered || e.ready)
        || previous_credentials
            .as_ref()
            .is_some_and(|c| c.account_mode == AccountMode::Pax && reusable.is_some());
    let revoked = previous_credentials.as_ref().is_some_and(|creds| {
        creds.homeserver.trim_end_matches('/') == homeserver.trim_end_matches('/')
            && creds
                .reauthentication
                .as_ref()
                .is_some_and(|ended| ended.reason == SessionEnd::Revoked && ended.user_id == user)
    });
    if let Some(pending) = record.as_ref().filter(|r| {
        r.mapped_signup.as_ref().is_some_and(|m| m.credential_pending)
    }) {
        if revoked {
            return Err("The original signup device was revoked. Contact your homeserver administrator.".into());
        }
        let (session, credential) = signup::resume(
            &state.http_client, pending, &password, server_name.as_deref(), &state.auth_config,
        ).await?;
        return signup::finish(
            &state, &app, pending.clone(), session, credential,
            &password, persist_session, server_name.as_deref(),
        ).await;
    }
    let reusable = reusable
        .or_else(|| {
            record.as_ref().filter(|_| !revoked).and_then(|r| {
                r.device_id
                    .as_ref()
                    .map(|d| (r.store_dir.clone(), d.clone()))
            })
        })
        .filter(|(rel, device)| {
            app_data_dir(&app).is_ok_and(|base| base.join(rel).exists())
                || record.as_ref().is_some_and(|r| {
                    r.registered
                        && !r.ready
                        && &r.store_dir == rel
                        && r.device_id.as_ref() == Some(device)
                })
        });
    progress(&app, "Unlocking your account…");
    let PasswordAuthentication {
        session,
        mode,
        keys,
        descriptor,
    } = authenticate_password(
        &state.http_client,
        &homeserver,
        &user,
        username.trim(),
        &password,
        reusable.as_ref().map(|(_, d)| d.as_str()),
        &state.auth_config,
        pinned,
        interaction::ask(
            &app,
            "passwordMode",
            serde_json::json!({"userId": user, "homeserver": homeserver}),
        ),
    )
    .await?;
    let rel = reusable
        .as_ref()
        .map(|(r, _)| r.clone())
        .unwrap_or_else(|| format!("matrix_sessions/pw_{}", uuid::Uuid::new_v4()));
    let local_setup = record.as_ref().is_some_and(|r| {
        r.registered
            && !r.ready
            && r.store_dir == rel
            && r.device_id.as_deref() == Some(session.device_id.as_str())
    });
    let mut pin = if mode == AccountMode::Pax {
        let mut pin = record.unwrap_or(Enrollment {
            user_id: user.clone(),
            homeserver: homeserver.clone(),
            store_dir: rel.clone(),
            device_id: Some(session.device_id.clone()),
            mapped_signup: None,
            registered: false,
            ready: true,
        });
        pin.store_dir = rel.clone();
        pin.device_id = Some(session.device_id.clone());
        pax_auth::save_enrollment(&app, &pin)?;
        Some(pin)
    } else {
        None
    };
    if mode == AccountMode::Pax || !persist_session {
        stage_password_session(
            &credentials_path(&app)?,
            &homeserver,
            &session,
            &rel,
            mode,
            persist_session,
        )?;
    }
    stop_previous_session(&state).await;
    let previous_client = previous_client.filter(|client| {
        !client.user_id().is_some_and(|id| id.as_str() == session.user_id)
            || !client.device_id().is_some_and(|id| id.as_str() == session.device_id)
            || client.homeserver().as_str().trim_end_matches('/') != homeserver.trim_end_matches('/')
    });
    let client =
        restore_authenticated_client(&app, &homeserver, &session, &rel, mode, OpenMode::Migrate, None)
            .await?;
    transfer_previous_room_keys(
        &app_data_dir(&app)?, &client, &rel, previous_client, previous_credentials,
    ).await?;
    initial_sync(&client).await?;
    if let Some(keys) = &keys {
        progress(&app, "Restoring encrypted history…");
        let pending = descriptor.as_ref().is_some_and(|d| d.state == "pending") || local_setup;
        if pending {
            pax_auth::complete_enrollment(&state.http_client, &client, keys, local_setup).await?;
        } else {
            let recovery = async {
                let envelope = pax_auth::fetch_envelope(&client).await?.ok_or("Account recovery information is missing. Try your original computer; no encryption data has been replaced.")?;
                pax_auth::unlock(&client, keys, &envelope).await
            };
            if let Err(error) = recovery.await {
                if !super::encryption::identity::refresh_known_change(&app, &client).await {
                    return Err(error);
                }
            }
        }
        if let Some(pin) = pin.as_mut() {
            pin.mapped_signup = None;
            pin.ready = true;
            pax_auth::save_enrollment(&app, pin)?;
        }
    }
    if persist_session {
        save_client_session(&app, &client, &rel, mode)?;
    }
    install_session(&state, client, mode, rel, false, AvatarCache::Clear).await
}

// Only a validated saved token can resume an unmarked Matrix session without
// prompting. Password submissions must always go through password_mode.
async fn saved_session_mode(
    http: &reqwest::Client,
    home: &str,
    user: &str,
    config: &crate::AuthConfig,
    pinned: bool,
) -> Result<AccountMode, String> {
    let descriptor = discover_sign_in(http, home, user, pinned, ProfileUse::Restore).await?;
    if pinned || descriptor.as_ref().is_some_and(|d| d.mode == AccountMode::Pax) {
        pax_auth::ensure_trusted(home, config)?;
        if descriptor.is_some_and(|d| d.state == "pending") {
            return Err(PAX_SETUP_REQUIRED.into());
        }
        return Ok(AccountMode::Pax);
    }
    Ok(AccountMode::Matrix)
}

// Only signal retry before installing the session. The UI schedules the next
// attempt after the operation lock is released, reloading any rotated tokens.
const RESTORE_UNAVAILABLE: &str = "PAX_RESTORE_UNAVAILABLE";

// Validate the session before the installed client's encryption tasks can use its store.
async fn check_saved_session(
    client: &Client,
    saved: &SavedSession,
) -> Result<Option<SessionEnd>, String> {
    match timeout(Duration::from_secs(5), client.whoami()).await {
        Ok(Ok(response)) => {
            let same_user = response.user_id.as_str() == saved.user_id;
            let same_device = response
                .device_id
                .is_none_or(|id| id.as_str() == saved.device_id);
            Ok((!same_user || !same_device).then_some(SessionEnd::Revoked))
        }
        Ok(Err(error)) => {
            log_refresh_failure(&error);
            session_end(&error).map(Some).ok_or_else(|| RESTORE_UNAVAILABLE.into())
        }
        Err(_) => Err(RESTORE_UNAVAILABLE.into()),
    }
}

pub(super) async fn restore_tokens(client: &Client, saved: &SavedSession) -> Result<(), String> {
    browser::restore(client, saved, None).await
}

// Return only the sign-in hints from the first read. Retrying a denied read to
// prefill the form used to open another Keychain dialog immediately.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RestoreError {
    NoSavedLogin,
    SignedOut {
        details: Option<LoginDetails>,
        message: String,
    },
    Unreadable {
        message: String,
    },
    #[cfg(target_os = "macos")]
    Keychain {
        message: String,
    },
}

impl RestoreError {
    fn saved(message: String, creds: Option<&SavedCredentials>) -> Self {
        #[cfg(target_os = "macos")]
        if message.ends_with(crypto_store::macos::APPROVAL_REQUIRED) {
            return Self::Keychain {
                message: crypto_store::macos::approval_message(message),
            };
        }
        match creds {
            Some(creds) => Self::SignedOut {
                details: Some(creds.login_details(true)),
                message,
            },
            None => Self::Unreadable { message },
        }
    }
}

impl From<String> for RestoreError {
    fn from(message: String) -> Self {
        Self::SignedOut {
            details: None,
            message,
        }
    }
}

/// Resume a saved device session without a password request or an initial sync.
#[tauri::command]
pub async fn restore_session(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
    allow_keychain_prompt: Option<bool>,
) -> Result<String, RestoreError> {
    let _operation = state.encryption.operation.lock().await;
    #[cfg(target_os = "macos")]
    let _quiet =
        (!allow_keychain_prompt.unwrap_or(false)).then(crypto_store::macos::QuietRestore::start);
    #[cfg(not(target_os = "macos"))]
    let _ = allow_keychain_prompt;
    // A fresh page can attach to a session already installed in this process,
    // including a sign-in whose credentials were never saved to disk.
    if *state.sync_running.lock().await {
        let client = super::get_client(&state).await?;
        let user = client
            .user_id()
            .ok_or_else(|| "Missing account ID".to_owned())?;
        if super::account_conversion::read_journal(
            &app,
            client.homeserver().as_str(),
            user.as_str(),
        )?
        .is_some_and(|journal| !journal.record.complete)
        {
            return Err(RestoreError::SignedOut {
                details: Some(LoginDetails {
                    homeserver: client.homeserver().to_string(),
                    user_id: Some(user.to_string()),
                    remember_me: credentials_path(&app)?.exists(),
                    message: None,
                }),
                message: super::account_conversion::PENDING_MESSAGE.into(),
            });
        }
        return Ok(user.to_string());
    }
    #[cfg(target_os = "android")]
    let _cold_store = crate::call_notifications::android::COLD_STORE.lock().await;
    let creds = read_credentials(&app)
        .map_err(|message| RestoreError::saved(message, None))?
        .ok_or(RestoreError::NoSavedLogin)?;
    restore_saved_session(&state, &app, &creds)
        .await
        .map_err(|message| RestoreError::saved(message, Some(&creds)))
}

async fn restore_saved_session(
    state: &AppState,
    app: &tauri::AppHandle,
    creds: &SavedCredentials,
) -> Result<String, String> {
    if state
        .auth_config
        .default_homeserver
        .as_ref()
        .is_some_and(|configured| {
            creds.homeserver.trim_end_matches('/') != configured.trim_end_matches('/')
        })
    {
        return Err("Saved session is for a different homeserver".into());
    }
    if let Some(ended) = creds.reauthentication.as_ref() {
        if let Err(error) = discard_revoked_device(app, creds) {
            log::error!("Failed to discard invalidated Matrix device: {error}");
        }
        return Err(ended.reason.message().into());
    }
    let saved = creds.session.as_ref().ok_or("No saved session")?;
    let store_dir = creds.sqlite_store_dir.as_deref().unwrap_or("matrix_store");

    let probe = client_builder()?
        .homeserver_url(&creds.homeserver)
        .handle_refresh_tokens()
        .build()
        .await
        .map_err(|_| RESTORE_UNAVAILABLE)?;
    persist_refreshed_tokens(&probe, credentials_path(app)?, saved)?;
    browser::restore(&probe, saved, creds.browser.as_ref())
        .await
        .map_err(|_| "Could not read the saved Matrix session.")?;
    let reason = check_saved_session(&probe, saved).await?;
    let session = SavedSession::from_client(&probe)?;
    drop(probe);

    if let Some(reason) = reason {
        let ended = ended_credentials(
            creds.homeserver.clone(),
            &session,
            store_dir.into(),
            creds.account_mode,
            reason,
            creds.browser.clone(),
        );
        *state.reauthentication.lock().await = Some(ended.clone());
        if let Err(error) = remember_session_end(app, &ended, &session) {
            log::error!("Could not clear invalidated Matrix credentials: {error}");
        }
        if let Err(error) = discard_revoked_device(app, &ended) {
            log::error!("Failed to discard invalidated Matrix device: {error}");
        }
        return Err(reason.message().into());
    }
    if creds.pax_enrollment_pending {
        return Err(PAX_SETUP_REQUIRED.into());
    }
    if super::account_conversion::read_journal(app, &creds.homeserver, &session.user_id)?
        .is_some_and(|journal| !journal.record.complete)
    {
        return Err(super::account_conversion::PENDING_MESSAGE.into());
    }
    let pinned = creds.account_mode == AccountMode::Pax
        || pax_auth::read_enrollment(app, &creds.homeserver, &session.user_id)?
            .is_some_and(|enrollment| enrollment.registered || enrollment.ready);
    let mode = if creds.browser.is_some() {
        if pinned { return Err("This account requires password sign-in.".into()); }
        AccountMode::Matrix
    } else {
        saved_session_mode(
            &state.http_client,
            &creds.homeserver,
            &session.user_id,
            &state.auth_config,
            pinned,
        )
        .await?
    };

    if mode == AccountMode::Pax && !sqlite_path_for_restore(app, creds)?.exists() {
        return Err(PAX_RECOVERY_REQUIRED.into());
    }
    stop_previous_session(state).await;
    let client = restore_authenticated_client(
        app,
        &creds.homeserver,
        &session,
        store_dir,
        mode,
        OpenMode::Migrate,
        creds.browser.as_ref(),
    )
    .await?;
    if mode == AccountMode::Pax {
        client
            .encryption()
            .wait_for_e2ee_initialization_tasks()
            .await;
        let recovery_ready = client
            .encryption()
            .cross_signing_status()
            .await
            .is_some_and(|status| status.is_complete())
            && client.encryption().backups().are_enabled().await;
        if !recovery_ready
            && !super::encryption::identity::refresh_known_change(app, &client).await
        {
            return Err(PAX_RECOVERY_REQUIRED.into());
        }
    }
    if mode != creds.account_mode {
        save_client_session(app, &client, store_dir, mode)?;
    }
    install_session(
        state,
        client,
        mode,
        store_dir.to_owned(),
        creds.browser.is_some(),
        AvatarCache::Resume,
    )
    .await
}

#[cfg(test)]
mod encryption_tests {
    use super::*;
    use crate::commands::pax_auth::tests::{Server, USER};
    use matrix_sdk::config::RequestConfig;
    use matrix_sdk::ruma::api::MatrixVersion;
    use serde_json::json;

    struct TestDir(std::path::PathBuf);
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const WHOAMI: &str = "/_matrix/client/v3/account/whoami";
    const REFRESH: &str = "/_matrix/client/v3/refresh";

    fn old_saved_session() -> SavedSession {
        serde_json::from_value(json!({
            "user_id": USER, "device_id": "ORIGINAL", "access_token": "old-access"
        }))
        .unwrap()
    }

    fn test_key(_: &Path, _: bool) -> Result<crypto_store::Key, String> {
        Ok(zeroize::Zeroizing::new([42; 32]))
    }

    #[test]
    fn restore_failure_returns_only_login_hints_without_a_second_read() {
        let creds: SavedCredentials = serde_json::from_value(json!({
            "homeserver": "https://example.org",
            "session": old_saved_session(),
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_value(RestoreError::saved("offline".into(), Some(&creds))).unwrap(),
            json!({
                "kind": "signedOut", "message": "offline",
                "details": {
                    "homeserver": "https://example.org", "userId": USER,
                    "rememberMe": true, "message": null,
                }
            }),
        );
        assert!(matches!(
            RestoreError::saved("invalid".into(), None),
            RestoreError::Unreadable { .. }
        ));
        #[cfg(target_os = "macos")]
        for saved in [None, Some(&creds)] {
            let error = RestoreError::saved(crypto_store::macos::APPROVAL_REQUIRED.into(), saved);
            assert!(matches!(error, RestoreError::Keychain { .. }));
        }
    }

    #[test]
    fn updating_an_encrypted_session_uses_one_keychain_read_and_a_fresh_nonce() {
        let dir = pax_auth::tests::TestDir::new();
        let path = dir.0.join(CREDENTIALS_FILENAME);
        let creds = serde_json::from_value(json!({
            "homeserver": "https://example.org",
            "session": old_saved_session(),
        }))
        .unwrap();
        credentials::write_locked(&path, &creds, test_key).unwrap();
        let nonce = || {
            let record: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            record["nonce"].clone()
        };
        let original = nonce();
        let existing_only = |path: &Path, create: bool| {
            assert!(!create, "a refresh must not reopen the key for writing");
            test_key(path, create)
        };
        credentials::read_and_update_locked(&path, existing_only, |saved| {
            saved.session.as_mut().unwrap().access_token = "rotated".into();
            true
        })
        .unwrap();
        assert_ne!(nonce(), original);
        let saved = credentials::read_locked(&path, test_key).unwrap().unwrap();
        assert_eq!(saved.session.unwrap().access_token, "rotated");
    }

    #[test]
    fn migrates_legacy_session_before_use_and_preserves_login_details() {
        let dir = pax_auth::tests::TestDir::new();
        let path = dir.0.join(CREDENTIALS_FILENAME);
        let legacy = json!({
            "homeserver": "https://example.org",
            "browser": {"OAuth": {"client_id": "registered-client"}},
            "session": {
                "user_id": USER, "device_id": "ORIGINAL",
                "access_token": "old-access", "refresh_token": "old-refresh"
            },
            "sqlite_store_dir": "matrix_sessions/original",
            "pax_enrollment_pending": true
        });
        std::fs::write(&path, legacy.to_string()).unwrap();
        let saved = credentials::read_locked(&path, test_key).unwrap().unwrap();
        let encrypted = std::fs::read_to_string(&path).unwrap();
        for sensitive in [
            "old-access",
            "old-refresh",
            "access_token",
            "refresh_token",
            "registered-client",
            "example.org",
            "ORIGINAL",
        ] {
            assert!(!encrypted.contains(sensitive));
        }
        let restored = credentials::read_locked(&path, test_key).unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), encrypted);
        assert_eq!(restored.store_dir(), "matrix_sessions/original");
        assert!(restored.pax_enrollment_pending);
        assert_eq!(
            serde_json::to_value(&restored).unwrap(),
            serde_json::to_value(&saved).unwrap()
        );
        assert_eq!(
            serde_json::to_value(&restored.session).unwrap(),
            legacy["session"]
        );
        assert_eq!(
            serde_json::to_value(&restored.browser).unwrap(),
            legacy["browser"]
        );

        credentials::write_locked(&path, &saved, test_key).unwrap();
        assert_ne!(std::fs::read_to_string(&path).unwrap(), encrypted);
        let ended = ended_credentials(
            restored.homeserver.clone(),
            restored.session.as_ref().unwrap(),
            restored.store_dir().to_owned(),
            restored.account_mode,
            SessionEnd::SoftLogout,
            restored.browser,
        );
        write_credentials(&path, &ended).unwrap();
        let hint = read_credentials_at(&path).unwrap().unwrap();
        assert!(hint.session.is_none());
        assert_eq!(hint.user_id(), Some(USER));
        assert!(!std::fs::read_to_string(path)
            .unwrap()
            .contains("ciphertext"));
    }

    #[test]
    fn vault_failure_and_tampering_never_replace_or_expose_the_login() {
        let dir = pax_auth::tests::TestDir::new();
        let path = dir.0.join(CREDENTIALS_FILENAME);
        let original = json!({"homeserver":"https://example.org", "session":old_saved_session()});
        let locked = |_: &Path, _: bool| Err("vault locked".to_owned());
        let creds: SavedCredentials = serde_json::from_value(original.clone()).unwrap();
        assert!(credentials::write_locked(&path, &creds, locked).is_err());
        assert!(!path.exists());
        std::fs::write(&path, original.to_string()).unwrap();
        assert!(credentials::read_locked(&path, locked).is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            original.to_string()
        );
        let saved = credentials::read_locked(&path, test_key).unwrap().unwrap();
        assert!(saved.session.as_ref().unwrap().refresh_token.is_none());
        let bytes = std::fs::read(&path).unwrap();
        assert!(credentials::read_locked(&path, |_, create| {
            assert!(!create);
            Ok(zeroize::Zeroizing::new([7; 32]))
        })
        .is_err());
        assert!(credentials::write_locked(&path, &creds, locked).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let mut record: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        record["nonce"][0] = json!(record["nonce"][0].as_u64().unwrap() ^ 1);
        std::fs::write(&path, record.to_string()).unwrap();
        assert!(credentials::read_locked(&path, test_key).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), record.to_string());
        record["homeserver"] = json!("https://other.example.org");
        std::fs::write(&path, record.to_string()).unwrap();
        assert!(credentials::read_locked(&path, test_key).is_err());
        clear_credentials_at(&path).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn restart_discards_only_uncommitted_credential_writes() {
        let dir = pax_auth::tests::TestDir::new();
        let path = dir.0.join(CREDENTIALS_FILENAME);
        let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let unrelated = path.with_extension("backup.tmp");
        std::fs::write(&tmp, b"unfinished old-access").unwrap();
        std::fs::write(&unrelated, b"unrelated").unwrap();
        assert!(read_credentials_at(&path).unwrap().is_none());
        assert!(!tmp.exists() && unrelated.exists());
        std::fs::write(&tmp, b"unfinished old-refresh").unwrap();
        clear_credentials_at(&path).unwrap();
        assert!(!tmp.exists() && unrelated.exists());
    }

    #[test]
    fn interrupted_pax_recovery_without_remember_me_leaves_no_saved_tokens() {
        let dir = pax_auth::tests::TestDir::new();
        let path = dir.0.join(CREDENTIALS_FILENAME);
        std::fs::write(&path, b"previous login").unwrap();
        stage_password_session(
            &path,
            "https://example.org",
            &old_saved_session(),
            "matrix_sessions/original",
            AccountMode::Pax,
            false,
        )
        .unwrap();
        // Simulate exiting before recovery can finish.
        assert!(read_credentials_at(&path).unwrap().is_none());
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    async fn refresh_test_client(server: &Server, session: &SavedSession, path: &Path) -> Client {
        let client = client_builder().unwrap()
            .homeserver_url(&server.home)
            .request_config(RequestConfig::default().disable_retry())
            .handle_refresh_tokens()
            .build()
            .await
            .unwrap();
        persist_refreshed_tokens_with(&client, path.to_owned(), session, test_key).unwrap();
        restore_tokens(&client, session).await.unwrap();
        client
    }

    #[test]
    fn oauth_grant_rejection_ends_the_session_but_service_errors_do_not() {
        use matrix_sdk::authentication::oauth::OAuthError;
        use oauth2::{basic::BasicErrorResponseType, RequestTokenError, StandardErrorResponse};
        let failure = |code| {
            let response = StandardErrorResponse::new(code, None, None);
            let error = OAuthError::RefreshToken(RequestTokenError::ServerResponse(response));
            HttpError::RefreshToken(RefreshTokenError::OAuth(Arc::new(error)))
        };
        assert_eq!(session_end(&failure(BasicErrorResponseType::InvalidGrant)), Some(SessionEnd::Revoked));
        assert_eq!(session_end(&failure(BasicErrorResponseType::InvalidClient)), None);
    }

    #[tokio::test]
    async fn refresh_retries_authenticated_request_and_saves_rotated_tokens() {
        let server = Server::start().await;
        let directory = TestDir(std::env::temp_dir().join(uuid::Uuid::new_v4().to_string()));
        std::fs::create_dir(&directory.0).unwrap();
        let path = directory.0.join(CREDENTIALS_FILENAME);
        let mut session = old_saved_session();
        session.refresh_token = Some("refresh-1".into());
        let creds = SavedCredentials {
            browser: None,
            homeserver: server.home.clone(),
            session: Some(session.clone()),
            sqlite_store_dir: Some("matrix_store".into()),
            account_mode: AccountMode::Matrix,
            pax_enrollment_pending: false,
            reauthentication: None,
        };
        credentials::write_locked(&path, &creds, test_key).unwrap();
        let initial = std::fs::read_to_string(&path).unwrap();
        assert!(!initial.contains("old-access") && !initial.contains("refresh-1"));
        {
            let mut mock = server.state.lock().unwrap();
            mock.expired_request_token = Some((WHOAMI.into(), session.access_token.clone()));
            mock.route_overrides.insert(
                ("POST".into(), REFRESH.into()),
                (
                    200,
                    json!({
                        "access_token":"new-access", "refresh_token":"refresh-2"
                    }),
                ),
            );
        }
        let client = refresh_test_client(&server, &session, &path).await;
        assert_eq!(check_saved_session(&client, &session).await.unwrap(), None);
        let rotated = std::fs::read_to_string(&path).unwrap();
        assert_ne!(initial, rotated);
        assert!(!rotated.contains("new-access") && !rotated.contains("refresh-2"));
        let stored = credentials::read_locked(&path, test_key)
            .unwrap()
            .unwrap()
            .session
            .unwrap();
        assert_eq!(stored.access_token, "new-access");
        assert_eq!(stored.refresh_token.as_deref(), Some("refresh-2"));
        assert_eq!(stored.device_id, session.device_id);
        assert!(server
            .state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|(_, path, body)| { path == REFRESH && body["refresh_token"] == "refresh-1" }));

        clear_credentials_at(&path).unwrap();
        client.matrix_auth().refresh_access_token().await.unwrap();
        assert!(read_credentials_at(&path).unwrap().is_none());
    }

    #[tokio::test]
    async fn startup_distinguishes_soft_logout_revocation_and_refresh_failures() {
        let server = Server::start().await;
        let directory = TestDir(std::env::temp_dir().join(uuid::Uuid::new_v4().to_string()));
        let path = directory.0.join(CREDENTIALS_FILENAME);
        let mut session = old_saved_session();
        let deny = |path: &str, status, body| {
            let method = if path == WHOAMI { "GET" } else { "POST" };
            server
                .state
                .lock()
                .unwrap()
                .route_overrides
                .insert((method.into(), path.into()), (status, body));
        };
        deny(
            WHOAMI,
            401,
            json!({"errcode":"M_UNKNOWN_TOKEN", "error":"Test response", "soft_logout":true}),
        );
        let legacy = refresh_test_client(&server, &session, &path).await;
        assert!(session.refresh_token.is_none());
        assert_eq!(
            check_saved_session(&legacy, &session).await.unwrap(),
            Some(SessionEnd::SoftLogout)
        );
        deny(
            WHOAMI,
            401,
            json!({"errcode":"M_UNKNOWN_TOKEN", "error":"Test response"}),
        );
        assert_eq!(
            check_saved_session(&legacy, &session).await.unwrap(),
            Some(SessionEnd::Revoked)
        );
        deny(
            WHOAMI,
            401,
            json!({"errcode":"M_USER_LOCKED", "error":"Test response", "soft_logout":true}),
        );
        assert_eq!(
            check_saved_session(&legacy, &session).await.unwrap(),
            Some(SessionEnd::AccountLocked)
        );

        session.refresh_token = Some("refresh-1".into());
        let client = refresh_test_client(&server, &session, &path).await;
        deny(
            WHOAMI,
            401,
            json!({"errcode":"M_UNKNOWN_TOKEN", "error":"Test response", "soft_logout":true}),
        );
        deny(
            REFRESH,
            401,
            json!({"errcode":"M_UNKNOWN_TOKEN", "error":"Test response"}),
        );
        assert_eq!(
            check_saved_session(&client, &session).await.unwrap(),
            Some(SessionEnd::Revoked)
        );
        deny(
            REFRESH,
            401,
            json!({"errcode":"M_UNKNOWN_TOKEN", "error":"Test response", "soft_logout":true}),
        );
        assert_eq!(
            check_saved_session(&client, &session).await.unwrap(),
            Some(SessionEnd::SoftLogout)
        );
        deny(
            REFRESH,
            503,
            json!({"errcode":"M_UNKNOWN", "error":"Test response"}),
        );
        assert_eq!(check_saved_session(&client, &session).await.unwrap_err(), RESTORE_UNAVAILABLE);
    }

    #[test]
    fn ended_session_reuses_device_only_for_reauthentication() {
        let session = old_saved_session();
        let home = "https://example.org";
        for mode in [AccountMode::Pax, AccountMode::Matrix] {
            for reason in [
                SessionEnd::SoftLogout,
                SessionEnd::Revoked,
                SessionEnd::AccountLocked,
            ] {
                let record =
                    ended_credentials(home.into(), &session, "matrix_store".into(), mode, reason, None);
                let serialized = serde_json::to_vec(&record).unwrap();
                let restored: SavedCredentials = serde_json::from_slice(&serialized).unwrap();
                assert!(restored.session.is_none());
                assert_eq!(restored.user_id(), Some(USER));
                assert_eq!(
                    reusable_login_store(&restored, home, "alice"),
                    (reason != SessionEnd::Revoked)
                        .then(|| { ("matrix_store".into(), session.device_id.clone()) })
                );
            }
        }
    }

    #[test]
    fn discard_removes_only_the_selected_matrix_store() {
        let directory = TestDir(std::env::temp_dir().join(uuid::Uuid::new_v4().to_string()));
        let removed = directory.0.join("matrix_sessions/revoked");
        let retained = directory.0.join("matrix_sessions/other");
        std::fs::create_dir_all(&removed).unwrap();
        std::fs::create_dir_all(&retained).unwrap();
        assert!(
            discard_session_store(&directory.0, "matrix_sessions/../matrix_sessions/other")
                .is_err()
        );
        discard_session_store(&directory.0, "matrix_sessions/revoked").unwrap();
        assert!(!removed.exists());
        assert!(retained.exists());
    }

    #[tokio::test]
    async fn saved_matrix_session_follows_profile_conversion() {
        let server = Server::start().await;
        let http = reqwest::Client::new();
        let config = crate::AuthConfig::default();
        let discover_mode = || {
            saved_session_mode(&http, &server.home, USER, &config, false)
        };
        assert_eq!(discover_mode().await.unwrap(), AccountMode::Matrix);

        let mut descriptor = Descriptor::new(USER, AccountMode::Pax, false);
        server.state.lock().unwrap().profile = json!({pax_auth::PROFILE_FIELD:&descriptor});
        assert_eq!(discover_mode().await.unwrap_err(), PAX_SETUP_REQUIRED);

        descriptor.state = "converting".into();
        descriptor.conversion_id = Some(uuid::Uuid::new_v4().to_string());
        server.state.lock().unwrap().profile = json!({pax_auth::PROFILE_FIELD:&descriptor});
        assert_eq!(
            discover_mode().await.unwrap_err(),
            super::super::account_conversion::PENDING_MESSAGE
        );

        descriptor.state = "ready".into();
        descriptor.conversion_id = None;
        server.state.lock().unwrap().profile = json!({pax_auth::PROFILE_FIELD:descriptor});
        assert_eq!(discover_mode().await.unwrap(), AccountMode::Pax);
    }

    #[tokio::test]
    async fn saved_session_distinguishes_a_private_profile_from_a_discovery_failure() {
        let server = Server::start().await;
        let http = reqwest::Client::new();
        let config = crate::AuthConfig::default();
        let discover_mode = |pinned| {
            saved_session_mode(&http, &server.home, USER, &config, pinned)
        };

        for status in [401, 403, 404] {
            server.state.lock().unwrap().profile_status = Some(status);
            assert_eq!(discover_mode(false).await.unwrap(), AccountMode::Matrix);
            assert_eq!(discover_mode(true).await.unwrap(), AccountMode::Pax);
        }

        server.state.lock().unwrap().profile_status = Some(503);
        assert_eq!(discover_mode(false).await.unwrap_err(), RESTORE_UNAVAILABLE);
        assert_eq!(discover_mode(true).await.unwrap(), AccountMode::Pax);

        server.state.lock().unwrap().profile_status = None;
        server.state.lock().unwrap().profile = json!({pax_auth::PROFILE_FIELD: {"schema_version": 999}});
        assert!(discover_mode(true).await.is_err());
        server.state.lock().unwrap().profile =
            json!({pax_auth::PROFILE_FIELD: Descriptor::new(USER, AccountMode::Matrix, true)});
        assert!(discover_mode(true).await.is_err());
    }

    #[test]
    fn encryption_store_reuse_requires_the_same_account_and_server() {
        let saved = SavedCredentials {
            browser: None,
            homeserver: "https://example.org".into(),
            session: Some(SavedSession {
                user_id: "@alice:example.org".into(),
                device_id: "ORIGINAL".into(),
                access_token: "expired".into(),
                refresh_token: None,
            }),
            sqlite_store_dir: Some("matrix_sessions/pw_original".into()),
            account_mode: AccountMode::Matrix,
            pax_enrollment_pending: false,
            reauthentication: None,
        };
        assert_eq!(
            reusable_login_store(&saved, "https://example.org/", "alice"),
            Some(("matrix_sessions/pw_original".into(), "ORIGINAL".into()))
        );
        assert!(
            reusable_login_store(&saved, "https://example.org", "@alice:example.org").is_some()
        );
        assert!(reusable_login_store(&saved, "https://example.org", "bob").is_none());
        assert!(reusable_login_store(&saved, "https://another.org", "alice").is_none());
    }

    async fn client(path: &std::path::Path, user: &str, device: &str) -> Client {
        let client = client_builder().unwrap()
            .homeserver_url("http://127.0.0.1:9")
            .server_versions([MatrixVersion::V1_11])
            .request_config(RequestConfig::new().disable_retry())
            .sqlite_store(path, None)
            .build()
            .await
            .unwrap();
        client
            .restore_session(MatrixSession {
                meta: SessionMeta {
                    user_id: matrix_sdk::ruma::UserId::parse(user).unwrap(),
                    device_id: device.into(),
                },
                tokens: SessionTokens {
                    access_token: "test-token".into(),
                    refresh_token: None,
                },
            })
            .await
            .unwrap();
        client
    }

    #[tokio::test]
    async fn encryption_keys_survive_restart_and_transfer_to_a_new_device() {
        let dir = TestDir(
            std::env::temp_dir().join(format!("pax-encryption-test-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir_all(&dir.0).unwrap();
        let fixture = dir.0.join("fixture.enc");
        // Public test fixture from matrix-rust-sdk's backups.rs, Apache-2.0,
        // Copyright The Matrix.org Foundation C.I.C. The test passphrase is 1234.
        std::fs::write(&fixture, include_str!("fixtures/test-room-key-export.txt")).unwrap();
        let old_path = dir.0.join("original-device");
        let original = client(&old_path, "@alice:example.org", "ORIGINAL").await;
        let imported = original
            .encryption()
            .import_room_keys(fixture.clone(), "1234")
            .await
            .unwrap();
        assert_eq!(imported.imported_count, 1);
        drop(original);

        let reopened = client(&old_path, "@alice:example.org", "ORIGINAL").await;
        let next = client(&dir.0.join("new-device"), "@alice:example.org", "NEW").await;
        let transfer = dir.0.join("transfer.enc");
        transfer_room_keys_between_clients(&reopened, &next, &transfer, "transfer-secret")
            .await
            .unwrap();
        assert!(next
            .encryption()
            .import_room_keys(transfer.clone(), "wrong-secret")
            .await
            .is_err());
        // The transferred key is already in the new device's persistent store.
        let duplicate = next
            .encryption()
            .import_room_keys(transfer.clone(), "transfer-secret")
            .await
            .unwrap();
        assert_eq!(duplicate.total_count, 1);
        assert_eq!(duplicate.imported_count, 0);

        let other = client(&dir.0.join("other-account"), "@bob:example.org", "BOB").await;
        let rejected_export = dir.0.join("must-not-exist.enc");
        assert!(
            transfer_room_keys_between_clients(&reopened, &other, &rejected_export, "secret")
                .await
                .is_err()
        );
        assert!(!rejected_export.exists());
        assert!(
            old_path.exists(),
            "Reauthentication must preserve the original store"
        );
    }
}
