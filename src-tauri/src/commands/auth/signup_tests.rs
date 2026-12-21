use super::*;
use crate::commands::{
    auth::{authenticate_password, submit_registration},
    pax_auth::tests::{client, client_without_sync, unexpected_prompt, Server, TestDir, USER},
};
use crate::AuthConfig;
use serde_json::json;

const PASSWORD: &str = "secret phrase for registration";
// The SDK mock assigns @alice:example.org for this requested username.
const REQUESTED: &str = "@alice1:example.org";

async fn register(server: &Server) -> (Enrollment, SavedSession, Credential) {
    let original = pax_auth::derive(REQUESTED, PASSWORD).await.unwrap();
    let session = submit_registration(
        &reqwest::Client::new(), &server.home, "alice1", &original.credential, "invite",
    ).await.unwrap();
    let record = registered(&server.home, REQUESTED, &session, "original".into());
    assert_eq!(record.user_id, USER);
    assert_eq!(record.device_id.as_deref(), Some("ORIGINAL"));
    assert_eq!(record.mapped_signup.as_ref().unwrap().requested_id, REQUESTED);
    assert!(record.registered && !record.ready);
    assert!(check_domain(&record, Some("example.org")).is_ok());
    (record, session, Credential::Registration(original))
}

fn persist(dir: &TestDir, record: &Enrollment) -> Result<(), String> {
    let bytes = serde_json::to_vec(record).unwrap();
    pax_auth::atomic_write(&dir.0.join(pax_auth::record_name(&record.homeserver, &record.user_id)), &bytes)
}

fn reopen(dir: &TestDir, home: &str) -> Enrollment {
    let path = dir.0.join(pax_auth::record_name(home, USER));
    let json = std::fs::read_to_string(path).unwrap();
    assert!(!json.contains(PASSWORD) && !json.contains("Pax1!") && !json.contains("token"));
    serde_json::from_str(&json).unwrap()
}

#[tokio::test]
async fn mapped_signup_resumes_before_password_change_then_unlocks_on_new_device() {
    let server = Server::start().await;
    let http = reqwest::Client::new();
    let dir = TestDir::new();
    let (mut record, session, credential) = register(&server).await;
    persist(&dir, &record).unwrap();
    let path = dir.0.join(&record.store_dir);
    let original = client_without_sync(&server.home, &path, session).await;
    server.state.lock().unwrap().password_disabled = true;
    let error = enroll(&http, &original, &mut record, credential, PASSWORD, |r| persist(&dir, r))
        .await.unwrap_err();
    assert!(error.contains("does not allow password changes"));
    {
        let mut state = server.state.lock().unwrap();
        assert!(!state.requests.iter().any(|(_, p, _)| p.ends_with("/account/password")));
        assert!(state.profile.get(pax_auth::PROFILE_FIELD).is_none());
        state.password_disabled = false;
    }
    drop(original);
    assert_eq!(pax_auth::pending_assignment(&dir.0, &server.home, REQUESTED).as_deref(), Some(USER));
    assert!(pax_auth::pending_assignment(&dir.0, "https://other.org", REQUESTED).is_none());
    let mut pending = reopen(&dir, &server.home);
    let (session, credential) = resume(
        &http, &pending, PASSWORD, Some("example.org"), &AuthConfig::default(),
    ).await.unwrap();
    assert_eq!(session.device_id, "ORIGINAL");
    assert!(matches!(credential, Credential::Registration(_)));
    let restarted = client_without_sync(&server.home, &path, session).await;
    enroll(&http, &restarted, &mut pending, credential, PASSWORD, |r| persist(&dir, r))
        .await.unwrap();
    let completed = reopen(&dir, &server.home);
    assert!(completed.ready && completed.mapped_signup.is_none());
    assert!(pax_auth::pending_assignment(&dir.0, &server.home, REQUESTED).is_none());
    drop(restarted);

    let fresh = authenticate_password(
        &http, &server.home, USER, USER, PASSWORD, None, &AuthConfig::default(),
        false, unexpected_prompt(),
    ).await.unwrap();
    assert_eq!(fresh.descriptor.unwrap().state, "ready");
    let other = client(&server.home, &dir.0.join("fresh"), fresh.session).await;
    let envelope = pax_auth::fetch_envelope(&other).await.unwrap().unwrap();
    pax_auth::unlock(&other, &fresh.keys.unwrap(), &envelope).await.unwrap();
    let state = server.state.lock().unwrap();
    assert!(!serde_json::to_string(&state.requests).unwrap().contains(PASSWORD));
    assert!(state.requests.iter().filter(|(_, p, _)| p.ends_with("/login"))
        .all(|(_, _, b)| b["identifier"]["user"] == USER));
}

#[tokio::test]
async fn lost_change_response_resumes_with_assigned_credential_without_another_change() {
    let server = Server::start().await;
    let http = reqwest::Client::new();
    let dir = TestDir::new();
    let (mut record, session, credential) = register(&server).await;
    persist(&dir, &record).unwrap();
    let path = dir.0.join(&record.store_dir);
    let original = client_without_sync(&server.home, &path, session).await;
    server.state.lock().unwrap().fail_password_response = true;
    assert!(enroll(&http, &original, &mut record, credential, PASSWORD, |r| persist(&dir, r))
        .await.is_err());
    drop(original);
    let mut pending = reopen(&dir, &server.home);
    assert_eq!(pending.mapped_signup.as_ref().unwrap().requested_id, REQUESTED);
    server.state.lock().unwrap().requests.clear();
    let (session, credential) = resume(
        &http, &pending, PASSWORD, Some("example.org"), &AuthConfig::default(),
    ).await.unwrap();
    assert!(matches!(credential, Credential::Assigned(_)));
    let restarted = client_without_sync(&server.home, &path, session).await;
    enroll(&http, &restarted, &mut pending, credential, PASSWORD, |r| persist(&dir, r))
        .await.unwrap();
    assert!(reopen(&dir, &server.home).ready);
    let state = server.state.lock().unwrap();
    assert_eq!(state.requests.iter().filter(|(_, p, _)| p.ends_with("/login")).count(), 1);
    assert!(!state.requests.iter().any(|(_, p, _)| p.ends_with("/account/password")));
}

#[tokio::test]
async fn resume_rejects_foreign_domain_device_substitution_and_transient_errors() {
    let server = Server::start().await;
    let http = reqwest::Client::new();
    let (record, _, _) = register(&server).await;
    let config = AuthConfig::default();
    server.state.lock().unwrap().requests.clear();
    assert!(resume(&http, &record, PASSWORD, Some("other.org"), &config).await.is_err());
    assert!(server.state.lock().unwrap().requests.is_empty());
    server.state.lock().unwrap().login_status = Some(429);
    assert!(resume(&http, &record, PASSWORD, None, &config).await.is_err());
    {
        let mut state = server.state.lock().unwrap();
        assert_eq!(state.requests.iter().filter(|(_, p, _)| p.ends_with("/login")).count(), 1);
        state.login_status = None;
        state.route_overrides.insert(
            ("POST".into(), "/_matrix/client/v3/login".into()),
            (200, json!({"user_id": USER, "device_id": "OTHER", "access_token": "different"})),
        );
    }
    let error = resume(&http, &record, PASSWORD, None, &config).await.err().unwrap();
    assert!(error.contains("different device"));
    assert!(!server.state.lock().unwrap().requests.iter().any(|(_, p, _)| p.ends_with("/account/password")));
}

#[tokio::test]
async fn unchanged_id_keeps_original_credential_without_requiring_password_changes() {
    let server = Server::start().await;
    let http = reqwest::Client::new();
    let dir = TestDir::new();
    let keys = pax_auth::derive(USER, PASSWORD).await.unwrap();
    let session = submit_registration(&http, &server.home, "alice", &keys.credential, "invite")
        .await.unwrap();
    let record = registered(&server.home, USER, &session, "original".into());
    assert!(record.mapped_signup.is_none());
    assert!(serde_json::to_value(&record).unwrap().get("mapped_signup").is_none());
    let original = client_without_sync(&server.home, &dir.0.join("original"), session).await;
    server.state.lock().unwrap().password_disabled = true;
    let bound = bind_credential(&http, &original, &record, Credential::Registration(keys), PASSWORD)
        .await.unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.credential.as_deref(), Some(bound.credential.as_str()));
    assert!(!state.requests.iter().any(|(_, p, _)| p.ends_with("/account/password")));
}
