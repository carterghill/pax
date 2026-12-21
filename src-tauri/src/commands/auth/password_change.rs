//! Matrix password changes used by account conversion and remapped signup.
use std::time::Duration;

use matrix_sdk::Client;
use serde_json::{json, Value};

pub(in crate::commands) async fn check_password_change(http: &reqwest::Client, client: &Client) -> Result<(), String> {
    let response = http
        .get(format!(
            "{}/_matrix/client/v3/capabilities",
            client.homeserver().as_str().trim_end_matches('/')
        ))
        .bearer_auth(client.access_token().ok_or("Not signed in")?)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|_| "Could not check whether this account can change its password")?;
    if !response.status().is_success() {
        return Err("Could not check whether this account can change its password".into());
    }
    let value: Value = response
        .json()
        .await
        .map_err(|_| "Invalid account capabilities")?;
    if !value["capabilities"].is_object() {
        return Err("Invalid account capabilities".into());
    }
    if value["capabilities"]["m.change_password"]["enabled"].as_bool() == Some(false) {
        return Err("This homeserver does not allow password changes for this account.".into());
    }
    Ok(())
}

/// UIAA uses only the old Matrix password; the new memorable password is never
/// an authentication field. Keep this request bounded and redact server bodies.
pub(in crate::commands) async fn change_password(
    http: &reqwest::Client,
    client: &Client,
    old: &str,
    credential: &str,
) -> Result<(), String> {
    let mut body = json!({"new_password":credential,"logout_devices":false});
    for attempt in 0..4 {
        let response = http.post(format!("{}/_matrix/client/v3/account/password",client.homeserver().as_str().trim_end_matches('/')))
            .bearer_auth(client.access_token().ok_or("Not signed in")?).timeout(Duration::from_secs(30))
            .json(&body).send().await.map_err(|_| "The password-change response was interrupted. Retry with the same new Pax password to finish safely.")?;
        if response.status().is_success() {
            return Ok(());
        }
        if response.status() != reqwest::StatusCode::UNAUTHORIZED || attempt == 3 {
            return Err("The homeserver did not confirm the password change. Check your current Matrix password and retry with the same new Pax password.".into());
        }
        let challenge: Value = response
            .json()
            .await
            .map_err(|_| "Invalid password-change challenge")?;
        if challenge.get("errcode").is_some() {
            return Err("The homeserver rejected your current Matrix password. Retry with the same new Pax password.".into());
        }
        let completed = challenge["completed"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let flow = challenge["flows"].as_array().and_then(|flows| flows.iter().find(|flow| {
            flow["stages"].as_array().is_some_and(|stages| stages.iter().all(|s| matches!(s.as_str(),Some("m.login.password"|"m.login.dummy"))))
        })).ok_or("This account requires a password-change verification method Pax does not support yet")?;
        let next = flow["stages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| !completed.contains(s))
            .and_then(Value::as_str)
            .ok_or("The password-change challenge did not make progress")?;
        let session = challenge["session"]
            .as_str()
            .ok_or("Missing password-change session")?;
        body["auth"] = match next {
            "m.login.password" => {
                if old.is_empty() {
                    return Err(
                        "Enter your current Matrix password to finish switching sign-in methods."
                            .into(),
                    );
                }
                json!({"type":next,"session":session,"identifier":{"type":"m.id.user","user":client.user_id().ok_or("Not signed in")?.as_str()},"password":old})
            }
            _ => json!({"type":next,"session":session}),
        };
    }
    Err("Could not complete the password change".into())
}
