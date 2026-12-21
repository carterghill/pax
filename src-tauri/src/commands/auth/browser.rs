use super::*;
use matrix_sdk::{
    authentication::oauth::{
        registration::{ApplicationType, ClientMetadata, Localized, OAuthGrantType},
        ClientId, OAuthSession, UserSession,
    },
    ruma::{api::client::discovery::get_authorization_server_metadata::v1::Prompt, serde::Raw},
    utils::UrlOrQuery,
};
use reqwest::Url;
use tauri_plugin_opener::OpenerExt;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum BrowserSession {
    Sso,
    OAuth { client_id: String },
}

pub(crate) async fn restore(
    client: &Client,
    saved: &SavedSession,
    browser: Option<&BrowserSession>,
) -> Result<(), String> {
    let meta = SessionMeta {
        user_id: matrix_sdk::ruma::UserId::parse(&saved.user_id)
            .map_err(|_| "Invalid saved Matrix user ID")?,
        device_id: saved.device_id.clone().into(),
    };
    let tokens = saved.tokens();
    match browser {
        Some(BrowserSession::OAuth { client_id }) => {
            client
                .restore_session(OAuthSession {
                    client_id: ClientId::new(client_id.clone()),
                    user: UserSession { meta, tokens },
                })
                .await
        }
        _ => client.restore_session(MatrixSession { meta, tokens }).await,
    }
    .map_err(|_| "Could not restore the saved Matrix session.".into())
}

fn callback(request: &str, expected: &Url, state: Option<&str>) -> Option<Url> {
    let mut lines = request.split("\r\n");
    let mut parts = lines.next()?.split_whitespace();
    if parts.next()? != "GET" {
        return None;
    }
    let target = parts.next()?;
    if target.split_once('?')?.0 != expected.path() {
        return None;
    }
    let host = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("host"))?
        .1
        .trim();
    if host != format!("127.0.0.1:{}", expected.port()?) {
        return None;
    }
    let url = expected.join(target).ok()?;
    let parameter = if state.is_some() {
        "state"
    } else {
        "loginToken"
    };
    let mut pairs = url.query_pairs().filter(|(k, _)| k == parameter);
    let (_, value) = pairs.next()?;
    if value.is_empty() || pairs.next().is_some() || state.is_some_and(|s| value != s) {
        return None;
    }
    Some(url)
}

async fn listen(listener: TcpListener, redirect: Url, state: Option<&str>) -> Result<Url, String> {
    loop {
        let (mut socket, _) = listener
            .accept()
            .await
            .map_err(|_| "Could not receive browser sign-in.")?;
        let mut bytes = [0u8; 16384];
        let request = timeout(Duration::from_secs(3), async {
            let mut len = 0;
            while len < bytes.len() {
                let n = socket.read(&mut bytes[len..]).await.ok()?;
                if n == 0 {
                    break;
                }
                len += n;
                if bytes[..len].windows(4).any(|w| w == b"\r\n\r\n") {
                    return callback(std::str::from_utf8(&bytes[..len]).ok()?, &redirect, state);
                }
            }
            None
        })
        .await
        .ok()
        .flatten();
        let reply = if request.is_some() {
            "HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\nReturn to Pax to finish signing in. You can close this tab."
        } else {
            "HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n"
        };
        let _ = socket.write_all(reply.as_bytes()).await;
        if let Some(url) = request {
            return Ok(url);
        }
    }
}

fn open(app: &tauri::AppHandle, url: &Url) -> Result<(), String> {
    discovery::https(url.as_str())?;
    app.opener()
        .open_url(url.as_str(), None::<&str>)
        .map_err(|_| "Could not open the browser.".into())
}

async fn authorize(
    app: &tauri::AppHandle,
    home: &str,
    oauth: bool,
    signup: bool,
    rel: &str,
) -> Result<(Client, BrowserSession), String> {
    let http = discovery::discovery_http()?;
    let methods = discovery::advertised(&http, home).await?;
    if (oauth && (!methods.oauth || (signup && !methods.oauth_signup))) || (!oauth && !methods.sso)
    {
        return Err("The homeserver no longer offers this sign-in method.".into());
    }
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|_| "Cannot listen for browser sign-in.")?;
    let addr = listener
        .local_addr()
        .map_err(|_| "Cannot get browser callback address.")?;
    let redirect = Url::parse(&format!("http://{addr}/callback/{}", uuid::Uuid::new_v4()))
        .map_err(|_| "Cannot prepare browser sign-in.")?;
    if oauth {
        let base = app_data_dir(app)?;
        let root = crypto_store::session_path(&base, rel)?;
        let store = crypto_store::config(&base, &root, OpenMode::Migrate).await?;
        // finish_login activates the Olm machine. Use the final encrypted store from the start.
        // Leave backup creation to recovery setup until the account preference is known.
        let client = build_client_for_mode(home, store, AccountMode::Matrix, false).await?;
        let mut metadata = ClientMetadata::new(
            ApplicationType::Native,
            vec![OAuthGrantType::AuthorizationCode {
                redirect_uris: vec![redirect.clone()],
            }],
            Localized::new(
                Url::parse("https://github.com/carterghill/pax").unwrap(),
                [],
            ),
        );
        metadata.client_name = Some(Localized::new("Pax".to_owned(), []));
        let registration = Raw::new(&metadata).map_err(|_| "Invalid OAuth client metadata.")?;
        let auth = client.oauth();
        let mut request = auth.login(redirect.clone(), None, Some(registration.into()), None);
        if signup {
            request = request.prompt(vec![Prompt::Create]);
        }
        let data = request
            .build()
            .await
            .map_err(|_| "Could not register Pax or start OAuth with this homeserver.")?;
        open(app, &data.url)?;
        let url = listen(listener, redirect, Some(data.state.secret())).await?;
        progress(app, "Completing sign-in…");
        auth.finish_login(UrlOrQuery::Url(url))
            .await
            .map_err(|_| "OAuth was cancelled or could not be completed.")?;
        let client_id = auth
            .client_id()
            .ok_or("Missing OAuth client ID.")?
            .as_str()
            .to_owned();
        let session = SavedSession::from_client(&client)?;
        persist_refreshed_tokens(&client, credentials_path(app)?, &session)?;
        Ok((client, BrowserSession::OAuth { client_id }))
    } else {
        let mut url = Url::parse(&format!("{home}/_matrix/client/v3/login/sso/redirect"))
            .map_err(|_| "Invalid SSO URL.")?;
        url.query_pairs_mut()
            .append_pair("redirectUrl", redirect.as_str())
            .append_pair("action", if signup { "register" } else { "login" });
        open(app, &url)?;
        let callback = listen(listener, redirect, None).await?;
        let token = callback
            .query_pairs()
            .find(|(k, _)| k == "loginToken")
            .ok_or("Missing SSO token.")?
            .1;
        progress(app, "Completing sign-in…");
        let response = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none())
            .build().map_err(|_| "Cannot start SSO exchange.")?
            .post(format!("{home}/_matrix/client/v3/login"))
            .timeout(Duration::from_secs(30))
            .json(&serde_json::json!({"type":"m.login.token","token":token,"refresh_token":true,"initial_device_display_name":"Pax"}))
            .send().await.map_err(|_| "Could not contact the homeserver.")?
            .error_for_status().map_err(|_| "The homeserver rejected the SSO token.")?;
        let session =
            session_from_response(&response.json().await.map_err(|_| "Invalid SSO response.")?)?;
        let client = restore_authenticated_client(
            app,
            home,
            &session,
            rel,
            AccountMode::Matrix,
            OpenMode::Migrate,
            None,
        )
        .await?;
        Ok((client, BrowserSession::Sso))
    }
}

#[tauri::command]
pub async fn browser_login(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
    homeserver: String,
    oauth: bool,
    signup: bool,
    persist_session: bool,
) -> Result<String, String> {
    let _operation = state.encryption.operation.lock().await;
    let home = discovery::destination(&homeserver, &state.auth_config)?;
    let rel = format!("matrix_sessions/browser_{}", uuid::Uuid::new_v4());
    let (client, method) = tokio::select! {
        result = authorize(&app, &home, oauth, signup, &rel) => result?,
        _ = interaction::ask(&app, "browser", serde_json::Value::Null) => return Err("Browser sign-in cancelled or timed out.".into()),
    };
    #[cfg(target_os = "android")]
    let _cold_store = crate::call_notifications::android::COLD_STORE.lock().await;
    let user = client
        .user_id()
        .ok_or("Missing browser account ID.")?
        .as_str();
    if pax_auth::read_enrollment(&app, &home, user)?.is_some_and(|e| e.registered || e.ready)
        || super::super::account_conversion::read_journal(&app, &home, user)?
            .is_some_and(|j| !j.record.complete)
    {
        return Err(
            "This account requires password sign-in to protect its existing recovery setup.".into(),
        );
    }
    if let Ok(Some(descriptor)) = pax_auth::discover(&state.http_client, &home, user).await {
        if descriptor.mode == AccountMode::Pax || descriptor.state == "converting" {
            return Err("Use password sign-in to keep this account's recovery setup.".into());
        }
    }
    let previous = state.client.lock().await.clone();
    let saved = read_credentials(&app)?;
    stop_previous_session(&state).await;
    transfer_previous_room_keys(&app, &client, previous, saved).await?;
    progress(&app, "Loading your conversations…");
    initial_sync(&client).await?;
    if persist_session {
        save_session(&app, &client, &rel, AccountMode::Matrix, Some(method))?;
    } else {
        clear_saved_credentials(app.clone())?;
    }
    install_session(&state, client, AccountMode::Matrix, rel, true).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn oauth_and_sso_restore_their_own_token_protocol() {
        let session = SavedSession {
            user_id: "@alice:example.org".into(),
            device_id: "BROWSER".into(),
            access_token: "test-access".into(),
            refresh_token: Some("test-refresh".into()),
        };
        for method in [
            BrowserSession::Sso,
            BrowserSession::OAuth {
                client_id: "registered".into(),
            },
        ] {
            let client = client_builder()
                .unwrap()
                .homeserver_url("http://127.0.0.1:9")
                .server_versions([matrix_sdk::ruma::api::MatrixVersion::V1_11])
                .build()
                .await
                .unwrap();
            let encoded = serde_json::to_string(&method).unwrap();
            let decoded = serde_json::from_str(&encoded).unwrap();
            restore(&client, &session, Some(&decoded)).await.unwrap();
            assert_eq!(
                client.oauth().client_id().map(|id| id.as_str()),
                matches!(method, BrowserSession::OAuth { .. }).then_some("registered")
            );
            let saved = SavedSession::from_client(&client).unwrap();
            assert_eq!(saved.refresh_token, session.refresh_token);
            assert_eq!(saved.device_id, session.device_id);
        }
    }

    #[tokio::test]
    async fn loopback_ignores_unrelated_requests_then_returns_callback() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!(
            "http://{}/callback/random",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let task = tokio::spawn(listen(listener, url.clone(), None));
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(4))
            .build()
            .unwrap();
        let response = http
            .get(url.join("/favicon.ico").unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
        let mut login = url.clone();
        login
            .query_pairs_mut()
            .append_pair("loginToken", "test+token");
        let response = http.get(login.clone()).send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert!(!response.text().await.unwrap().contains("token"));
        assert_eq!(task.await.unwrap().unwrap(), login);
    }

    #[test]
    fn callback_is_bound_to_listener_path_and_oauth_state() {
        let url = Url::parse("http://127.0.0.1:1234/callback/random").unwrap();
        let request =
            "GET /callback/random?code=test&state=abc HTTP/1.1\r\nHost: 127.0.0.1:1234\r\n\r\n";
        assert!(callback(request, &url, Some("abc")).is_some());
        assert!(callback(request, &url, Some("bad")).is_none());
        assert!(callback(&request.replace("random", "other"), &url, Some("abc")).is_none());
        assert!(callback(&request.replace("127.0.0.1", "other"), &url, Some("abc")).is_none());
        assert!(callback(request, &url, None).is_none());
        assert!(callback(&request.replace("code", "loginToken"), &url, None).is_some());
    }
}
