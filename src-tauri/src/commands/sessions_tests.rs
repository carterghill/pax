use super::*;
use crate::commands::pax_auth::{
    tests::{client_without_sync, Server, TestDir, USER},
    Descriptor, PROFILE_FIELD,
};
use serde_json::json;

const DELETE: &str = "/_matrix/client/v3/delete_devices";

async fn setup() -> (Server, TestDir, Client) {
    let server = Server::start().await;
    let dir = TestDir::new();
    let client = client_without_sync(
        &server.home,
        &dir.0,
        auth::SavedSession {
            user_id: USER.into(),
            device_id: "HERE".into(),
            access_token: "token".into(),
            refresh_token: None,
        },
    )
    .await;
    (server, dir, client)
}

#[tokio::test]
async fn lists_current_first_then_recent_and_renames_only_the_target() {
    let (server, _dir, client) = setup().await;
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
    let (server, _dir, client) = setup().await;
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
        &config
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
            &config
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
async fn continues_password_challenge_with_the_accounts_current_sign_in_method() {
    let (server, _dir, client) = setup().await;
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
