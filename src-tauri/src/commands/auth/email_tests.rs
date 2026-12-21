use super::*;
use crate::commands::pax_auth::tests::Server;
use std::future::ready;

const EMAIL: &str = "alice@example.org";
const REQUEST: &str = "/_matrix/client/v3/register/email/requestToken";

fn respond(server: &Server, path: &str, status: u16, body: Value) {
    server.state.lock().unwrap().route_overrides.insert(
        ("POST".into(), path.into()),
        (status, body),
    );
}

#[tokio::test]
async fn link_confirmation_returns_the_original_credentials_without_posting_a_code() {
    let server = Server::start().await;
    respond(&server, REQUEST, 200, json!({"sid":"link-id"}));
    let http = Client::new();
    let verification = Verification::request(&http, &server.home, EMAIL).await.unwrap();
    let mut prompted = false;
    let creds = verification.confirm(&http, EMAIL, |kind, details| {
        assert_eq!(kind, "verify");
        assert_eq!(details, EMAIL);
        prompted = true;
        ready(Ok(String::new()))
    }).await.unwrap();
    assert!(prompted);
    let state = server.state.lock().unwrap();
    assert_eq!(state.requests.len(), 1);
    let body = &state.requests[0].2;
    assert_eq!(body["email"], EMAIL);
    assert_eq!(creds, json!({"sid":"link-id","client_secret":body["client_secret"]}));
}

#[tokio::test]
async fn incorrect_codes_retry_the_same_session_and_only_verified_credentials_continue() {
    let server = Server::start().await;
    let http = Client::new();
    let path = "/custom/verify?service=email";
    let url = format!("{}{path}", server.home.replace("http:", "https:"));
    respond(&server, REQUEST, 200, json!({"sid":"code-id","submit_url":url}));
    let mut verification = Verification::request(&http, &server.home, EMAIL).await.unwrap();
    let target = verification.submit_url.as_mut().unwrap();
    assert_eq!(target.as_str(), url);
    // The loopback fixture serves plain HTTP. Only change the transport after validation.
    target.set_scheme("http").unwrap();
    let mut attempts = 0;
    let creds = verification.confirm(&http, EMAIL, |kind, details| {
        assert_eq!(kind, "emailCode");
        assert_eq!(details, json!({"email":EMAIL,"origin":server.home,"retry":attempts > 0}));
        attempts += 1;
        let (status, body, code) = match attempts {
            1 => (400, json!({"errcode":"M_TOKEN_INCORRECT"}), "wrong"),
            2 => (200, json!({"success":false}), "wrong again"),
            3 => (200, json!({"success":true}), "00Ab-4"),
            _ => panic!("unexpected extra prompt"),
        };
        respond(&server, path, status, body);
        ready(Ok(code.into()))
    }).await.unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.requests.len(), 4);
    let secret = &state.requests[0].2["client_secret"];
    assert!(secret.as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(creds, json!({"sid":"code-id","client_secret":secret}));
    for ((method, path, body), token) in state.requests[1..].iter().zip(["wrong", "wrong again", "00Ab-4"]) {
        assert_eq!(method, "POST");
        assert_eq!(path, "/custom/verify");
        assert_eq!(*body, json!({"sid":"code-id","client_secret":secret,"token":token}));
    }
}

#[tokio::test]
async fn malformed_sessions_and_unsafe_urls_do_not_fall_back_to_links() {
    let server = Server::start().await;
    let http = Client::new();
    for response in [
        json!({}),
        json!({"sid":" "}),
        json!({"sid":"id","submit_url":null}),
        json!({"sid":"id","submit_url":"/verify"}),
        json!({"sid":"id","submit_url":"http://example.org/verify"}),
        json!({"sid":"id","submit_url":"https://user:pass@example.org/verify"}),
        json!({"sid":"id","submit_url":"https://example.org/verify#fragment"}),
    ] {
        respond(&server, REQUEST, 200, response);
        assert!(Verification::request(&http, &server.home, EMAIL).await.is_err());
    }
}

#[tokio::test]
async fn cancellation_and_empty_codes_never_submit_and_server_errors_stop_registration() {
    let server = Server::start().await;
    let http = Client::new();
    let verification = || Verification {
        sid: "id".into(),
        secret: "secret".into(),
        submit_url: Some(Url::parse(&format!("{}/verify", server.home)).unwrap()),
    };
    for answer in [Err("cancelled".to_owned()), Ok("  ".to_owned())] {
        assert!(verification().confirm(&http, EMAIL, |_, _| ready(answer.clone())).await.is_err());
    }
    assert!(server.state.lock().unwrap().requests.is_empty());
    for (status, body) in [
        (200, json!({})),
        (200, json!({"success":"true"})),
        (307, json!({"success":true})),
        (400, json!({"errcode":"M_SESSION_EXPIRED","error":"secret"})),
        (429, json!({"success":true})),
        (500, json!({"success":true})),
    ] {
        respond(&server, "/verify", status, body);
        let error = verification().confirm(&http, EMAIL, |_, details| {
            assert_eq!(details["retry"], false);
            ready(Ok("code".into()))
        }).await.unwrap_err();
        assert!(!error.contains("secret"));
    }
}
