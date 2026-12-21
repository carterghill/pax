use super::*;
use crate::commands::pax_auth::{
    tests::{unexpected_prompt, Server, USER},
    Descriptor, PROFILE_FIELD,
};
use auth::browser::BrowserSession;
use serde_json::json;

const DELETE: &str = "/_matrix/client/v3/delete_devices";
const METADATA: &str = "/_matrix/client/v1/auth_metadata";

fn set_metadata(server: &Server, status: u16, body: serde_json::Value) {
    server
        .state
        .lock()
        .unwrap()
        .route_overrides
        .insert(("GET".into(), METADATA.into()), (status, body));
}

fn provider() -> serde_json::Value {
    json!({
        "issuer":"https://id.example.org",
        "authorization_endpoint":"https://id.example.org/authorize",
        "token_endpoint":"https://id.example.org/token",
        "revocation_endpoint":"https://id.example.org/revoke",
        "grant_types_supported":["authorization_code","refresh_token"],
        "response_types_supported":["code"],
        "response_modes_supported":["query","fragment"],
        "code_challenge_methods_supported":["S256"],
        "account_management_uri":"https://id.example.org/manage?lang=en",
        "account_management_actions_supported":["org.matrix.device_delete"]
    })
}

async fn setup(browser: Option<BrowserSession>) -> (Server, Client) {
    let server = Server::start().await;
    set_metadata(
        &server,
        404,
        json!({"errcode":"M_UNRECOGNIZED","error":"Unknown endpoint"}),
    );
    let client = auth::client_builder()
        .unwrap()
        .homeserver_url(&server.home)
        .request_config(matrix_sdk::config::RequestConfig::new().disable_retry())
        .build()
        .await
        .unwrap();
    auth::browser::restore(
        &client,
        &auth::SavedSession {
            user_id: USER.into(),
            device_id: "HERE".into(),
            access_token: "token".into(),
            refresh_token: None,
        },
        browser.as_ref(),
    )
    .await
    .unwrap();
    (server, client)
}

fn unexpected_browser(_: &reqwest::Url) -> Result<(), String> {
    panic!("unexpected browser launch")
}

async fn management_page(client: &Client, device: &str) -> Result<reqwest::Url, String> {
    let mut opened = None;
    let result = sign_out(
        client,
        device.into(),
        None,
        AccountMode::Matrix,
        &reqwest::Client::new(),
        &AuthConfig::default(),
        unexpected_prompt(),
        |url| {
            // Apply the same check as browser::open, even on our HTTP test server.
            opened = Some(auth::discovery::https(url.as_str())?);
            Ok(())
        },
    )
    .await?;
    assert_eq!(
        serde_json::to_value(result).unwrap(),
        json!({"status":"managementOpened"})
    );
    Ok(opened.expect("account management page was not opened"))
}

fn assert_no_deletion(server: &Server) {
    let state = server.state.lock().unwrap();
    assert!(!state.requests.iter().any(|(_, path, _)| path == DELETE));
}

#[tokio::test]
async fn oauth_and_bridged_sso_open_the_selected_device_without_deleting_it() {
    for method in [
        BrowserSession::OAuth {
            client_id: "registered".into(),
        },
        BrowserSession::Sso,
    ] {
        let (server, client) = setup(Some(method)).await;
        set_metadata(&server, 200, provider());
        let url = management_page(&client, "PHONE&other=1").await.unwrap();
        assert_eq!(
            url.as_str(),
            "https://id.example.org/manage?lang=en&action=org.matrix.device_delete&device_id=PHONE%26other%3D1"
        );
        assert_no_deletion(&server);
    }
}

#[tokio::test]
async fn opens_general_page_when_device_deletion_is_not_advertised() {
    let (server, client) = setup(Some(BrowserSession::Sso)).await;
    let mut metadata = provider();
    metadata["account_management_actions_supported"] = json!(["org.matrix.profile"]);
    set_metadata(&server, 200, metadata);
    let url = management_page(&client, "PHONE").await.unwrap();
    assert_eq!(url.as_str(), "https://id.example.org/manage?lang=en");
    assert_no_deletion(&server);
}

#[tokio::test]
async fn oauth_never_falls_back_to_legacy_deletion_on_provider_errors() {
    let (server, client) = setup(Some(BrowserSession::OAuth {
        client_id: "registered".into(),
    }))
    .await;
    let mut missing = provider();
    missing
        .as_object_mut()
        .unwrap()
        .remove("account_management_uri");
    let mut unsafe_url = provider();
    unsafe_url["account_management_uri"] = json!("http://id.example.org/manage");
    for (status, body) in [
        (
            404,
            json!({"errcode":"M_UNRECOGNIZED","error":"Unknown endpoint"}),
        ),
        (200, missing),
        (200, unsafe_url),
    ] {
        set_metadata(&server, status, body);
        assert!(management_page(&client, "PHONE").await.is_err());
    }
    assert_no_deletion(&server);
}

#[tokio::test]
async fn failed_sso_discovery_does_not_authorize_legacy_deletion() {
    let (server, client) = setup(Some(BrowserSession::Sso)).await;
    set_metadata(&server, 200, json!({"issuer":"invalid"}));
    assert!(management_page(&client, "PHONE").await.is_err());
    assert_no_deletion(&server);
}

#[tokio::test]
async fn lists_current_first_then_recent_and_renames_only_the_target() {
    let (server, client) = setup(None).await;
    {
        let mut state = server.state.lock().unwrap();
        state.route_overrides.insert(("GET".into(), "/_matrix/client/v3/devices".into()), (200, json!({
            "devices":[
                {"device_id":"OLD"},
                {"device_id":"PHONE","display_name":"Pax","last_seen_ip":"192.0.2.1","last_seen_ts":1234},
                {"device_id":"HERE","display_name":"Pax"}
            ]
        })));
        state.route_overrides.insert(
            ("PUT".into(), "/_matrix/client/v3/devices/PHONE".into()),
            (200, json!({})),
        );
    }
    let list = serde_json::to_value(sessions(&client).await.unwrap()).unwrap();
    assert_eq!(list[0]["current"], true);
    assert_eq!(list[0]["deviceId"], "HERE");
    assert_eq!(
        list[1],
        json!({"deviceId":"PHONE","displayName":"Pax","lastSeenIp":"192.0.2.1","lastSeenTs":1234,"current":false})
    );
    assert_eq!(list[2]["deviceId"], "OLD");
    assert!(rename(&client, "PHONE".into(), "  ").await.is_err());
    rename(&client, "PHONE".into(), "  My phone  ")
        .await
        .unwrap();
    let state = server.state.lock().unwrap();
    let writes: Vec<_> = state
        .requests
        .iter()
        .filter(|(method, path, _)| method == "PUT" && path.contains("/devices/"))
        .collect();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].2, json!({"display_name":"My phone"}));
}

#[tokio::test]
async fn refuses_local_sign_out_and_revokes_only_the_selected_device() {
    let (server, client) = setup(None).await;
    let http = reqwest::Client::new();
    let config = AuthConfig::default();
    server
        .state
        .lock()
        .unwrap()
        .route_overrides
        .insert(("POST".into(), DELETE.into()), (200, json!({})));
    assert!(sign_out(
        &client,
        "HERE".into(),
        None,
        AccountMode::Matrix,
        &http,
        &config,
        unexpected_prompt(),
        unexpected_browser,
    )
    .await
    .is_err());
    assert_eq!(
        sign_out(
            &client,
            "PHONE".into(),
            None,
            AccountMode::Matrix,
            &http,
            &config,
            unexpected_prompt(),
            unexpected_browser,
        )
        .await
        .unwrap(),
        SignOutResult::SignedOut
    );
    let state = server.state.lock().unwrap();
    let calls: Vec<_> = state
        .requests
        .iter()
        .filter(|(_, path, _)| path == DELETE)
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].2, json!({"devices":["PHONE"]}));
}

#[tokio::test]
async fn restricted_profile_does_not_authorize_sending_a_password_for_device_deletion() {
    let (server, client) = setup(None).await;
    for status in [401, 403, 404] {
        server.state.lock().unwrap().profile_status = Some(status);
        let result = sign_out(
            &client,
            "PHONE".into(),
            Some(PasswordResponse {
                session: Some("proof".into()),
                password: "private password".into(),
            }),
            AccountMode::Matrix,
            &reqwest::Client::new(),
            &AuthConfig::default(),
            unexpected_prompt(),
            unexpected_browser,
        )
        .await;
        assert!(result.is_err());
        assert_no_deletion(&server);
    }
}

#[tokio::test]
async fn unmarked_profile_requires_a_fresh_choice_for_device_deletion() {
    let (server, client) = setup(None).await;
    let http = reqwest::Client::new();
    let config = AuthConfig::default();
    let password = "private password";
    let verification = || {
        Some(PasswordResponse {
            session: Some("proof".into()),
            password: password.into(),
        })
    };
    {
        let mut state = server.state.lock().unwrap();
        state.profile = json!({"displayname": "Alice"});
        state
            .route_overrides
            .insert(("POST".into(), DELETE.into()), (200, json!({})));
    }

    for (answer, expected) in [
        ("send-matrix-password", password.to_owned()),
        (
            "pax-password",
            pax_auth::derive(USER, password)
                .await
                .unwrap()
                .credential
                .to_string(),
        ),
    ] {
        server.state.lock().unwrap().requests.clear();
        let result = sign_out(
            &client,
            "PHONE".into(),
            verification(),
            AccountMode::Matrix,
            &http,
            &config,
            async {
                assert_no_deletion(&server);
                Ok(answer.into())
            },
            unexpected_browser,
        )
        .await
        .unwrap();
        assert_eq!(result, SignOutResult::SignedOut);
        let state = server.state.lock().unwrap();
        let mut calls = state.requests.iter().filter(|(_, path, _)| path == DELETE);
        let body = &calls.next().unwrap().2;
        assert_eq!(body["devices"], json!(["PHONE"]));
        assert_eq!(body["auth"]["session"], "proof");
        assert_eq!(body["auth"]["password"], expected);
        assert!(calls.next().is_none());
    }

    server.state.lock().unwrap().requests.clear();
    for answer in [Err("cancelled".into()), Ok("matrix-password".into())] {
        let result = sign_out(
            &client,
            "PHONE".into(),
            verification(),
            AccountMode::Matrix,
            &http,
            &config,
            async { answer },
            unexpected_browser,
        )
        .await;
        assert!(result.is_err());
        assert_no_deletion(&server);
    }
}

#[tokio::test]
async fn continues_password_challenge_with_the_accounts_current_sign_in_method() {
    let (server, client) = setup(None).await;
    let http = reqwest::Client::new();
    let config = AuthConfig::default();
    let route = ("POST".into(), DELETE.into());
    server.state.lock().unwrap().route_overrides.insert(
        route.clone(),
        (
            401,
            json!({
                "session":"proof","flows":[{"stages":["m.login.password"]}]
            }),
        ),
    );
    let result = sign_out(
        &client,
        "PHONE".into(),
        None,
        AccountMode::Matrix,
        &http,
        &config,
        unexpected_prompt(),
        unexpected_browser,
    )
    .await
    .unwrap();
    assert_eq!(
        result,
        SignOutResult::PasswordRequired {
            session: Some("proof".into())
        }
    );
    server
        .state
        .lock()
        .unwrap()
        .route_overrides
        .insert(route, (200, json!({})));
    let password = " a test password ";
    for mode in [AccountMode::Matrix, AccountMode::Pax] {
        server.state.lock().unwrap().profile[PROFILE_FIELD] =
            json!(Descriptor::new(USER, mode, true));
        let response = PasswordResponse {
            session: Some("proof".into()),
            password: password.into(),
        };
        // The local session predates conversion on another device.
        let result = sign_out(
            &client,
            "PHONE".into(),
            Some(response),
            AccountMode::Matrix,
            &http,
            &config,
            unexpected_prompt(),
            unexpected_browser,
        )
        .await
        .unwrap();
        assert_eq!(result, SignOutResult::SignedOut);
        let expected = match mode {
            AccountMode::Pax => pax_auth::derive(USER, password)
                .await
                .unwrap()
                .credential
                .to_string(),
            AccountMode::Matrix => password.into(),
        };
        let state = server.state.lock().unwrap();
        let (_, _, body) = state
            .requests
            .iter()
            .rev()
            .find(|(_, path, _)| path == DELETE)
            .unwrap();
        assert_eq!(body["devices"], json!(["PHONE"]));
        assert_eq!(body["auth"]["session"], "proof");
        assert_eq!(body["auth"]["identifier"]["user"], USER);
        assert_eq!(body["auth"]["password"], expected);
    }
}
