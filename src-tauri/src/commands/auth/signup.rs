//! Only /register establishes the account ID. Keep the original device and
//! enough non-secret state to resume either side of a Matrix password change.
use super::{
    credentials_path, discover_sign_in, initial_sync, install_session, password_change,
    progress, request_password_session, restore_authenticated_client, save_client_session,
    stage_password_session, stop_previous_session, validate_password_session, AppState,
    AvatarCache, PasswordLoginError, ProfileUse, SavedSession,
};
use crate::commands::pax_auth::{self, AccountMode, Descriptor, Enrollment, MappedSignup, PaxKeys};
use crate::crypto_store::OpenMode;
use matrix_sdk::{ruma::UserId, Client};
use serde::Serialize;

#[derive(Serialize)]
#[serde(untagged)]
pub enum RegistrationError {
    Message(String),
    Created {
        #[serde(rename = "userId")]
        user_id: String,
        message: String,
    },
}

impl From<String> for RegistrationError {
    fn from(message: String) -> Self {
        Self::Message(message)
    }
}

impl From<&str> for RegistrationError {
    fn from(message: &str) -> Self {
        Self::Message(message.into())
    }
}

pub(super) fn registered(
    home: &str,
    requested: &str,
    session: &SavedSession,
    store_dir: String,
) -> Enrollment {
    Enrollment {
        user_id: session.user_id.clone(),
        homeserver: home.to_owned(),
        store_dir,
        device_id: Some(session.device_id.clone()),
        mapped_signup: (requested != session.user_id).then(|| MappedSignup {
            requested_id: requested.to_owned(),
            credential_pending: true,
        }),
        registered: true,
        ready: false,
    }
}

// A renamed localpart is valid. A different account domain needs the operator
// to correct discovery before we send a credential derived for that domain.
fn check_domain(record: &Enrollment, server_name: Option<&str>) -> Result<(), String> {
    let Some(mapping) = &record.mapped_signup else {
        return Ok(());
    };
    let requested = UserId::parse(&mapping.requested_id).map_err(|_| "Invalid registration ID")?;
    let assigned = UserId::parse(&record.user_id).map_err(|_| "Invalid assigned account ID")?;
    if assigned.server_name().as_str() != server_name.unwrap_or(requested.server_name().as_str()) {
        return Err("The assigned account domain differs from the expected domain. Check homeserver discovery or PAX_SERVER_NAME before resuming setup.".into());
    }
    Ok(())
}

pub(super) enum Credential {
    Registration(PaxKeys),
    Assigned(PaxKeys),
}

#[cfg(test)]
#[path = "signup_tests.rs"]
mod tests;

async fn bind_credential(
    http: &reqwest::Client,
    client: &Client,
    record: &Enrollment,
    credential: Credential,
    password: &str,
) -> Result<PaxKeys, String> {
    let original = match credential {
        Credential::Assigned(keys) => return Ok(keys),
        Credential::Registration(keys) if record.mapped_signup.is_none() => return Ok(keys),
        Credential::Registration(keys) => keys,
    };
    password_change::check_password_change(http, client).await?;
    let assigned = pax_auth::derive(&record.user_id, password).await?;
    password_change::change_password(http, client, &original.credential, &assigned.credential)
        .await
        .map_err(|_| "The homeserver did not confirm the login credential for the assigned ID. Retry on this device.")?;
    Ok(assigned)
}

pub(super) async fn finish(
    state: &AppState,
    app: &tauri::AppHandle,
    mut record: Enrollment,
    session: SavedSession,
    credential: Credential,
    password: &str,
    persist_session: bool,
    server_name: Option<&str>,
) -> Result<String, String> {
    let mode = AccountMode::Pax;
    validate_password_session(&session, &record.user_id, record.device_id.as_deref())?;
    stage_password_session(
        &credentials_path(app)?,
        &record.homeserver,
        &session,
        &record.store_dir,
        mode,
        persist_session,
    )?;
    check_domain(&record, server_name)?;
    stop_previous_session(state).await;
    let client = restore_authenticated_client(
        app, &record.homeserver, &session, &record.store_dir, mode, OpenMode::Migrate, None,
    ).await?;
    progress(app, "Setting up encrypted history…");
    enroll(&state.http_client, &client, &mut record, credential, password, |r| {
        pax_auth::save_enrollment(app, r)
    }).await?;
    if persist_session {
        save_client_session(app, &client, &record.store_dir, mode)?;
    }
    install_session(state, client, mode, record.store_dir, false, AvatarCache::Clear).await
}

async fn enroll(
    http: &reqwest::Client,
    client: &Client,
    record: &mut Enrollment,
    credential: Credential,
    password: &str,
    save: impl Fn(&Enrollment) -> Result<(), String>,
) -> Result<(), String> {
    let keys = bind_credential(http, client, record, credential, password).await?;
    if let Some(mapping) = &mut record.mapped_signup {
        mapping.credential_pending = false;
        // Normal Pax sign-in can resume all later steps with the assigned ID.
        save(record)?;
    }
    let pending = Descriptor::new(&record.user_id, AccountMode::Pax, false);
    pax_auth::publish(http, client, &pending).await?;
    initial_sync(client).await?;
    pax_auth::complete_enrollment(http, client, &keys, true).await?;
    record.mapped_signup = None;
    record.ready = true;
    save(record)
}

pub(super) async fn resume(
    http: &reqwest::Client,
    record: &Enrollment,
    password: &str,
    server_name: Option<&str>,
    config: &crate::AuthConfig,
) -> Result<(SavedSession, Credential), String> {
    let home = &record.homeserver;
    let user = &record.user_id;
    pax_auth::ensure_trusted(home, config)?;
    check_domain(record, server_name)?;
    let mapping = record.mapped_signup.as_ref()
        .filter(|m| m.credential_pending)
        .ok_or("Missing pending registration ID")?;
    let device = record.device_id.as_deref().ok_or("The original signup device is unavailable. Contact your homeserver administrator.")?;
    let descriptor = discover_sign_in(http, home, user, true, ProfileUse::SignIn).await?;
    if descriptor.is_some() {
        return Err("The account already has sign-in settings. Setup stopped to preserve them.".into());
    }

    // The change may have committed just before a timeout or crash. Retry the
    // registration credential only after an explicit credential rejection.
    let assigned = pax_auth::derive(user, password).await?;
    let result = match request_password_session(http, home, user, &assigned.credential, Some(device)).await {
        Ok(session) => (session, Credential::Assigned(assigned)),
        Err(PasswordLoginError::Rejected) => {
            let original = pax_auth::derive(&mapping.requested_id, password).await?;
            let session = request_password_session(http, home, user, &original.credential, Some(device))
                .await
                .map_err(PasswordLoginError::message)?;
            (session, Credential::Registration(original))
        }
        Err(e) => return Err(e.message()),
    };
    validate_password_session(&result.0, user, Some(device))?;
    Ok(result)
}
