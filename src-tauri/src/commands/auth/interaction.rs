use super::*;
use serde_json::{json, Value};
use tauri::Listener;
use tokio::sync::oneshot;

struct Subscription<'a>(&'a tauri::AppHandle, tauri::EventId, String);
impl Drop for Subscription<'_> {
    fn drop(&mut self) {
        self.0.unlisten(self.1);
        let _ = self.0.emit_to("main", "auth-prompt-ended", &self.2);
    }
}

// Browser fallback links include a UIAA session. Keep derived passwords, OAuth state
// and browser login tokens in Rust for the entire exchange.
pub(crate) async fn ask(
    app: &tauri::AppHandle,
    kind: &str,
    details: Value,
) -> Result<String, String> {
    let reply = format!("auth-answer-{}", uuid::Uuid::new_v4());
    let (tx, rx) = oneshot::channel();
    let _listener = Subscription(
        app,
        app.once(reply.clone(), move |e| {
            let _ = tx.send(serde_json::from_str::<String>(e.payload()).ok());
        }),
        reply.clone(),
    );
    app.emit_to(
        "main",
        "auth-prompt",
        json!({"kind":kind,"reply":reply,"details":details}),
    )
    .map_err(|_| "Could not display authentication request.")?;
    timeout(Duration::from_secs(600), rx)
        .await
        .map_err(|_| "Authentication timed out. Try again.")?
        .map_err(|_| "Authentication interrupted.")?
        .ok_or_else(|| "Authentication cancelled.".into())
}

pub(super) fn next_stage(challenge: &Value, interactive: bool) -> Result<String, String> {
    let completed = challenge["completed"].as_array();
    let remaining = |s: &&Value| !completed.is_some_and(|c| c.contains(s));
    challenge["flows"]
        .as_array()
        .ok_or("Missing registration options.")?
        .iter()
        .filter_map(|f| f["stages"].as_array())
        .filter_map(|stages| {
            let stages: Vec<_> = stages.iter().filter(remaining).collect();
            let score = stages
                .iter()
                .map(|s| match s.as_str()? {
                    "m.login.dummy" => Some(1),
                    "m.login.registration_token" => Some(2),
                    "m.login.terms" if interactive => Some(3),
                    "m.login.email.identity" if interactive => Some(4),
                    "m.login.recaptcha" | "m.login.msisdn" if interactive => Some(5),
                    _ => None,
                })
                .sum::<Option<usize>>()?;
            Some((score, stages.first()?.as_str()?))
        })
        .min_by_key(|(score, _)| *score)
        .map(|(_, s)| s.to_owned())
        .ok_or_else(|| "This homeserver requires a registration step Pax cannot complete.".into())
}

fn policies(challenge: &Value) -> Result<Value, String> {
    let invalid = "The homeserver sent invalid registration terms.";
    let policies = challenge["params"]["m.login.terms"]["policies"]
        .as_object()
        .filter(|p| !p.is_empty())
        .ok_or(invalid)?;
    let mut links = vec![];
    for policy in policies.values() {
        let language = policy
            .get("en")
            .or_else(|| policy.as_object()?.values().find(|v| v.is_object()))
            .ok_or(invalid)?;
        let url = discovery::https(language["url"].as_str().ok_or(invalid)?)?;
        let name = language["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(invalid)?;
        let version = policy["version"].as_str().ok_or(invalid)?;
        links.push(json!({"name":name,"url":url.as_str(),"version":version}));
    }
    Ok(Value::Array(links))
}

pub(super) async fn registration_auth(
    app: Option<&tauri::AppHandle>,
    http: &reqwest::Client,
    home: &str,
    challenge: &Value,
    token: &str,
    previous: Option<&str>,
) -> Result<Value, String> {
    let session = challenge["session"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("Missing registration session.")?;
    let stage = next_stage(challenge, app.is_some())?;
    let mut auth = json!({"type":stage,"session":session});
    let ui = || app.ok_or("This registration step requires confirmation.");
    let repeated = previous == Some(stage.as_str());
    match stage.as_str() {
        "m.login.dummy" if repeated => return Err("Registration was rejected.".into()),
        "m.login.dummy" => (),
        "m.login.registration_token" => {
            let token = if repeated || token.trim().is_empty() {
                ask(ui()?, "token", json!(repeated)).await?
            } else {
                token.to_owned()
            };
            auth["token"] = json!(token.trim());
        }
        "m.login.terms" => {
            if ask(ui()?, "terms", policies(challenge)?).await? != "accept" {
                return Err("Accept the terms to register.".into());
            }
        }
        "m.login.email.identity" => {
            let email = ask(ui()?, "email", json!(repeated)).await?;
            let secret = uuid::Uuid::new_v4().simple().to_string();
            let result: Value = http
                .post(format!(
                    "{home}/_matrix/client/v3/register/email/requestToken"
                ))
                .timeout(Duration::from_secs(25))
                .json(&json!({"email":email.trim(),"client_secret":secret,"send_attempt":1}))
                .send()
                .await
                .map_err(|_| "Could not request a verification email.")?
                .error_for_status()
                .map_err(|_| {
                    "The homeserver could not send a verification email. Check the address."
                })?
                .json()
                .await
                .map_err(|_| "Invalid email verification response.")?;
            let sid = result["sid"]
                .as_str()
                .ok_or("Missing email verification ID.")?;
            ask(ui()?, "verify", json!(email)).await?;
            auth["threepid_creds"] = json!({"sid":sid,"client_secret":secret});
        }
        "m.login.recaptcha" | "m.login.msisdn" => {
            let mut url = discovery::https(&format!(
                "{home}/_matrix/client/v3/auth/{stage}/fallback/web"
            ))?;
            url.query_pairs_mut().append_pair("session", session);
            ask(ui()?, "fallback", json!(url.as_str())).await?;
            auth = json!({"session":session});
        }
        _ => return Err("Unsupported registration step.".into()),
    }
    Ok(auth)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn negotiates_complete_supported_flows_only() {
        let mut challenge = json!({"flows":[{"stages":["m.login.dummy","other"]},
            {"stages":["m.login.terms","m.login.recaptcha"]},{"stages":["m.login.email.identity","m.login.terms"]}]});
        assert!(next_stage(&challenge, false).is_err());
        assert_eq!(
            next_stage(&challenge, true).unwrap(),
            "m.login.email.identity"
        );
        challenge["completed"] = json!(["m.login.email.identity"]);
        assert_eq!(next_stage(&challenge, true).unwrap(), "m.login.terms");
        assert!(policies(&challenge).is_err());
        challenge["params"] = json!({"m.login.terms":{"policies":{"tos":{"version":"2","en":{"name":"Terms","url":"https://example.org/terms"}}}}});
        assert_eq!(policies(&challenge).unwrap()[0]["name"], "Terms");
    }
}

pub(crate) async fn approve_keys(
    app: &tauri::AppHandle,
    client: &Client,
    challenge: &matrix_sdk::ruma::api::client::uiaa::UiaaInfo,
) -> Result<matrix_sdk::ruma::api::client::uiaa::AuthData, String> {
    use matrix_sdk::ruma::api::client::uiaa::{AuthData, AuthType, OAuth, OAuthParams};
    let session = challenge
        .session
        .clone()
        .ok_or("Missing verification session.")?;
    let (url, auth) = if let Some(params) = challenge
        .params::<OAuthParams>(&AuthType::OAuth)
        .map_err(|_| "Invalid authorization URL.")?
    {
        let mut auth = OAuth::new();
        auth.session = Some(session);
        (discovery::https(&params.url)?, AuthData::OAuth(auth))
    } else if challenge
        .flows
        .iter()
        .any(|flow| flow.stages.contains(&AuthType::Sso))
    {
        let mut url = discovery::https(&format!(
            "{}/_matrix/client/v3/auth/m.login.sso/fallback/web",
            client.homeserver().as_str().trim_end_matches('/')
        ))?;
        url.query_pairs_mut().append_pair("session", &session);
        (url, AuthData::fallback_acknowledgement(session))
    } else {
        return Err(
            "This homeserver does not offer browser verification for encryption setup.".into(),
        );
    };
    ask(app, "fallback", json!(url.as_str())).await?;
    Ok(auth)
}
