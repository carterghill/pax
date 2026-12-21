use super::*;
use crate::commands::auth::{
    authenticate_password, request_password_session, submit_registration, PasswordLoginError,
    SavedSession,
};
use matrix_sdk::{
    authentication::{matrix::MatrixSession, SessionTokens},
    config::RequestConfig,
    encryption::{BackupDownloadStrategy, EncryptionSettings},
    SessionMeta,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

pub(crate) const USER: &str = "@alice:example.org";
const PASSWORD: &str = "four unrelated words 🔐";

#[test]
fn derivation_is_stable_and_domain_separated() {
    let keys = derive_sync(USER, PASSWORD).unwrap();
    // These synthetic values are frozen as the interoperability test vector.
    assert_eq!(
        keys.credential.as_str(),
        "Pax1!Ji_0bqSl8AZPOFxW2TRjlOEVDDD5doxnjTjaikh_b-U"
    );
    assert_eq!(
        URL_SAFE_NO_PAD.encode(&keys.wrapping_key[..]),
        "-jFAnBAxQShomFRiN8Gg7TVGhNV05cKXWT9QQ2PmZX4"
    );
    assert_eq!(keys.credential.len(), 48); // Below bcrypt's 72-byte limit.
    assert_ne!(
        &keys.credential[5..],
        URL_SAFE_NO_PAD.encode(&keys.wrapping_key[..])
    );
    let other = derive_sync("@alice:other.org", PASSWORD).unwrap();
    assert_ne!(*keys.credential, *other.credential);
    assert_ne!(*keys.wrapping_key, *other.wrapping_key);
    assert_ne!(
        *keys.credential,
        *derive_sync(USER, &format!("{PASSWORD} "))
            .unwrap()
            .credential
    );
}

#[test]
fn envelope_rejects_wrong_password_tampering_and_account_or_key_substitution() {
    let keys = PaxKeys {
        credential: Zeroizing::new("unused".into()),
        wrapping_key: Zeroizing::new([42; 32]),
    };
    let wrong = PaxKeys {
        credential: Zeroizing::new("unused".into()),
        wrapping_key: Zeroizing::new([43; 32]),
    };
    let envelope =
        RecoveryEnvelope::encrypt(USER, "ssss-id", "random recovery secret", &keys).unwrap();
    assert_eq!(
        envelope.decrypt(USER, "ssss-id", &keys).unwrap().as_str(),
        "random recovery secret"
    );
    assert!(envelope.decrypt(USER, "ssss-id", &wrong).is_err());
    assert!(envelope
        .decrypt("@bob:example.org", "ssss-id", &keys)
        .is_err());
    assert!(envelope.decrypt(USER, "other-id", &keys).is_err());
    let another =
        RecoveryEnvelope::encrypt(USER, "ssss-id", "random recovery secret", &keys).unwrap();
    assert_ne!(envelope.nonce, another.nonce);
    let mut edited = envelope.clone();
    let mut bytes = URL_SAFE_NO_PAD.decode(&edited.ciphertext).unwrap();
    bytes[0] ^= 1;
    edited.ciphertext = URL_SAFE_NO_PAD.encode(bytes);
    assert!(edited.decrypt(USER, "ssss-id", &keys).is_err());
    edited = envelope.clone();
    edited.credential_revision = 2;
    assert!(edited.decrypt(USER, "ssss-id", &keys).is_err());
    edited = envelope;
    edited.nonce = "bad".into();
    assert!(edited.decrypt(USER, "ssss-id", &keys).is_err());
}

// A local Matrix HTTP server, with real SDK-generated cross-signing keys,
// Secret Storage records and encrypted message-key backups. It deliberately
// knows neither the human password nor any encryption private key.
#[derive(Default)]
pub(crate) struct ServerState {
    versions: Option<Value>,
    pub route_overrides: HashMap<(String, String), (u16, Value)>,
    pub expired_request_token: Option<(String, String)>,
    pub requests: Vec<(String, String, Value)>,
    pub sticky_sends: Vec<(String, Value)>,
    pub media_uploads: Vec<(String, String, Vec<u8>)>,
    pub credential: Option<String>,
    required_login_identifier: Option<String>,
    pub profile: Value,
    pub account_data: HashMap<String, Value>,
    devices: serde_json::Map<String, Value>,
    pub signing: serde_json::Map<String, Value>,
    pub peer_keys: Option<Value>,
    pub peer_devices: serde_json::Map<String, Value>,
    pub backup: Option<Value>,
    pub backup_archives: HashMap<String, (Value, serde_json::Map<String, Value>)>,
    rooms: serde_json::Map<String, Value>,
    pub fail_envelope: bool,
    pub next_backup_preference_error: Option<u16>,
    pub password_disabled: bool,
    pub fail_password_response: bool,
    pub fail_conversion_write: bool,
    pub fail_signing: bool,
    pub login_status: Option<u16>,
    pub profile_status: Option<u16>,
    pub joined_test_room: bool,
    pub timeline: Vec<Value>,
    pub unread_count: u64,
    pub private_receipt: Option<String>,
    pub fail_receipt: bool,
    pub receipt_delay_ms: u64,
    pub rss_room: Option<RssTestRoom>,
}

pub(crate) struct RssTestRoom {
    pub settings: Value,
    pub memberships: HashMap<String, String>,
    pub reject_invites: bool,
}

pub(crate) struct Server {
    pub home: String,
    pub state: Arc<Mutex<ServerState>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Server {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let home = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(ServerState {
            profile: json!({}),
            ..Default::default()
        }));
        let shared = state.clone();
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let shared = shared.clone();
                tokio::spawn(async move {
                    serve(socket, shared).await;
                });
            }
        });
        Self { home, state, task }
    }
}

async fn serve(mut socket: TcpStream, state: Arc<Mutex<ServerState>>) {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 8192];
    let (header_len, content_len) = loop {
        let count = socket.read(&mut buffer).await.unwrap_or(0);
        if count == 0 {
            return;
        }
        bytes.extend_from_slice(&buffer[..count]);
        if bytes.len() > 2_000_000 {
            return;
        }
        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            let header = String::from_utf8_lossy(&bytes[..end]);
            let length = header
                .lines()
                .find_map(|l| {
                    l.split_once(':')
                        .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            break (end + 4, length);
        }
    };
    while bytes.len() < header_len + content_len {
        let count = socket.read(&mut buffer).await.unwrap_or(0);
        if count == 0 {
            return;
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
    let header = String::from_utf8_lossy(&bytes[..header_len]);
    let mut first = header.lines().next().unwrap().split_whitespace();
    let method = first.next().unwrap();
    let request_target = first.next().unwrap();
    let path = urlencoding::decode(request_target.split('?').next().unwrap())
        .unwrap()
        .into_owned();
    let body: Value =
        serde_json::from_slice(&bytes[header_len..header_len + content_len]).unwrap_or(json!({}));
    let (status, response) = {
        let mut state = state.lock().unwrap();
        if method == "POST" && path == "/_matrix/media/v3/upload" {
            let mime = header
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(key, _)| key.eq_ignore_ascii_case("content-type"))
                .map(|(_, value)| value.trim())
                .unwrap_or_default();
            state.media_uploads.push((
                request_target.into(),
                mime.into(),
                bytes[header_len..header_len + content_len].to_vec(),
            ));
        }
        state
            .requests
            .push((method.into(), path.clone(), body.clone()));
        if state.expired_request_token.as_ref().is_some_and(|(endpoint, token)| {
            path == *endpoint && header.lines().filter_map(|line| line.split_once(':')).any(|(key, value)| {
                key.eq_ignore_ascii_case("authorization")
                    && value.trim().strip_prefix("Bearer ") == Some(token.as_str())
            })
        }) {
            (
                401,
                json!({"errcode":"M_UNKNOWN_TOKEN", "error":"Expired access token", "soft_logout":true}),
            )
        } else if method == "PUT" && path.contains("/delayed_event/") {
            (200, json!({"delay_id":"test-delay"}))
        } else if method == "PUT" && path.contains("/send/") && request_target.contains("sticky_duration_ms=") {
            state.sticky_sends.push((request_target.into(), body.clone()));
            (200, json!({"event_id":format!("$sticky{}", state.sticky_sends.len())}))
        } else if let Some(response) = state.route_overrides.get(&(method.into(), request_target.into())) {
            response.clone()
        } else {
            respond(&mut state, method, &path, &body)
        }
    };
    let response = serde_json::to_vec(&response).unwrap();
    if path.contains("/receipt/") {
        let delay = state.lock().unwrap().receipt_delay_ms;
        if delay > 0 { tokio::time::sleep(std::time::Duration::from_millis(delay)).await; }
    }
    let header = format!("HTTP/1.1 {status} Result\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", response.len());
    let _ = socket.write_all(header.as_bytes()).await;
    let _ = socket.write_all(&response).await;
}

fn respond(s: &mut ServerState, method: &str, path: &str, body: &Value) -> (u16, Value) {
    if let Some(response) = s.route_overrides.get(&(method.to_owned(), path.to_owned())) {
        return response.clone();
    }
    let missing = || (404, json!({"errcode":"M_NOT_FOUND", "error":"Missing"}));
    if method == "PUT" && path.contains("/send/m.room.message/") && body["com.carter.pax.announcement"] == true {
        return (200, json!({"event_id":"$announcement"}));
    }
    if let (Some(room), Some(path)) = (
        s.rss_room.as_mut(),
        path.strip_prefix("/_matrix/client/v3/rooms/!test:example.org/"),
    ) {
        let path = path.trim_end_matches('/');
        if path == format!("state/{}", crate::commands::rss::RSS_FEED_EVENT) {
            if method == "PUT" {
                room.settings = body.clone();
                return (200, json!({"event_id":"$rss-state"}));
            }
            return (200, room.settings.clone());
        }
        if let Some(user_id) = path.strip_prefix("state/m.room.member/") {
            return room.memberships.get(user_id)
                .map(|membership| (200, json!({"membership":membership})))
                .unwrap_or_else(missing);
        }
        if path == "state/m.room.create" {
            return (200, json!({"m.federate":true}));
        }
        if path == "kick" || path == "invite" {
            if path == "invite" && room.reject_invites {
                return (403, json!({"errcode":"M_FORBIDDEN","error":"Invite refused"}));
            }
            let membership = if path == "kick" { "leave" } else { "invite" };
            room.memberships.insert(body["user_id"].as_str().unwrap().into(), membership.into());
            return (200, json!({}));
        }
        if path.starts_with("send/m.room.message/") {
            return (200, json!({"event_id":"$rss-subscribe"}));
        }
    }
    if path.contains("/receipt/") {
        if s.fail_receipt { return (500, json!({"errcode":"M_UNKNOWN"})); }
        assert!(path.contains("/receipt/m.read.private/"), "Unavailable messages must never send a public read receipt");
        s.private_receipt = path.rsplit('/').next().map(str::to_owned);
        s.unread_count = 0;
        return (200, json!({}));
    }
    if method == "PUT" && path.contains("/send/m.sticker/") {
        return (200, json!({"event_id":"$sent-sticker"}));
    }
    if path.contains("/rooms/") && path.ends_with("/messages") {
        return (200, json!({"start":"start", "chunk":s.timeline.iter().rev().cloned().collect::<Vec<_>>(),"end":null,"state":[]}));
    }
    if path.ends_with("/versions") {
        return (
            200,
            s.versions
                .clone()
                .unwrap_or_else(|| json!({"versions":["v1.16"]})),
        );
    }
    if path == "/_matrix/key/v2/server" {
        return (200, json!({"server_name":"example.org"}));
    }
    if path.ends_with("/account/whoami") {
        return (200, json!({"user_id": USER, "device_id": "ORIGINAL"}));
    }
    if path.ends_with("/capabilities") {
        return (200, json!({"capabilities":{"m.change_password":{"enabled":!s.password_disabled}}}));
    }
    if path.ends_with("/account/password") {
        assert_eq!(body["logout_devices"], false);
        if body.get("auth").is_none() {
            return (401, json!({"session":"change-password","flows":[{"stages":["m.login.password"]}]}));
        }
        assert_eq!(body["auth"]["type"], "m.login.password");
        assert_eq!(body["auth"]["session"], "change-password");
        assert_eq!(body["auth"]["identifier"]["user"], USER);
        if body["auth"]["password"].as_str() != s.credential.as_deref() {
            return (401, json!({"errcode":"M_FORBIDDEN"}));
        }
        s.credential = Some(body["new_password"].as_str().unwrap().into());
        if s.fail_password_response {
            return (502, json!({"errcode":"M_UNKNOWN"}));
        }
        return (200, json!({}));
    }
    if path.ends_with("/register") {
        let flows = json!([{"stages":["m.login.registration_token", "m.login.dummy"]}]);
        match body["auth"]["type"].as_str() {
            None => return (401, json!({"session":"registration", "flows":flows})),
            Some("m.login.registration_token") => {
                assert_eq!(body["auth"]["token"], "invite");
                return (
                    401,
                    json!({"session":"registration", "flows":flows, "completed":["m.login.registration_token"]}),
                );
            }
            _ => {
                s.credential = Some(body["password"].as_str().unwrap().into());
                return (
                    200,
                    json!({"user_id":USER,"device_id":"ORIGINAL", "access_token":"token"}),
                );
            }
        }
    }
    if path.ends_with("/login") {
        if let Some(status) = s.login_status {
            return (status, json!({"errcode":"M_LIMIT_EXCEEDED"}));
        }
        assert_eq!(body["identifier"]["type"], "m.id.user");
        if s.required_login_identifier
            .as_deref()
            .is_some_and(|identifier| body["identifier"]["user"].as_str() != Some(identifier))
        {
            return (403, json!({"errcode":"M_FORBIDDEN"}));
        }
        if body["password"].as_str() != s.credential.as_deref() {
            return (403, json!({"errcode":"M_FORBIDDEN"}));
        }
        return (
            200,
            json!({"user_id":USER,"device_id":body.get("device_id").cloned().unwrap_or(json!("FRESH")), "access_token":"new-token"}),
        );
    }
    if path.contains("/profile/") {
        if let Some(status) = s.profile_status {
            return (status, json!({"errcode":"M_NOT_FOUND"}));
        }
        if method == "PUT" {
            s.profile[PROFILE_FIELD] = body[PROFILE_FIELD].clone();
            return (200, json!({}));
        }
        return (200, s.profile.clone());
    }
    if let Some((_, key)) = path.split_once("/account_data/") {
        if method == "PUT" {
            if key == "com.carter.pax.conversion" && s.fail_conversion_write {
                return (500, json!({"errcode":"M_UNKNOWN"}));
            }
            if key == RECOVERY_TYPE && s.fail_envelope {
                return (400, json!({"errcode":"M_BAD_JSON"}));
            }
            if key == "m.key_backup" {
                if let Some(status) = s.next_backup_preference_error.take() {
                    return (status, json!({"errcode":"M_UNKNOWN", "error":"Preference write failed"}));
                }
            }
            s.account_data.insert(key.into(), body.clone());
            return (200, json!({}));
        }
        return s
            .account_data
            .get(key)
            .cloned()
            .map(|v| (200, v))
            .unwrap_or_else(missing);
    }
    if path.ends_with("/keys/upload") {
        if let Some(device) = body["device_keys"]["device_id"].as_str() {
            s.devices.insert(device.into(), body["device_keys"].clone());
        }
        return (200, json!({"one_time_key_counts":{"signed_curve25519":50}}));
    }
    if path.ends_with("/keys/query") {
        let mut response = json!({"failures":{}, "device_keys": {USER: s.devices}, "master_keys":{}, "self_signing_keys":{}, "user_signing_keys":{}});
        if let Some(keys) = &s.peer_keys {
            let id = keys["master_key"]["user_id"].as_str().unwrap();
            response["device_keys"][id] = json!({});
            response["master_keys"][id] = keys["master_key"].clone();
            response["self_signing_keys"][id] = keys["self_signing_key"].clone();
        }
        for (id, devices) in &s.peer_devices {
            response["device_keys"][id] = devices.clone();
        }
        for (field, request_field) in [
            ("master_keys", "master_key"),
            ("self_signing_keys", "self_signing_key"),
            ("user_signing_keys", "user_signing_key"),
        ] {
            if let Some(value) = s.signing.get(request_field) {
                response[field][USER] = value.clone();
            }
        }
        return (200, response);
    }
    if path.ends_with("/keys/device_signing/upload") {
        if s.fail_signing {
            return (400, json!({"errcode":"M_BAD_JSON"}));
        }
        if body.get("auth").is_none() {
            return (
                401,
                json!({"session":"encryption", "flows":[{"stages":["m.login.password"]}]}),
            );
        }
        if body["auth"]["password"].as_str() != s.credential.as_deref() {
            return (401, json!({"errcode":"M_FORBIDDEN"}));
        }
        assert_eq!(body["auth"]["session"], "encryption");
        for field in ["master_key", "self_signing_key", "user_signing_key"] {
            if let Some(v) = body.get(field) {
                s.signing.insert(field.into(), v.clone());
            }
        }
        return (200, json!({}));
    }
    if path.ends_with("/keys/signatures/upload") {
        if let Some(keys) = &mut s.peer_keys {
            let master = &mut keys["master_key"];
            let id = master["user_id"].as_str().unwrap();
            for signed in body[id].as_object().into_iter().flat_map(|m| m.values()) {
                if signed["keys"] == master["keys"] {
                    master["signatures"][USER] = signed["signatures"][USER].clone();
                }
            }
        }
        if let Some(objects) = body[USER].as_object() {
            for (id, signed) in objects {
                if let Some(device) = s.devices.get_mut(id) {
                    // Signature upload adds signatures to existing keys. The
                    // uploaded object can omit the device's original signature.
                    for (user, signatures) in signed["signatures"].as_object().into_iter().flatten() {
                        if let Some(signatures) = signatures.as_object() {
                            if !device["signatures"][user].is_object() {
                                device["signatures"][user] = json!({});
                            }
                            device["signatures"][user].as_object_mut().unwrap().extend(signatures.clone());
                        }
                    }
                }
            }
        }
        return (200, json!({"failures":{}}));
    }
    if path.contains("/room_keys/version") {
        if method == "POST" {
            if let Some(previous) = s.backup.take() {
                let version = (s.backup_archives.len() + 1).to_string();
                s.backup_archives.insert(version, (previous, std::mem::take(&mut s.rooms)));
            }
            s.backup = Some(body.clone());
            return (200, json!({"version":(s.backup_archives.len()+1).to_string()}));
        }
        return s
            .backup
            .as_ref()
            .map(|b| {
                let mut v = b.clone();
                v["version"] = json!((s.backup_archives.len()+1).to_string());
                v["count"] = json!(s.rooms.len());
                v["etag"] = json!("etag");
                (200, v)
            })
            .unwrap_or_else(missing);
    }
    if let Some((_, room)) = path.split_once("/room_keys/keys/") {
        return s
            .rooms
            .get(room)
            .cloned()
            .map(|v| (200, v))
            .unwrap_or_else(missing);
    }
    if path.ends_with("/room_keys/keys") {
        if method == "PUT" {
            if let Some(rooms) = body["rooms"].as_object() {
                s.rooms.extend(rooms.clone());
            }
            return (200, json!({"count":s.rooms.len(),"etag":"etag"}));
        }
        return (200, json!({"rooms":s.rooms}));
    }
    if path.ends_with("/sync") {
        if s.joined_test_room || s.rss_room.is_some() {
            let receipts = s.private_receipt.as_ref().map(|id|json!({"type":"m.receipt","content":{id:{"m.read.private":{USER:{"ts":10}}}}}));
            return (200,json!({"next_batch":"s1","rooms":{"join":{"!test:example.org":{
                "state":{"events":[
                    {"type":"m.room.create","state_key":"","sender":USER,"event_id":"$create","origin_server_ts":1,"content":{"creator":USER,"room_version":"10"}},
                    {"type":"m.room.member","state_key":USER,"sender":USER,"event_id":"$me","origin_server_ts":2,"content":{"membership":"join","displayname":"Alice"}},
                    {"type":"m.room.member","state_key":"@bob:example.org","sender":"@bob:example.org","event_id":"$bob","origin_server_ts":3,"content":{"membership":"join","displayname":"Bob"}},
                    if s.rss_room.is_some() {
                        json!({"type":"m.room.power_levels","state_key":"","sender":USER,"event_id":"$power","origin_server_ts":4,"content":{"users":{USER:100}}})
                    } else {
                        json!({"type":"m.room.encryption","state_key":"","sender":USER,"event_id":"$encryption","origin_server_ts":4,"content":{"algorithm":"m.megolm.v1.aes-sha2"}})
                    }
                ]},
                "timeline":{"events":s.timeline,"limited":false,"prev_batch":"p1"},
                "ephemeral":{"events":receipts.into_iter().collect::<Vec<_>>()},
                "account_data":{"events":[]},
                "unread_notifications":{"notification_count":s.unread_count,"highlight_count":s.unread_count}
            }}},"device_one_time_keys_count":{"signed_curve25519":50},"account_data":{"events":[]}}));
        }
        return (
            200,
            json!({"next_batch":"s1", "rooms":{}, "device_one_time_keys_count":{"signed_curve25519":50},
            "account_data":{"events":s.account_data.iter().map(|(t,c)|json!({"type":t,"content":c})).collect::<Vec<_>>()}}),
        );
    }
    if path.contains("/sendToDevice/") {
        return (200, json!({}));
    }
    missing()
}

pub(crate) async fn unexpected_prompt() -> Result<String, String> {
    panic!("Sign-in must not offer a choice for this profile or local pin")
}

#[tokio::test]
async fn standard_login_preserves_the_entered_identifier_for_password_providers() {
    let server = Server::start().await;
    let http = reqwest::Client::new();
    let config = AuthConfig::default();
    {
        let mut state = server.state.lock().unwrap();
        state.credential = Some("ordinary Matrix password".into());
        // Some password providers accept the local username used by the old
        // login form rather than a substituted, fully qualified Matrix ID.
        state.required_login_identifier = Some("alice".into());
        state.profile = json!({"displayname":"Alice"});
    }
    for status in [None, Some(401), Some(403), Some(404)] {
        server.state.lock().unwrap().profile_status = status;
        server.state.lock().unwrap().requests.clear();
        let login = authenticate_password(
            &http,
            &server.home,
            USER,
            "alice",
            "ordinary Matrix password",
            Some("ORIGINAL"),
            &config,
            false,
            async { Ok("send-matrix-password".into()) },
        )
        .await
        .unwrap();
        assert_eq!(login.mode, AccountMode::Matrix);
        assert_eq!(login.session.user_id, USER);
        assert!(login.keys.is_none());
        let state = server.state.lock().unwrap();
        let attempts: Vec<_> = state
            .requests
            .iter()
            .filter(|(_, p, _)| p.ends_with("/login"))
            .collect();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].2["identifier"]["user"], "alice");
        assert_eq!(attempts[0].2["password"], "ordinary Matrix password");
        assert_eq!(attempts[0].2["device_id"], "ORIGINAL");
    }
    {
        let mut state = server.state.lock().unwrap();
        state.requests.clear();
        state.profile_status = None;
        state.profile = json!({PROFILE_FIELD:Descriptor::new(USER,AccountMode::Matrix,true)});
    }
    assert_eq!(
        authenticate_password(
            &http,
            &server.home,
            USER,
            "alice",
            "ordinary Matrix password",
            None,
            &config,
            false,
            unexpected_prompt(),
        )
        .await
        .unwrap()
        .mode,
        AccountMode::Matrix
    );
    assert_eq!(
        server
            .state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(_, p, _)| p.ends_with("/login"))
            .count(),
        1
    );
    // A failed standard login must identify which authentication was rejected,
    // so the error cannot be mistaken for a failed Pax-only attempt.
    let error = authenticate_password(
        &http,
        &server.home,
        USER,
        "alice",
        "wrong password",
        None,
        &config,
        false,
        unexpected_prompt(),
    )
    .await
    .err()
    .unwrap();
    assert!(error.contains("standard Matrix"));
}

pub(crate) struct TestDir(pub PathBuf);
impl TestDir {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!("pax-auth-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) async fn client(home: &str, path: &Path, session: SavedSession) -> Client {
    let client = client_without_sync(home, path, session).await;
    client
        .sync_once(matrix_sdk::config::SyncSettings::default())
        .await
        .unwrap();
    client
}

pub(crate) async fn client_without_sync(home: &str, path: &Path, session: SavedSession) -> Client {
    let builder = crate::commands::auth::client_builder().unwrap()
        .homeserver_url(home)
        .sqlite_store(path, None)
        .request_config(RequestConfig::new().disable_retry())
        .with_encryption_settings(EncryptionSettings {
            auto_enable_cross_signing: false,
            auto_enable_backups: false,
            backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
        });
    let builder = if session.refresh_token.is_some() {
        builder.handle_refresh_tokens()
    } else {
        builder
    };
    let client = builder.build().await.unwrap();
    client
        .restore_session(MatrixSession {
            meta: SessionMeta {
                user_id: session.user_id.try_into().unwrap(),
                device_id: session.device_id.into(),
            },
            tokens: SessionTokens {
                access_token: session.access_token,
                refresh_token: session.refresh_token,
            },
        })
        .await
        .unwrap();
    client
}

#[tokio::test]
async fn signup_and_new_device_restore_real_encrypted_room_keys() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let server = Server::start().await;
        // Match the advertised capabilities of Synapse 1.150.0: the stable
        // feature exists even though the server only claims Matrix 1.12.
        server.state.lock().unwrap().versions = Some(json!({
            "versions":["r0.6.1","v1.11","v1.12"],
            "unstable_features":{"uk.tcpip.msc4133":false,"uk.tcpip.msc4133.stable":true}
        }));
        let http = reqwest::Client::new();
        check_profile_support(&http, &server.home).await.unwrap();
        assert_eq!(
            account_id(&http, &server.home, "alice", &AuthConfig::default())
                .await
                .unwrap(),
            USER
        );
        let keys = derive(USER, PASSWORD).await.unwrap();
        let session = submit_registration(&http, &server.home, "alice", &keys.credential, "invite")
            .await
            .unwrap();
        let dir = TestDir::new();
        let original = client(&server.home, &dir.0.join("original"), session).await;
        publish(
            &http,
            &original,
            &Descriptor::new(USER, AccountMode::Pax, false),
        )
        .await
        .unwrap();
        complete_enrollment(&http, &original, &keys, true)
            .await
            .unwrap();
        assert_eq!(
            server.state.lock().unwrap().account_data["m.key_backup"],
            json!({"enabled": true})
        );
        assert_eq!(
            discover(&http, &server.home, USER)
                .await
                .unwrap()
                .unwrap()
                .state,
            "ready"
        );
        let fixture = dir.0.join("fixture.enc");
        std::fs::write(&fixture, include_str!("fixtures/test-room-key-export.txt")).unwrap();
        let imported = original
            .encryption()
            .import_room_keys(fixture.clone(), "1234")
            .await
            .unwrap();
        assert_eq!(imported.imported_count, 1);
        let room = imported.keys.keys().next().unwrap().clone();
        original
            .encryption()
            .backups()
            .wait_for_steady_state()
            .with_delay(std::time::Duration::from_millis(1))
            .await
            .unwrap();
        assert!(!server.state.lock().unwrap().rooms.is_empty());
        // An opt-out after registration must survive ordinary password sign-in.
        server.state.lock().unwrap().account_data.insert(
            "m.key_backup".into(), json!({"enabled": false}),
        );
        drop(original);
        let authentication = authenticate_password(
            &http,
            &server.home,
            USER,
            USER,
            PASSWORD,
            None,
            &AuthConfig::default(),
            false,
            unexpected_prompt(),
        )
        .await
        .unwrap();
        assert_eq!(authentication.mode, AccountMode::Pax);
        let fresh_keys = authentication.keys.unwrap();
        let fresh = client(&server.home, &dir.0.join("fresh"), authentication.session).await;
        let envelope = fetch_envelope(&fresh).await.unwrap().unwrap();
        unlock(&fresh, &fresh_keys, &envelope).await.unwrap();
        assert_eq!(
            server.state.lock().unwrap().account_data["m.key_backup"],
            json!({"enabled": false})
        );
        fresh
            .encryption()
            .backups()
            .download_room_keys_for_room(&room)
            .await
            .unwrap();
        assert_eq!(
            fresh
                .encryption()
                .import_room_keys(fixture, "1234")
                .await
                .unwrap()
                .imported_count,
            0,
            "The old room key must already be present from the encrypted server backup"
        );
        let requests = &server.state.lock().unwrap().requests;
        assert!(
            !serde_json::to_string(requests).unwrap().contains(PASSWORD),
            "The memorable password must never leave a Pax client"
        );
        assert_eq!(
            requests
                .iter()
                .filter(|(_, p, _)| p.ends_with("/register"))
                .count(),
            3
        );
        assert!(
            requests
                .iter()
                .any(|(_, p, b)| p.ends_with("/keys/device_signing/upload")
                    && b.get("auth").is_some())
        );
    })
    .await
    .expect("Pax registration/recovery should not hang");
}

#[tokio::test]
async fn profile_support_uses_explicit_stable_capabilities_as_well_as_spec_versions() {
    let server = Server::start().await;
    let http = reqwest::Client::new();
    for response in [
        json!({"versions":["v1.16"]}),
        json!({"versions":["v1.17"]}),
        json!({"versions":["v1.12"],"unstable_features":{"uk.tcpip.msc4133":false,"uk.tcpip.msc4133.stable":true}}),
    ] {
        server.state.lock().unwrap().versions = Some(response);
        check_profile_support(&http, &server.home).await.unwrap();
    }
    for response in [
        json!({"versions":["v1.12"]}),
        json!({"versions":["v1.12"],"unstable_features":{"uk.tcpip.msc4133.stable":false}}),
        json!({"versions":["v1.12"],"unstable_features":{"uk.tcpip.msc4133.stable":"true"}}),
        // Do not accept an experimental-only API while publishing to /v3.
        json!({"versions":["v1.12"],"unstable_features":{"uk.tcpip.msc4133":true}}),
        json!({"versions":["r0.6.1","v1.15","vinvalid.16.1","v1.16.invalid"]}),
    ] {
        server.state.lock().unwrap().versions = Some(response);
        let error = check_profile_support(&http, &server.home)
            .await
            .unwrap_err();
        assert!(error.contains("No account has been created"));
    }
    assert!(
        server
            .state
            .lock()
            .unwrap()
            .requests
            .iter()
            .all(|(method, path, _)| method == "GET" && path.ends_with("/versions")),
        "Capability checks must never register an account or write profile data"
    );
}

#[tokio::test]
async fn interrupted_enrollment_preserves_identity_and_needs_original_device() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let server = Server::start().await;
        let http = reqwest::Client::new();
        let keys = derive(USER,PASSWORD).await.unwrap();
        let session = submit_registration(&http,&server.home,"alice",&keys.credential,"invite").await.unwrap();
        let dir = TestDir::new();
        let original = client(&server.home,&dir.0.join("original"),session.clone()).await;
        // Crash/failure after private keys were generated but before upload.
        server.state.lock().unwrap().fail_signing = true;
        assert!(complete_enrollment(&http,&original,&keys,true).await.is_err());
        let first_master = server.state.lock().unwrap().requests.iter()
            .find(|(_,p,_)|p.ends_with("/keys/device_signing/upload")).unwrap().2["master_key"].clone();
        drop(original);
        let original = client(&server.home,&dir.0.join("original"),session.clone()).await;
        server.state.lock().unwrap().fail_signing = false;
        server.state.lock().unwrap().fail_envelope = true;
        assert!(complete_enrollment(&http,&original,&keys,true).await.is_err());
        assert_eq!(server.state.lock().unwrap().signing["master_key"],first_master,
            "Resumption must upload the same identity, not silently keep it local or generate a replacement");
        let identity = server.state.lock().unwrap().signing.clone();
        let backup = server.state.lock().unwrap().backup.clone();
        drop(original);
        let original = client(&server.home,&dir.0.join("original"),session).await;
        let fresh_session = request_password_session(&http,&server.home,USER,&keys.credential,None).await.unwrap();
        let fresh = client(&server.home,&dir.0.join("fresh"),fresh_session).await;
        assert!(complete_enrollment(&http,&fresh,&keys,false).await.unwrap_err().contains("computer where you created"));
        assert!(complete_enrollment(&http,&fresh,&keys,true).await.unwrap_err().contains("original encryption identity"));
        server.state.lock().unwrap().fail_envelope = false;
        // Resuming with an active backup skips the SDK's backup creation step.
        {
            let mut state = server.state.lock().unwrap();
            state.account_data.insert("m.key_backup".into(), json!({"enabled": false}));
            state.next_backup_preference_error = Some(403);
        }
        assert!(complete_enrollment(&http, &original, &keys, true)
            .await
            .unwrap_err()
            .contains("backup preference"));
        let staged = server.state.lock().unwrap().account_data[RECOVERY_TYPE].clone();
        assert_ne!(server.state.lock().unwrap().profile[PROFILE_FIELD]["state"], "ready");
        complete_enrollment(&http,&original,&keys,true).await.unwrap();
        assert_eq!(server.state.lock().unwrap().account_data[RECOVERY_TYPE], staged);
        assert_eq!(server.state.lock().unwrap().account_data["m.key_backup"], json!({"enabled": true}));
        assert_eq!(server.state.lock().unwrap().signing,identity);
        assert_eq!(server.state.lock().unwrap().backup,backup);
        let envelope = fetch_envelope(&fresh).await.unwrap().unwrap();
        unlock(&fresh,&keys,&envelope).await.unwrap();
    }).await.expect("Interrupted setup should remain resumable");
}

#[tokio::test]
async fn discovery_and_login_errors_are_not_legacy_credentials() {
    let server = Server::start().await;
    let http = reqwest::Client::new();
    let mut descriptor =
        serde_json::to_value(Descriptor::new(USER, AccountMode::Pax, true)).unwrap();
    descriptor["derivation_profile"] = json!("unsupported");
    server.state.lock().unwrap().profile = json!({PROFILE_FIELD:descriptor});
    assert!(discover(&http, &server.home, USER).await.is_err());
    server.state.lock().unwrap().profile = json!({PROFILE_FIELD:null});
    assert!(discover(&http, &server.home, USER).await.is_err());
    server.state.lock().unwrap().login_status = Some(429);
    assert!(matches!(
        request_password_session(&http, &server.home, USER, "credential", None).await,
        Err(PasswordLoginError::Other(_))
    ));
    server.state.lock().unwrap().login_status = None;
    assert!(matches!(
        request_password_session(&http, &server.home, USER, "credential", None).await,
        Err(PasswordLoginError::Rejected)
    ));
}

impl Server {
    async fn password_login(
        &self,
        pinned: bool,
        prompt: impl std::future::Future<Output = Result<String, String>>,
    ) -> Result<crate::commands::auth::PasswordAuthentication, String> {
        authenticate_password(
            &reqwest::Client::new(),
            &self.home,
            USER,
            "alice",
            PASSWORD,
            None,
            &AuthConfig::default(),
            pinned,
            prompt,
        )
        .await
    }

    fn login_requests(&self) -> Vec<Value> {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(_, path, _)| path.ends_with("/login"))
            .map(|(_, _, body)| body.clone())
            .collect()
    }
}

#[tokio::test]
async fn missing_sign_in_method_requires_consent_for_each_password_attempt() {
    let server = Server::start().await;
    submit_registration(
        &reqwest::Client::new(),
        &server.home,
        "alice",
        PASSWORD,
        "invite",
    )
    .await
    .unwrap();
    for status in [None, Some(401), Some(403), Some(404)] {
        server.state.lock().unwrap().profile_status = status;
        server.state.lock().unwrap().requests.clear();
        // The test server accepts the entered password. No probe or login
        // should happen before an explicit answer, even on a second attempt.
        let login = server
            .password_login(false, async {
                assert!(server.login_requests().is_empty());
                Ok("send-matrix-password".into())
            })
            .await
            .unwrap();
        assert_eq!(login.mode, AccountMode::Matrix);
        assert!(login.keys.is_none());
        assert_eq!(server.login_requests().len(), 1);
        assert_eq!(server.login_requests()[0]["password"], PASSWORD);

        server.state.lock().unwrap().requests.clear();
        let cancelled = server
            .password_login(false, async { Err("cancelled".into()) })
            .await;
        assert_eq!(cancelled.err().unwrap(), "cancelled");
        // A mode name alone is not confirmation to send the password.
        assert!(server
            .password_login(false, async { Ok("matrix-password".into()) })
            .await
            .is_err());
        assert!(server.login_requests().is_empty());
    }
}

#[tokio::test]
async fn chosen_pax_sign_in_never_retries_with_the_entered_password() {
    let server = Server::start().await;
    let keys = derive(USER, PASSWORD).await.unwrap();
    server.state.lock().unwrap().credential = Some(PASSWORD.into());
    for status in [None, Some(429), Some(500)] {
        server.state.lock().unwrap().login_status = status;
        server.state.lock().unwrap().requests.clear();
        assert!(server
            .password_login(false, async { Ok("pax-password".into()) })
            .await
            .is_err());
        let requests = server.login_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["identifier"]["user"], USER);
        assert_eq!(requests[0]["password"], keys.credential.as_str());
    }

    server.state.lock().unwrap().login_status = None;
    server.state.lock().unwrap().profile_status = Some(403);
    server.state.lock().unwrap().credential = Some(keys.credential.to_string());
    let login = server
        .password_login(false, async { Ok("pax-password".into()) })
        .await
        .unwrap();
    assert_eq!(login.mode, AccountMode::Pax);
    assert!(login.keys.is_some());
    assert!(login.descriptor.is_none());
    assert!(
        !serde_json::to_string(&server.state.lock().unwrap().requests)
            .unwrap()
            .contains(PASSWORD)
    );
}

#[tokio::test]
async fn automatic_login_preserves_standard_accounts_and_refuses_downgrades() {
    let server = Server::start().await;
    server.state.lock().unwrap().credential = Some(PASSWORD.into());
    server.state.lock().unwrap().profile =
        json!({PROFILE_FIELD:Descriptor::new(USER,AccountMode::Matrix,true)});
    let login = server
        .password_login(false, unexpected_prompt())
        .await
        .unwrap();
    assert_eq!(login.mode, AccountMode::Matrix);
    assert_eq!(server.login_requests().len(), 1);

    server.state.lock().unwrap().requests.clear();
    assert!(server
        .password_login(true, unexpected_prompt())
        .await
        .is_err());
    assert!(server.login_requests().is_empty());

    // The server accepts the human password, but the Pax descriptor forbids it.
    server.state.lock().unwrap().profile =
        json!({PROFILE_FIELD:Descriptor::new(USER,AccountMode::Pax,true)});
    assert!(server
        .password_login(false, unexpected_prompt())
        .await
        .is_err());
    assert_eq!(server.login_requests().len(), 1);

    // A local pin can resume enrollment even without a public profile.
    let keys = derive(USER, PASSWORD).await.unwrap();
    server.state.lock().unwrap().credential = Some(keys.credential.to_string());
    server.state.lock().unwrap().profile_status = Some(404);
    let login = server
        .password_login(true, unexpected_prompt())
        .await
        .unwrap();
    assert_eq!(login.mode, AccountMode::Pax);
    assert!(
        !serde_json::to_string(&server.state.lock().unwrap().requests)
            .unwrap()
            .contains(PASSWORD)
    );
}

#[tokio::test]
async fn transient_failures_and_invalid_profiles_never_offer_a_password_choice() {
    let server = Server::start().await;
    for status in [429, 500] {
        server.state.lock().unwrap().profile_status = Some(status);
        assert!(server
            .password_login(false, unexpected_prompt())
            .await
            .is_err());
    }
    server.state.lock().unwrap().profile_status = None;
    for profile in [
        Value::Null,
        json!({PROFILE_FIELD:null}),
        json!({PROFILE_FIELD:{"schema_version":999}}),
    ] {
        server.state.lock().unwrap().profile = profile;
        for pinned in [false, true] {
            assert!(server
                .password_login(pinned, unexpected_prompt())
                .await
                .is_err());
        }
    }
    assert!(server.login_requests().is_empty());
}
