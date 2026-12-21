use super::{discovery, interaction::ask};
use reqwest::{Client, StatusCode, Url};
use serde_json::{json, Value};
use std::time::Duration;

pub(super) async fn verify(app: &tauri::AppHandle, home: &str, email: &str) -> Result<Value, String> {
    // Neither the secret nor the code should follow an HTTP redirect.
    let http = Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(|_| "Could not start email verification.")?;
    let verification = Verification::request(&http, home, email).await?;
    verification
        .confirm(&http, email, |kind, details| ask(app, kind, details))
        .await
}

struct Verification {
    sid: String,
    secret: String,
    submit_url: Option<Url>,
}

impl Verification {
    async fn request(http: &Client, home: &str, email: &str) -> Result<Self, String> {
        let secret = uuid::Uuid::new_v4().simple().to_string();
        let response = http
            .post(format!(
                "{home}/_matrix/client/v3/register/email/requestToken"
            ))
            .json(&json!({"email": email, "client_secret": secret, "send_attempt": 1}))
            .send()
            .await
            .map_err(|_| "Could not request a verification email.")?;
        if !response.status().is_success() {
            return Err(
                "The homeserver could not send a verification email. Check the address.".into(),
            );
        }
        let result: Value = response
            .json()
            .await
            .map_err(|_| "Invalid email verification response.")?;
        let sid = result["sid"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or("Missing email verification ID.")?;
        let submit_url = match result.get("submit_url") {
            None => None,
            Some(value) => {
                let invalid = "The homeserver sent an invalid email verification URL.";
                let url = discovery::https(value.as_str().ok_or(invalid)?).map_err(|_| invalid)?;
                if url.fragment().is_some() {
                    return Err(invalid.into());
                }
                Some(url)
            }
        };
        Ok(Self {
            sid: sid.to_owned(),
            secret,
            submit_url,
        })
    }

    async fn confirm<F>(
        self,
        http: &Client,
        email: &str,
        mut prompt: impl FnMut(&'static str, Value) -> F,
    ) -> Result<Value, String>
    where
        F: std::future::Future<Output = Result<String, String>>,
    {
        if let Some(url) = self.submit_url {
            let origin = url.origin().ascii_serialization();
            let mut retry = false;
            loop {
                let code = prompt(
                    "emailCode",
                    json!({"email": email, "origin": origin, "retry": retry}),
                )
                .await?;
                if code.trim().is_empty() {
                    return Err("Enter the verification code from your email.".into());
                }
                // Matrix tokens are opaque. Preserve the user's exact input.
                let response = http
                    .post(url.clone())
                    .json(&json!({"sid": self.sid, "client_secret": self.secret, "token": code}))
                    .send()
                    .await
                    .map_err(|_| "Could not submit the email verification code.")?;
                if code_accepted(response).await? {
                    break;
                }
                retry = true;
            }
        } else {
            prompt("verify", json!(email)).await?;
        }
        Ok(json!({"sid": self.sid, "client_secret": self.secret}))
    }
}

async fn code_accepted(response: reqwest::Response) -> Result<bool, String> {
    let invalid = "Invalid email verification response.";
    match response.status() {
        StatusCode::OK => {
            let body: Value = response.json().await.map_err(|_| invalid)?;
            body["success"].as_bool().ok_or_else(|| invalid.into())
        }
        StatusCode::BAD_REQUEST => {
            let body: Value = response.json().await.map_err(|_| invalid)?;
            match body["errcode"].as_str() {
                Some("M_TOKEN_INCORRECT") => Ok(false),
                Some("M_SESSION_EXPIRED") => {
                    Err("The code expired. Restart registration to get a new code.".into())
                }
                _ => Err("The server rejected email verification. Restart registration.".into()),
            }
        }
        StatusCode::TOO_MANY_REQUESTS => {
            Err("Too many verification attempts. Wait a moment and try again.".into())
        }
        _ => Err("Could not verify your email. Try again.".into()),
    }
}

#[cfg(test)]
#[path = "email_tests.rs"]
mod tests;
