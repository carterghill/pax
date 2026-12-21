//! Account recovery uses the SDK's recovery API. Never replace a remote backup
//! or reset a cryptographic identity as a side effect of logging in.

use std::future::IntoFuture;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use matrix_sdk::config::RequestConfig;
use matrix_sdk::encryption::backups::UploadState;
use matrix_sdk::encryption::verification::{VerificationRequest, VerificationRequestState};
use matrix_sdk::ruma::api::client::config::set_global_account_data;
use matrix_sdk::ruma::events::key::verification::request::ToDeviceKeyVerificationRequestEvent;
use matrix_sdk::ruma::events::key::verification::VerificationMethod;
use matrix_sdk::ruma::events::key_backup::KeyBackupEventContent;
use matrix_sdk::ruma::events::GlobalAccountDataEventType;
use matrix_sdk::Client;
use serde::Serialize;
use tauri::{Emitter, Manager, State};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::sync_handlers::SyncHandlers;
use super::{fmt_error_chain, get_client};
use crate::AppState;

#[path = "encryption_identity.rs"]
pub(super) mod identity;
#[path = "peer_identity.rs"]
pub mod peer;
#[path = "recovery_restart.rs"]
mod restart;

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupProgress {
    pub state: String,
    pub backed_up: Option<usize>,
    pub total: Option<usize>,
    pub error: Option<String>,
}

#[derive(Clone)]
struct ActiveVerification {
    request: VerificationRequest,
    master_key: Option<String>,
    identity_change_id: Option<String>,
}

impl ActiveVerification {
    fn identity_changed(&self, current_key: Option<&str>) -> bool {
        self.master_key
            .as_deref()
            .is_some_and(|key| current_key != Some(key))
    }
}

#[derive(Default)]
pub struct EncryptionService {
    /// Serialize recovery changes with logout, login, and each other.
    pub operation: Mutex<()>,
    progress: Arc<Mutex<BackupProgress>>,
    task: Mutex<Option<JoinHandle<()>>>,
    verification: Arc<Mutex<Option<ActiveVerification>>>,
    confirmed_flow: Mutex<Option<String>>,
    // Keep an unacknowledged key available if the webview is reloaded. Do not
    // put recovery secrets in logs, events, credentials.json, or localStorage.
    pending_key: Mutex<Option<String>>,
    key_needs_save: std::sync::atomic::AtomicBool,
    backup_operation: Arc<Mutex<()>>,
    generation: Arc<std::sync::atomic::AtomicU64>,
}

impl EncryptionService {
    pub async fn stop(&self) {
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if let Some(task) = self.task.lock().await.take() {
            task.abort();
            let _ = task.await;
        }
        *self.verification.lock().await = None;
        *self.confirmed_flow.lock().await = None;
        *self.pending_key.lock().await = None;
        *self.progress.lock().await = BackupProgress::default();
        self.key_needs_save
            .store(false, std::sync::atomic::Ordering::Release);
    }

    pub(super) async fn start(&self, handlers: &mut SyncHandlers, app: Arc<tauri::AppHandle>) {
        let mut task = self.task.lock().await;
        if task.is_some() {
            return;
        }
        let client = handlers.client.clone();
        if let Ok(path) = recovery_marker_path(&app, &client) {
            self.key_needs_save
                .store(path.exists(), std::sync::atomic::Ordering::Release);
        }

        let verification = self.verification.clone();
        let generation = self.generation.clone();
        let session_generation = generation.load(std::sync::atomic::Ordering::Acquire);
        let request_app = app.clone();
        handlers.add(
            move |event: ToDeviceKeyVerificationRequestEvent, client: Client| {
                let verification = verification.clone();
                let generation = generation.clone();
                let app = request_app.clone();
                async move {
                    // Recovery verifies this user's devices, never arbitrary users.
                    if Some(event.sender.as_ref()) != client.user_id() {
                        return;
                    }
                    if let Some(request) = client
                        .encryption()
                        .get_verification_request(
                            &event.sender,
                            event.content.transaction_id.as_str(),
                        )
                        .await
                    {
                        let master_key = identity::cached_master_key(&client).await.ok().flatten();
                        let mut active = verification.lock().await;
                        if generation.load(std::sync::atomic::Ordering::Acquire)
                            != session_generation
                        {
                            return;
                        }
                        if active.as_ref().is_none_or(|entry| {
                            entry.request.is_done()
                                || entry.request.is_cancelled()
                                || entry.identity_changed(master_key.as_deref())
                        }) {
                            *active = Some(ActiveVerification {
                                request,
                                master_key,
                                identity_change_id: None,
                            });
                            let _ = app.emit("encryption-verification-request", ());
                        }
                    }
                }
            },
        );

        let progress = self.progress.clone();
        let backup_operation = self.backup_operation.clone();
        let identity_client = client.clone();
        let identity_app = app.clone();
        *task = Some(tokio::spawn(async move {
            let identity_loop = async {
                if let Err(error) = identity::watch(identity_app, identity_client).await {
                    log::warn!("Could not watch for encryption identity changes: {error}");
                }
            };
            let backup_updates = async {
                let Some(keys) = client.encryption().room_keys_received_stream().await else {
                    return;
                };
                futures_util::pin_mut!(keys);
                let backup_loop = async {
                    let mut timer = tokio::time::interval(Duration::from_secs(30));
                    loop {
                        timer.tick().await;
                        if client.encryption().backups().are_enabled().await {
                            let _backup = backup_operation.lock().await;
                            run_backup(&client, &progress, &app).await;
                        }
                    }
                };
                let keys_loop = async {
                    while let Some(update) = keys.next().await {
                        *progress.lock().await = BackupProgress {
                            state: "pending".into(),
                            ..Default::default()
                        };
                        let room_ids = update.ok().map(|keys| {
                            keys.into_iter()
                                .map(|key| key.room_id.to_string())
                                .collect::<Vec<_>>()
                        });
                        let _ = app.emit("encryption-keys-received", room_ids);
                    }
                };
                // A slow backup request must not hold up restored-message updates.
                tokio::select! { _ = backup_loop => {}, _ = keys_loop => {} }
            };
            tokio::join!(identity_loop, backup_updates);
        }));
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EncryptionStatus {
    pub pax_login: bool,
    pub browser_login: bool,
    pub recovery_state: String,
    pub backup_state: String,
    pub backup_exists: bool,
    pub backup_enabled: bool,
    /// Shared Matrix `m.key_backup` account-data `enabled` preference, if valid boolean.
    pub backup_preference: Option<bool>,
    pub secret_storage_exists: bool,
    pub cross_signing_ready: bool,
    pub has_identity: bool,
    pub fingerprint: Option<String>,
    pub can_setup: bool,
    pub can_start_from_device: bool,
    pub new_recovery_pending: bool,
    pub progress: BackupProgress,
    pub pending_recovery_key: bool,
    pub recovery_key_needs_save: bool,
}

pub(super) const KEY_BACKUP_EVENT_TYPE: &str = "m.key_backup";

/// Extract the boolean `enabled` preference from an `m.key_backup` global account data payload.
/// Absent or malformed (non-boolean) values return `None` per Matrix v1.19 (MSC4287).
pub(super) fn parse_key_backup_preference(value: Option<&serde_json::Value>) -> Option<bool> {
    value
        .and_then(|v| v.as_object())
        .and_then(|obj| obj.get("enabled"))
        .and_then(serde_json::Value::as_bool)
}

/// Decide whether the Matrix SDK should enable automatic key backups on client startup.
/// Pax accounts manage recovery explicitly; standard Matrix accounts honor a valid
/// `m.key_backup.enabled` boolean and ignore absent or malformed values.
pub(super) fn auto_enable_backups_for_mode(
    mode: super::pax_auth::AccountMode,
    preference: Option<bool>,
) -> bool {
    match mode {
        super::pax_auth::AccountMode::Pax => false,
        super::pax_auth::AccountMode::Matrix => preference.unwrap_or(true),
    }
}

/// Fetch `m.key_backup` global account data before constructing the SDK client so
/// automatic backup initialization can respect a user's cross-client preference.
pub(super) async fn fetch_key_backup_preference(
    homeserver: &str,
    user_id: &str,
    access_token: &str,
) -> Option<bool> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .ok()?;
    let url = format!(
        "{}/_matrix/client/v3/user/{}/account_data/{}",
        homeserver.trim_end_matches('/'),
        urlencoding::encode(user_id),
        KEY_BACKUP_EVENT_TYPE,
    );
    let resp = http.get(&url).bearer_auth(access_token).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: serde_json::Value = resp.json().await.ok()?;
    parse_key_backup_preference(Some(&body))
}

async fn read_key_backup_preference(client: &Client) -> Option<bool> {
    let event_type = GlobalAccountDataEventType::from(KEY_BACKUP_EVENT_TYPE);
    let raw = match client.account().account_data_raw(event_type.clone()).await {
        Ok(Some(raw)) => Some(raw),
        _ => client
            .account()
            .fetch_account_data(event_type)
            .await
            .ok()
            .flatten(),
    };
    let value = raw.and_then(|r| serde_json::from_str::<serde_json::Value>(r.json().get()).ok());
    // Global account data from the store wraps content inside `{ "type", "content" }`;
    // direct fetches may also return content directly.
    let content = value
        .as_ref()
        .and_then(|v| v.get("content"))
        .or(value.as_ref());
    parse_key_backup_preference(content)
}

async fn write_key_backup_preference(
    client: &Client,
    enabled: bool,
) -> Result<(), String> {
    let request = set_global_account_data::v3::Request::new(
        client.user_id().ok_or("Not signed in")?.to_owned(),
        &KeyBackupEventContent::new(enabled),
    )
    .map_err(|e| format!("Could not serialize backup preference: {e}"))?;
    // Retry just this idempotent PUT, without replaying any recovery operations.
    client
        .send(request)
        .with_request_config(RequestConfig::short_retry().timeout(Duration::from_secs(8)))
        .await
        .map(|_| ())
        .map_err(|e| format!("Could not save backup preference: {}", fmt_error_chain(&e)))
}

/// Only for user-approved recovery setup. The SDK writes m.key_backup when
/// Recovery::enable creates a backup, but skips it for an already active backup.
/// Check the server directly because /sync may still have the old preference.
pub(super) async fn ensure_backup_preference_enabled(client: &Client) -> Result<(), String> {
    if let Ok(Some(raw)) = client
        .account()
        .fetch_account_data_static::<KeyBackupEventContent>()
        .await
    {
        if raw.deserialize().is_ok_and(|content| content.enabled) {
            return Ok(());
        }
    }
    write_key_backup_preference(client, true).await
}

fn recovery_marker_path(
    app: &tauri::AppHandle,
    client: &Client,
) -> Result<std::path::PathBuf, String> {
    let identity = format!(
        "{}\0{}",
        client.homeserver(),
        client.user_id().ok_or("Not logged in")?
    );
    let id = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, identity.as_bytes());
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?
        .join("encryption_recovery");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.join(format!("{id}.pending")))
}

fn mark_key_needs_save(
    app: &tauri::AppHandle,
    client: &Client,
    service: &EncryptionService,
) -> Result<(), String> {
    // Persist only a reminder, never the recovery key itself. A crash after the
    // server changes must not silently turn an unsaved key into "recovery ready".
    std::fs::write(
        recovery_marker_path(app, client)?,
        b"Recovery key has not been confirmed saved\n",
    )
    .map_err(|e| format!("Could not save recovery setup progress: {e}"))?;
    service
        .key_needs_save
        .store(true, std::sync::atomic::Ordering::Release);
    Ok(())
}

fn clear_key_reminder(
    app: &tauri::AppHandle,
    client: &Client,
    service: &EncryptionService,
) -> Result<(), String> {
    let path = recovery_marker_path(app, client)?;
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("Could not save recovery setup progress: {e}")),
    }
    service
        .key_needs_save
        .store(false, std::sync::atomic::Ordering::Release);
    Ok(())
}

async fn status(client: &Client, service: &EncryptionService) -> Result<EncryptionStatus, String> {
    let encryption = client.encryption();
    // On restore, the SDK initializes backup and identity asynchronously.
    timeout(
        Duration::from_secs(15),
        encryption.wait_for_e2ee_initialization_tasks(),
    )
    .await
    .map_err(|_| "Encryption is still connecting. Please try again.".to_string())?;
    let backup_exists = encryption
        .backups()
        .fetch_exists_on_server()
        .await
        .map_err(|e| format!("Could not check key backup: {}", fmt_error_chain(&e)))?;
    let secret_storage_exists = encryption
        .secret_storage()
        .is_enabled()
        .await
        .map_err(|e| format!("Could not check recovery: {}", fmt_error_chain(&e)))?;
    let backup_enabled = encryption.backups().are_enabled().await;
    let backup_preference = read_key_backup_preference(client).await;
    let cross_signing_ready = encryption
        .cross_signing_status()
        .await
        .is_some_and(|s| s.is_complete());
    let user_id = client.user_id().ok_or("Not logged in")?;
    let own_identity = encryption
        .request_user_identity(user_id)
        .await
        .map_err(|e| format!("Could not check your identity: {}", fmt_error_chain(&e)))?;
    let has_identity = own_identity.is_some();
    Ok(EncryptionStatus {
        pax_login: false,
        browser_login: false,
        recovery_state: format!("{:?}", encryption.recovery().state()).to_lowercase(),
        backup_state: format!("{:?}", encryption.backups().state()).to_lowercase(),
        backup_exists,
        backup_enabled,
        backup_preference,
        secret_storage_exists,
        cross_signing_ready,
        has_identity,
        fingerprint: own_identity
            .as_ref()
            .filter(|i| i.is_verified())
            .and_then(identity::master_key),
        can_setup: can_setup_recovery(
            secret_storage_exists,
            cross_signing_ready,
            has_identity,
            backup_enabled,
            backup_exists,
        ),
        can_start_from_device: false,
        new_recovery_pending: false,
        progress: service.progress.lock().await.clone(),
        pending_recovery_key: service.pending_key.lock().await.is_some(),
        recovery_key_needs_save: service
            .key_needs_save
            .load(std::sync::atomic::Ordering::Acquire),
    })
}

fn can_setup_recovery(
    secret_storage_exists: bool,
    cross_signing_ready: bool,
    has_identity: bool,
    backup_enabled: bool,
    backup_exists: bool,
) -> bool {
    !secret_storage_exists
        && (cross_signing_ready || !has_identity)
        && (backup_enabled || !backup_exists)
}

fn setup_blocked_message(current: &EncryptionStatus) -> &'static str {
    if current.secret_storage_exists {
        "Recovery is already configured. Use your recovery key or verify with another device to unlock it."
    } else if current.has_identity && !current.cross_signing_ready {
        "Recovery has not been configured, but this account already has an encryption identity whose private keys are missing on this device. Verify using a device that still has those keys before setting up recovery."
    } else if current.backup_exists && !current.backup_enabled {
        "This account already has an encrypted message backup, but this device cannot unlock it. Recovery may never have been configured. Use a device that still has the backup key; creating a recovery key here cannot unlock that existing backup."
    } else {
        "Encryption is not ready for recovery setup. Check status and try again."
    }
}

pub(super) fn has_pending_recovery_setup(
    app: &tauri::AppHandle,
    client: &Client,
) -> Result<bool, String> {
    restart::is_pending(app, client)
}

#[cfg(test)]
async fn prepare_recovery_setup(
    client: &Client, service: &EncryptionService, password: Option<&str>,
) -> Result<(), String> {
    prepare_recovery_with_auth(client, service, password, None).await
}

async fn prepare_recovery_with_auth(
    client: &Client, service: &EncryptionService, password: Option<&str>,
    browser: Option<&tauri::AppHandle>,
) -> Result<(), String> {
    let current = status(client, service).await?;
    if !current.can_setup {
        return Err(setup_blocked_message(&current).into());
    }
    // An automatic bootstrap or earlier attempt may have created the local
    // keys without completing their UIAA upload. Re-upload those SAME keys;
    // local completeness alone does not prove the server has accepted them.
    super::pax_auth::bootstrap_with_auth(client, password.unwrap_or(""), browser).await?;
    if !client
        .encryption()
        .cross_signing_status()
        .await
        .is_some_and(|s| s.is_complete())
    {
        return Err(
            "Verify this device using another signed-in device before setting up recovery.".into(),
        );
    }
    // Finish the fallible preference write before generating a recovery key.
    if current.backup_enabled {
        ensure_backup_preference_enabled(client).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::can_setup_recovery;

    #[test]
    fn existing_recovery_is_never_replaced_by_setup() {
        for local_identity in [false, true] {
            for local_backup in [false, true] {
                assert!(!can_setup_recovery(
                    true,
                    local_identity,
                    true,
                    local_backup,
                    true
                ));
            }
        }
    }

    #[test]
    fn missing_secrets_require_recovery_instead_of_a_new_backup_or_identity() {
        assert!(!can_setup_recovery(false, true, true, false, true));
        assert!(!can_setup_recovery(false, false, true, true, true));
        assert!(!can_setup_recovery(false, false, true, false, false));
        // First account setup and an existing locally unlocked backup are safe.
        assert!(can_setup_recovery(false, false, false, false, false));
        assert!(can_setup_recovery(false, true, true, true, true));
    }
}

#[tauri::command]
pub async fn get_encryption_identity_change(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
) -> Result<Option<identity::IdentityChange>, String> {
    let _operation = state.encryption.operation.lock().await;
    let client = get_client(&state).await?;
    identity::current(&app, &client).await
}

#[tauri::command]
pub async fn acknowledge_encryption_identity_change(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
    change_id: String,
) -> Result<(), String> {
    let _operation = state.encryption.operation.lock().await;
    let client = get_client(&state).await?;
    identity::acknowledge(&app, &client, &change_id).await
}

#[tauri::command]
pub async fn get_encryption_status(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
) -> Result<EncryptionStatus, String> {
    let _operation = state.encryption.operation.lock().await;
    let client = get_client(&state).await?;
    let mut current = timeout(Duration::from_secs(20), status(&client, &state.encryption))
        .await
        .map_err(|_| {
            "Could not check encrypted backup. Check your connection and try again.".to_string()
        })??;
    current.pax_login = *state.account_mode.lock().await == super::pax_auth::AccountMode::Pax;
    current.browser_login = state.browser_login.load(std::sync::atomic::Ordering::Acquire);
    current.new_recovery_pending = restart::is_pending(&app, &client)?;
    current.can_start_from_device = !current.pax_login && !current.browser_login
        && (current.new_recovery_pending || (!current.secret_storage_exists && !current.can_setup));
    if current.pax_login {
        current.can_setup = false;
        current.pending_recovery_key = false;
        current.recovery_key_needs_save = false;
        current.can_start_from_device = false;
    }
    Ok(current)
}

#[tauri::command]
pub async fn start_encryption_recovery_from_device(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
    expected_user_id: String,
    password: String,
    confirmed: bool,
) -> Result<String, String> {
    let _operation = state.encryption.operation.lock().await;
    if !confirmed {
        return Err("Confirm the new recovery setup before continuing.".into());
    }
    if *state.account_mode.lock().await != super::pax_auth::AccountMode::Matrix {
        return Err("This action is only available for standard Matrix accounts.".into());
    }
    let client = get_client(&state).await?;
    if client.user_id().map(|u| u.as_str()) != Some(expected_user_id.as_str()) {
        return Err("The signed-in account changed. Reopen Encryption settings.".into());
    }
    if super::account_conversion::read_journal(
        &app,
        client.homeserver().as_str(),
        &expected_user_id,
    )?
    .is_some_and(|j| !j.record.complete)
    {
        return Err(
            "Finish switching sign-in methods before starting new encryption recovery.".into(),
        );
    }
    let password = zeroize::Zeroizing::new(password);
    // Pause incoming key queries while changing verification so an old public
    // identity cannot invalidate new keys during their authenticated upload.
    let pending_key = state.encryption.pending_key.lock().await.clone();
    state.stop_sync_task().await;
    *state.encryption.pending_key.lock().await = pending_key;
    restart::start(&app, &client, &state.encryption, &password).await
}

#[tauri::command]
pub async fn get_pending_encryption_recovery_key(
    state: State<'_, Arc<AppState>>,
) -> Result<Option<String>, String> {
    let _operation = state.encryption.operation.lock().await;
    get_client(&state).await?;
    Ok(state.encryption.pending_key.lock().await.clone())
}

#[tauri::command]
pub async fn setup_encryption_recovery(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
    password: Option<String>,
) -> Result<String, String> {
    let _operation = state.encryption.operation.lock().await;
    if *state.account_mode.lock().await == super::pax_auth::AccountMode::Pax {
        return Err(
            "Sign in again with your Pax password to restore automatic encrypted recovery.".into(),
        );
    }
    let client = get_client(&state).await?;
    if restart::is_pending(&app, &client)? {
        return Err(
            "Use Finish recovery setup on this device to continue the interrupted setup.".into(),
        );
    }
    if let Some(key) = state.encryption.pending_key.lock().await.as_ref() {
        return Ok(key.clone());
    }
    let password = password.map(zeroize::Zeroizing::new);
    prepare_recovery_with_auth(
        &client,
        &state.encryption,
        password.as_ref().map(|p| p.as_str()),
        state.browser_login.load(std::sync::atomic::Ordering::Acquire).then_some(&app),
    )
    .await?;
    mark_key_needs_save(&app, &client, &state.encryption)?;
    let key = client
        .encryption()
        .recovery()
        .enable()
        .await
        .map_err(|e| format!("Could not set up recovery: {}", fmt_error_chain(&e)))?;
    *state.encryption.pending_key.lock().await = Some(key.clone());
    Ok(key)
}

#[tauri::command]
pub async fn acknowledge_encryption_recovery_key(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    let _operation = state.encryption.operation.lock().await;
    let client = get_client(&state).await?;
    clear_key_reminder(&app, &client, &state.encryption)?;
    state.encryption.pending_key.lock().await.take();
    Ok(())
}

#[tauri::command]
pub async fn restore_encryption_recovery(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
    recovery_key: String,
) -> Result<(), String> {
    let _operation = state.encryption.operation.lock().await;
    let client = get_client(&state).await?;
    let key = recovery_key.trim();
    if key.is_empty() {
        return Err("Enter your recovery key or recovery passphrase.".into());
    }
    client
        .encryption()
        .recovery()
        .recover(key)
        .await
        .map_err(|e| {
            format!(
                "Could not unlock recovery. Check your key and connection. {}",
                fmt_error_chain(&e)
            )
        })?;
    clear_key_reminder(&app, &client, &state.encryption)?;
    state.encryption.pending_key.lock().await.take();
    if client.encryption().backups().are_enabled().await {
        ensure_backup_preference_enabled(&client)
            .await
            .map_err(|e| format!("Encrypted history was unlocked. {e}"))?;
    }
    Ok(())
}

/// Update the user's shared `m.key_backup.enabled` preference without ever deleting
/// or destroying an existing server-side key backup.
#[tauri::command]
pub async fn set_key_backup_preference(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
    enabled: bool,
) -> Result<(), String> {
    let _operation = state.encryption.operation.lock().await;
    if !enabled && *state.account_mode.lock().await == super::pax_auth::AccountMode::Pax {
        return Err("Pax sign-in requires encrypted recovery and key backup.".into());
    }
    let client = get_client(&state).await?;
    write_key_backup_preference(&client, enabled).await?;
    let _ = app.emit("encryption-status-changed", ());
    Ok(())
}

/// This changes only the recovery key; it preserves the identity and room-key
/// backup. Called only after the user explicitly chooses to replace the key.
#[tauri::command]
pub async fn replace_encryption_recovery_key(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
) -> Result<String, String> {
    let _operation = state.encryption.operation.lock().await;
    if *state.account_mode.lock().await == super::pax_auth::AccountMode::Pax {
        return Err("Pax sign-in manages your recovery key automatically. Replacing it here would prevent password-based history recovery.".into());
    }
    let client = get_client(&state).await?;
    let current = status(&client, &state.encryption).await?;
    if !current.cross_signing_ready || !current.backup_enabled {
        return Err("Unlock recovery on this device before creating a new recovery key.".into());
    }
    if let Some(key) = state.encryption.pending_key.lock().await.as_ref() {
        return Ok(key.clone());
    }
    mark_key_needs_save(&app, &client, &state.encryption)?;
    let key = client
        .encryption()
        .recovery()
        .reset_key()
        .await
        .map_err(|e| {
            format!(
                "Could not create a new recovery key: {}",
                fmt_error_chain(&e)
            )
        })?;
    *state.encryption.pending_key.lock().await = Some(key.clone());
    Ok(key)
}

async fn run_backup(client: &Client, progress: &Mutex<BackupProgress>, app: &tauri::AppHandle) {
    let backups = client.encryption().backups();
    let upload = backups.wait_for_steady_state();
    let updates = upload.subscribe_to_progress();
    let upload = upload.into_future();
    futures_util::pin_mut!(updates);
    let result = timeout(Duration::from_secs(30), async {
        tokio::pin!(upload);
        loop {
            tokio::select! {
                result = &mut upload => return result.map_err(|e| fmt_error_chain(&e)),
                update = updates.next() => {
                    if let Some(Ok(UploadState::Uploading(counts))) = update {
                        *progress.lock().await = BackupProgress {
                            state: "uploading".into(), backed_up: Some(counts.backed_up),
                            total: Some(counts.total), error: None,
                        };
                        let _ = app.emit("encryption-status-changed", ());
                    }
                }
            }
        }
    })
    .await;
    *progress.lock().await = match result {
        Ok(Ok(())) => BackupProgress {
            state: "complete".into(),
            ..Default::default()
        },
        Ok(Err(error)) => BackupProgress {
            state: "error".into(),
            error: Some(error),
            ..Default::default()
        },
        Err(_) => BackupProgress {
            state: "error".into(),
            error: Some(
                "Backup is taking longer than expected. Pax will retry while you're signed in."
                    .into(),
            ),
            ..Default::default()
        },
    };
    let _ = app.emit("encryption-status-changed", ());
}

#[tauri::command]
pub async fn sync_encryption_backup(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    let _operation = state.encryption.operation.lock().await;
    let client = get_client(&state).await?;
    let _backup = state.encryption.backup_operation.lock().await;
    if !client.encryption().backups().are_enabled().await {
        return Err("Set up or unlock recovery before backing up keys.".into());
    }
    run_backup(&client, &state.encryption.progress, &app).await;
    let progress = state.encryption.progress.lock().await;
    if let Some(error) = &progress.error {
        return Err(error.clone());
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationStatus {
    flow_id: String,
    identity_change_id: Option<String>,
    state: String,
    emojis: Vec<(String, String)>,
    decimals: Option<(u16, u16, u16)>,
}

#[tauri::command]
pub async fn request_encryption_verification(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    let _operation = state.encryption.operation.lock().await;
    let client = get_client(&state).await?;
    let identity = client
        .encryption()
        .request_user_identity(client.user_id().ok_or("Not logged in")?)
        .await
        .map_err(|e| fmt_error_chain(&e))?
        .ok_or(
            "No encryption identity exists yet. Set up recovery on your original device first.",
        )?;
    let master_key = identity::master_key(&identity);
    let identity_change_id = identity::current(&app, &client)
        .await?
        .and_then(|change| change.id_for_key(master_key.as_deref()));
    let mut active = state.encryption.verification.lock().await;
    if active.as_ref().is_some_and(|entry| {
        !entry.request.is_done()
            && !entry.request.is_cancelled()
            && !entry.identity_changed(master_key.as_deref())
    }) {
        return Ok(());
    }
    let request = identity
        .request_verification_with_methods(vec![VerificationMethod::SasV1])
        .await
        .map_err(|e| fmt_error_chain(&e))?;
    *active = Some(ActiveVerification {
        request,
        master_key,
        identity_change_id,
    });
    *state.encryption.confirmed_flow.lock().await = None;
    Ok(())
}

#[tauri::command]
pub async fn get_encryption_verification(
    state: State<'_, Arc<AppState>>,
) -> Result<Option<VerificationStatus>, String> {
    let _operation = state.encryption.operation.lock().await;
    let active = state.encryption.verification.lock().await.clone();
    let Some(active) = active else {
        return Ok(None);
    };
    let request = &active.request;
    let mut result = VerificationStatus {
        flow_id: request.flow_id().into(),
        identity_change_id: active.identity_change_id.clone(),
        state: "waiting".into(),
        emojis: vec![],
        decimals: None,
    };
    let client = get_client(&state).await?;
    let master_key = identity::cached_master_key(&client).await?;
    if request.is_passive() || active.identity_changed(master_key.as_deref()) {
        result.state = "cancelled".into();
        return Ok(Some(result));
    }
    match request.state() {
        VerificationRequestState::Requested { .. } => result.state = "requested".into(),
        VerificationRequestState::Ready { .. } => {
            if request.we_started() {
                request.start_sas().await.map_err(|e| fmt_error_chain(&e))?;
            }
        }
        VerificationRequestState::Transitioned { verification } => {
            if let Some(sas) = verification.sas() {
                sas.accept().await.map_err(|e| fmt_error_chain(&e))?;
                result.state = if sas.is_done() {
                    "done"
                } else if sas.is_cancelled() {
                    "cancelled"
                } else if state.encryption.confirmed_flow.lock().await.as_deref()
                    == Some(request.flow_id())
                {
                    "confirmed"
                } else if sas.can_be_presented() {
                    "comparing"
                } else {
                    "waiting"
                }
                .into();
                result.emojis = sas
                    .emoji()
                    .map(|emojis| {
                        emojis
                            .into_iter()
                            .map(|e| (e.symbol.into(), e.description.into()))
                            .collect()
                    })
                    .unwrap_or_default();
                result.decimals = sas.decimals();
            }
        }
        VerificationRequestState::Done => result.state = "done".into(),
        VerificationRequestState::Cancelled(_) => result.state = "cancelled".into(),
        _ => {}
    }
    Ok(Some(result))
}

#[tauri::command]
pub async fn respond_encryption_verification(
    state: State<'_, Arc<AppState>>,
    flow_id: String,
    action: String,
) -> Result<(), String> {
    let _operation = state.encryption.operation.lock().await;
    let active = state
        .encryption
        .verification
        .lock()
        .await
        .clone()
        .ok_or("No verification is active")?;
    let request = active.request.clone();
    if request.flow_id() != flow_id {
        return Err("This verification is no longer active.".into());
    }
    if action != "cancel" {
        let client = get_client(&state).await?;
        let master_key = identity::cached_master_key(&client).await?;
        if active.identity_changed(master_key.as_deref()) {
            return Err("Your encryption identity changed again. Start a new verification.".into());
        }
    }
    match action.as_str() {
        "accept" => {
            request
                .accept_with_methods(vec![VerificationMethod::SasV1])
                .await
        }
        "cancel" => request.cancel().await,
        "confirm" | "mismatch" => {
            let VerificationRequestState::Transitioned { verification } = request.state() else {
                return Err("Verification is not ready to compare yet.".into());
            };
            let sas = verification
                .sas()
                .ok_or("This verification method is not supported")?;
            if !sas.can_be_presented() {
                return Err("Wait until both devices show the comparison.".into());
            }
            if action == "mismatch" {
                sas.mismatch().await
            } else {
                sas.confirm().await.map_err(|e| fmt_error_chain(&e))?;
                *state.encryption.confirmed_flow.lock().await = Some(flow_id);
                return Ok(());
            }
        }
        _ => return Err("Unknown verification action".into()),
    }
    .map_err(|e| fmt_error_chain(&e))
}

#[cfg(test)]
mod key_backup_preference_tests {
    use super::*;
    use crate::commands::{
        auth::SavedSession,
        pax_auth::{
            tests::{client_without_sync, Server, TestDir, USER},
            AccountMode,
        },
    };
    use serde_json::json;

    #[test]
    fn parses_boolean_preference_and_ignores_absent_or_malformed_values() {
        assert_eq!(parse_key_backup_preference(Some(&json!({ "enabled": true }))), Some(true));
        assert_eq!(parse_key_backup_preference(Some(&json!({ "enabled": false }))), Some(false));
        assert_eq!(parse_key_backup_preference(None), None);
        assert_eq!(parse_key_backup_preference(Some(&json!({}))), None);
        assert_eq!(parse_key_backup_preference(Some(&json!({ "enabled": "false" }))), None);
        assert_eq!(parse_key_backup_preference(Some(&json!({ "enabled": 0 }))), None);
        assert_eq!(parse_key_backup_preference(Some(&json!({ "enabled": null }))), None);

        assert!(!auto_enable_backups_for_mode(AccountMode::Matrix, Some(false)));
        assert!(auto_enable_backups_for_mode(AccountMode::Matrix, Some(true)));
        assert!(auto_enable_backups_for_mode(AccountMode::Matrix, None));
        assert!(!auto_enable_backups_for_mode(AccountMode::Pax, Some(true)));
        assert!(!auto_enable_backups_for_mode(AccountMode::Pax, None));
    }

    #[tokio::test]
    async fn fetches_stable_preference_ignoring_conflicting_legacy_event_and_writes_without_deleting_backup() {
        let server = Server::start().await;
        let path = format!(
            "/_matrix/client/v3/user/{}/account_data/{}",
            urlencoding::encode(USER),
            KEY_BACKUP_EVENT_TYPE,
        );
        let legacy_path = format!(
            "/_matrix/client/v3/user/{}/account_data/m.org.matrix.custom.backup_disabled",
            urlencoding::encode(USER),
        );

        // Absent -> None
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), path.clone()),
            (404, json!({ "errcode": "M_NOT_FOUND", "error": "not found" })),
        );
        assert_eq!(fetch_key_backup_preference(&server.home, USER, "tok").await, None);

        // Stable false wins even when legacy backup_disabled is absent or false.
        {
            let mut state = server.state.lock().unwrap();
            state
                .route_overrides
                .insert(("GET".into(), path.clone()), (200, json!({ "enabled": false })));
            state.route_overrides.insert(
                ("GET".into(), legacy_path.clone()),
                (200, json!({ "disabled": false })),
            );
        }
        assert_eq!(
            fetch_key_backup_preference(&server.home, USER, "tok").await,
            Some(false)
        );

        // Stable true wins even when legacy backup_disabled is true.
        {
            let mut state = server.state.lock().unwrap();
            state
                .route_overrides
                .insert(("GET".into(), path.clone()), (200, json!({ "enabled": true })));
            state.route_overrides.insert(
                ("GET".into(), legacy_path),
                (200, json!({ "disabled": true })),
            );
        }
        assert_eq!(
            fetch_key_backup_preference(&server.home, USER, "tok").await,
            Some(true)
        );

        // Malformed -> None
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), path.clone()),
            (200, json!({ "enabled": "false" })),
        );
        assert_eq!(fetch_key_backup_preference(&server.home, USER, "tok").await, None);

        // Writing preference sends PUT m.key_backup and never DELETEs any backup version.
        let dir = TestDir::new();
        let sdk = client_without_sync(
            &server.home,
            &dir.0,
            SavedSession {
                user_id: USER.into(),
                device_id: "DEV".into(),
                access_token: "tok".into(),
                refresh_token: None,
            },
        )
        .await;
        write_key_backup_preference(&sdk, false).await.unwrap();
        let state = server.state.lock().unwrap();
        assert_eq!(
            state.account_data.get(KEY_BACKUP_EVENT_TYPE),
            Some(&json!({ "enabled": false }))
        );
        assert!(state.requests.iter().any(|(m, p, body)| {
            m == "PUT"
                && p.ends_with(&format!("/account_data/{KEY_BACKUP_EVENT_TYPE}"))
                && body["enabled"] == json!(false)
        }));
        assert!(!state
            .requests
            .iter()
            .any(|(m, p, _)| m == "DELETE" && p.contains("/room_keys/version")));
    }
}
