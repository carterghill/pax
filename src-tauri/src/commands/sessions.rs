use std::sync::Arc;

use matrix_sdk::{
    ruma::{
        api::client::{
            discovery::get_authorization_server_metadata::v1::{
                AccountManagementAction, AccountManagementActionData, DeviceDeleteData,
            },
            uiaa::{AuthData, AuthType, Dummy, Password, UserIdentifier},
        },
        MilliSecondsSinceUnixEpoch, OwnedDeviceId,
    },
    Client,
};
use serde::{Deserialize, Serialize};
use tauri::State;
use zeroize::Zeroizing;

use super::{
    auth, get_client,
    pax_auth::{self, AccountMode},
};
use crate::{AppState, AuthConfig};

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod tests;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    device_id: OwnedDeviceId,
    display_name: Option<String>,
    last_seen_ip: Option<String>,
    last_seen_ts: Option<MilliSecondsSinceUnixEpoch>,
    current: bool,
}

async fn account_client(state: &AppState, expected_user_id: &str) -> Result<Client, String> {
    let client = get_client(state).await?;
    if client.user_id().map(|u| u.as_str()) != Some(expected_user_id) {
        return Err("The signed-in account changed. Reopen Sessions settings.".into());
    }
    Ok(client)
}

#[tauri::command]
pub async fn list_sessions(
    state: State<'_, Arc<AppState>>,
    expected_user_id: String,
) -> Result<Vec<Session>, String> {
    let client = account_client(&state, &expected_user_id).await?;
    sessions(&client).await
}

async fn sessions(client: &Client) -> Result<Vec<Session>, String> {
    let current = client.device_id().ok_or("Missing current session ID.")?;
    let response = client
        .devices()
        .await
        .map_err(|_| "Could not load sessions. Check your connection and try again.")?;
    let mut sessions: Vec<_> = response
        .devices
        .into_iter()
        .map(|device| Session {
            current: device.device_id.as_str() == current.as_str(),
            device_id: device.device_id,
            display_name: device.display_name,
            last_seen_ip: device.last_seen_ip,
            last_seen_ts: device.last_seen_ts,
        })
        .collect();
    sessions.sort_by_key(|s| (!s.current, std::cmp::Reverse(s.last_seen_ts)));
    Ok(sessions)
}

#[tauri::command]
pub async fn rename_session(
    state: State<'_, Arc<AppState>>,
    expected_user_id: String,
    device_id: OwnedDeviceId,
    name: String,
) -> Result<(), String> {
    let client = account_client(&state, &expected_user_id).await?;
    rename(&client, device_id, &name).await
}

async fn rename(client: &Client, device_id: OwnedDeviceId, name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err("Enter a session name on a single line.".into());
    }
    client
        .rename_device(&device_id, name)
        .await
        .map_err(|_| "Could not rename this session. Refresh the list and try again.")?;
    Ok(())
}

#[derive(Deserialize)]
pub struct PasswordResponse {
    session: Option<String>,
    password: String,
}

#[derive(Serialize, Debug, PartialEq)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum SignOutResult {
    SignedOut,
    ManagementOpened,
    PasswordRequired { session: Option<String> },
}

#[tauri::command]
pub async fn sign_out_session(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
    expected_user_id: String,
    device_id: OwnedDeviceId,
    verification: Option<PasswordResponse>,
) -> Result<SignOutResult, String> {
    // Keep the client and its sign-in mode together across account changes.
    let _operation = state.encryption.operation.lock().await;
    let client = account_client(&state, &expected_user_id).await?;
    let mode = *state.account_mode.lock().await;
    let prompt = auth::interaction::ask(
        &app,
        "passwordMode",
        serde_json::json!({
            "userId": expected_user_id,
            "homeserver": client.homeserver().as_str(),
            "signOutDeviceId": device_id,
        }),
    );
    sign_out(
        &client,
        device_id,
        verification,
        mode,
        &state.http_client,
        &state.auth_config,
        prompt,
        |url| auth::browser::open(&app, url),
    )
    .await
}

async fn sign_out(
    client: &Client,
    device_id: OwnedDeviceId,
    verification: Option<PasswordResponse>,
    mode: AccountMode,
    http: &reqwest::Client,
    config: &AuthConfig,
    prompt: impl std::future::Future<Output = Result<String, String>>,
    open: impl FnOnce(&reqwest::Url) -> Result<(), String>,
) -> Result<SignOutResult, String> {
    let meta = client.session_meta().ok_or("Missing current session.")?;
    if device_id == meta.device_id {
        return Err("Use Account settings to sign out of this device.".into());
    }

    // SSO bridges can issue legacy tokens even when the provider manages devices.
    // Only a server that explicitly lacks OAuth may use legacy deletion.
    let oauth = client.oauth();
    match oauth.server_metadata().await {
        Ok(metadata) => {
            let url = if metadata
                .is_account_management_action_supported(&AccountManagementAction::DeviceDelete)
            {
                metadata.account_management_url_with_action(
                    AccountManagementActionData::DeviceDelete(DeviceDeleteData::new(&device_id)),
                )
            } else {
                metadata.account_management_uri
            }
            .ok_or("No account management page is available. Contact your provider to sign out this device.")?;
            open(&url)?;
            return Ok(SignOutResult::ManagementOpened);
        }
        Err(error) if error.is_not_supported() && oauth.client_id().is_none() => {}
        Err(_) => {
            return Err(
                "Could not check how your server manages sessions. Please try again.".into(),
            )
        }
    }

    let auth = if let Some(response) = verification {
        let password = Zeroizing::new(response.password);
        let user = &meta.user_id;
        // A different device may have converted the account since we logged in.
        // Never fall back to sending a Pax password as a Matrix credential.
        let (mode, _) = auth::password_mode(
            http,
            client.homeserver().as_str(),
            user.as_str(),
            mode == AccountMode::Pax,
            auth::ProfileUse::PasswordVerification,
            prompt,
        )
        .await?;
        let credential = match mode {
            AccountMode::Pax => {
                pax_auth::ensure_trusted(client.homeserver().as_str(), config)?;
                pax_auth::derive(user.as_str(), &password).await?.credential
            }
            AccountMode::Matrix => password,
        };
        let mut auth = Password::new(
            UserIdentifier::from(user.to_owned()),
            credential.to_string(),
        );
        auth.session = response.session;
        Some(AuthData::Password(auth))
    } else {
        None
    };

    let devices = [device_id];
    let failure = "Could not sign out this session. Refresh the list and try again.";
    let error = match client.delete_devices(&devices, auth).await {
        Ok(_) => return Ok(SignOutResult::SignedOut),
        Err(error) => error,
    };
    let challenge = error.as_uiaa_response().ok_or(failure)?;
    let session = challenge.session.clone();
    if challenge
        .flows
        .iter()
        .any(|flow| flow.stages == [AuthType::Dummy])
    {
        let mut dummy = Dummy::new();
        dummy.session = session;
        client
            .delete_devices(&devices, Some(AuthData::Dummy(dummy)))
            .await
            .map_err(|_| failure)?;
        return Ok(SignOutResult::SignedOut);
    }
    if challenge
        .flows
        .iter()
        .any(|flow| flow.stages == [AuthType::Password])
    {
        return Ok(SignOutResult::PasswordRequired { session });
    }
    Err(
        "The homeserver requires a verification method Pax does not support for remote sign-out."
            .into(),
    )
}
