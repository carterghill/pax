use super::*;
use crate::{
    commands::{
        auth::SavedSession,
        pax_auth::tests::{client_without_sync, Server, TestDir, USER},
    },
    room_relationships::SpaceChildSync,
};

const ROOM: &str = "!test:example.org";
const BOB: &str = "@bob:example.org";
fn membership(id: &str, ts: u64, joined: bool) -> Value {
    json!({
        "type": MEMBER, "sender": BOB, "event_id": id,
        "origin_server_ts": ts, "sticky": {"duration_ms": 60000},
        "unsigned": {"sticky_duration_remaining_ms": 14000},
        "content": {"slot_id": SLOT, "sticky_key": "nonce", "application":{"type":"m.call"},
          "member":{"id":"nonce", "membership":if joined {"join"} else {"leave"}},
          "transports":{"published":[{"type":TRANSPORT,"url":"wss://sfu.example.org"}]}}
    })
}
fn parse(v: &Value) -> Entry {
    Entry::parse(v, &v["content"], None, 500).unwrap()
}

#[test]
fn ephemeral_map_uses_intended_expiry_then_event_id_and_local_remaining_time() {
    let mut map = Map::default();
    let a = membership("$a", 200, true);
    let b = membership("$b", 200, false);
    map.insert(parse(&b));
    map.insert(parse(&a));
    assert_eq!(map.entries.len(), 1);
    assert!(!map.entries[0].joined);
    let mut c = membership("$c", 300, true);
    c["sticky"]["duration_ms"] = json!(20000);
    map.insert(parse(&c));
    assert!(!map.entries[0].joined);
    let d = membership("$d", 301, true);
    map.insert(parse(&d));
    assert!(map.entries[0].joined);
    assert_eq!(map.entries[0].expires, 14500);
    map.redact("$d");
    map.insert(parse(&d));
    assert!(!map.entries[0].joined);
    let mut invalid = membership("$e", 302, true);
    invalid["content"]["member"]["id"] = json!("other");
    map.insert(parse(&invalid));
    assert!(!map.entries[0].joined);
    invalid["unsigned"] = json!({});
    assert!(Entry::parse(&invalid, &invalid["content"], None, 0).is_none());
}

#[test]
fn protocol_is_pinned_and_legacy_peers_and_sessions_remain_legacy() {
    assert!(choose(None, None, false, false).unwrap());
    assert!(!choose(None, Some(false), false, false).unwrap());
    assert!(!choose(None, Some(true), false, true).unwrap());
    assert!(choose(Some(true), None, false, true).unwrap());
    assert!(!choose(Some(false), None, true, false).unwrap());
    assert!(choose(None, None, true, true).is_err());
    assert!(choose(None, Some(false), true, false).is_err());
    assert!(!supports_rtc(&["v1.9".into(), "v1.19".into()]));
    assert!(supports_rtc(&["v1.20".into()]));
    assert!(supports_rtc(&["v1.21".into()]));
    for url in [
        "http://example.org",
        "ws://example.org",
        "wss://user@evil.test",
        "wss://host/?token=bad",
    ] {
        assert!(transport(&json!({"type":TRANSPORT,"url":url}), "example.org").is_none());
    }
}

#[test]
fn slot_encryption_must_match_the_room() {
    let mut content = json!({"status":"open","application":{"type":"m.call"}});
    assert!(open(&content, false));
    assert!(!open(&content, true));
    content["encryption"] = json!({"type":"unknown"});
    assert!(!open(&content, true));
    content["encryption"] = json!({"type":"m.per_member"});
    assert!(open(&content, true));
    assert!(!open(&content, false));
    content["status"] = json!("closed");
    assert!(!open(&content, true));
    assert_ne!(identity(USER, "id"), identity(BOB, "id"));
}

fn room_state() -> Value {
    json!({"state":{"events":[
        {"type":"m.room.create","state_key":"","sender":USER,"event_id":"$create","origin_server_ts":1,
            "content":{"creator":USER,"room_version":"10"}},
        {"type":"m.room.member","state_key":USER,"sender":USER,"event_id":"$me","origin_server_ts":2,
            "content":{"membership":"join"}},
        {"type":"m.room.member","state_key":BOB,"sender":BOB,"event_id":"$bob","origin_server_ts":3,
            "content":{"membership":"join"}},
        {"type":SLOT_EVENT,"state_key":SLOT,"sender":USER,"event_id":"$slot","origin_server_ts":4,
            "content":{"status":"open","application":{"type":"m.call"}}},
        {"type":"m.room.power_levels","state_key":"","sender":USER,"event_id":"$levels","origin_server_ts":5,
            "content":{"users":{USER:100}}}
    ]}})
}

fn sync(server: &Server, batch: &str, data: Value) {
    server.state.lock().unwrap().route_overrides.insert(
        ("GET".into(), "/_matrix/client/v3/sync".into()),
        (
            200,
            json!({"next_batch":batch,"rooms":{"join":{ROOM:data}}}),
        ),
    );
}

async fn client(server: &Server, dir: &TestDir) -> Client {
    client_without_sync(
        &server.home,
        &dir.0,
        SavedSession {
            user_id: USER.into(),
            device_id: "TEST".into(),
            access_token: "token".into(),
            refresh_token: None,
        },
    )
    .await
}

#[tokio::test]
async fn sticky_sync_discovery_token_and_explicit_leave_use_one_membership() {
    let server = Server::start().await;
    let dir = TestDir::new();
    let client = client(&server, &dir).await;
    let mut data = room_state();
    data["sticky"] = json!({"events":[membership("$join",100,true)]});
    sync(&server, "one", data);
    let mut cursor = SpaceChildSync::default();
    cursor.sync_once(&client, Default::default()).await.unwrap();
    let room = client.get_room(&RoomId::parse(ROOM).unwrap()).unwrap();
    assert!(cursor.rtc.changed.contains(ROOM));
    assert!(pushed_membership(&room, &UserId::parse(BOB).unwrap(), "$join").await);
    assert!(!pushed_membership(&room, &UserId::parse(USER).unwrap(), "$join").await);
    assert_eq!(members(&room).await.unwrap().len(), 1);
    assert!(Session::select(&room, None, None).await.is_err());
    {
        let mut mock = server.state.lock().unwrap();
        for (method, path, response) in [
            (
                "GET",
                "/_matrix/client/versions",
                json!({"versions":["v1.20"]}),
            ),
            (
                "GET",
                "/_matrix/client/v1/rtc/transports",
                json!({"transports":[
                {"type":"invalid"},{"type":TRANSPORT,"url":"wss://local.example.org"}]}),
            ),
            (
                "POST",
                "/_matrix/client/v1/rtc/livekit/get_token",
                json!({"jwt":"test-jwt"}),
            ),
        ] {
            mock.route_overrides
                .insert((method.into(), path.into()), (200, response));
        }
    }
    let session = Session::select(&room, None, None).await.unwrap().unwrap();
    assert_eq!(session.focus.url, "wss://sfu.example.org");
    assert_eq!(session.token().await.unwrap().jwt, "test-jwt");
    assert_ne!(
        session.id,
        Session::select(&room, None, None)
            .await
            .unwrap()
            .unwrap()
            .id
    );
    session.send(None).await.unwrap();
    session.leave().await.unwrap();
    {
        let mock = server.state.lock().unwrap();
        assert_eq!(mock.sticky_sends.len(), 2);
        for (target, content) in &mock.sticky_sends {
            assert!(target.contains("/send/m.rtc.member/"));
            assert!(target.ends_with("sticky_duration_ms=300000"));
            assert_eq!(content["member"]["id"], session.id);
            assert_eq!(content["sticky_key"], session.id);
        }
        assert_eq!(mock.sticky_sends[0].1["member"]["membership"], "join");
        assert_eq!(mock.sticky_sends[1].1["member"]["membership"], "leave");
        assert!(!mock
            .requests
            .iter()
            .any(|(_, path, _)| path.contains("msc3401") || path.ends_with("/sfu/get")));
    }
    sync(
        &server,
        "two",
        json!({"timeline":{"events":[membership("$leave",102,false)]},
        "sticky":{"events":[membership("$join",100,true)]}}),
    );
    cursor.sync_once(&client, Default::default()).await.unwrap();
    assert!(members(&room).await.unwrap().is_empty());
    sync(
        &server,
        "three",
        json!({"timeline":{"events":[membership("$again",103,true),
        {"type":SLOT_EVENT,"state_key":SLOT,"sender":USER,"event_id":"$close","origin_server_ts":104,
         "content":{"status":"closed"}}]}}),
    );
    cursor.sync_once(&client, Default::default()).await.unwrap();
    assert!(members(&room).await.unwrap().is_empty());
    assert!(!session.valid().await);
    assert!(session.send(None).await.is_err());
    assert!(Session::select(&room, None, None).await.is_err());
}

#[tokio::test]
async fn megolm_sticky_roundtrip_binds_to_the_encrypting_device_and_rejects_plaintext() {
    let server = Server::start().await;
    let dir = TestDir::new();
    let client = client(&server, &dir).await;
    let mut data = room_state();
    let state = data["state"]["events"].as_array_mut().unwrap();
    state[3]["content"]["encryption"] = json!({"type":"m.per_member"});
    state.remove(2);
    state.push(
        json!({"type":"m.room.encryption","state_key":"","sender":USER,"event_id":"$encryption",
        "origin_server_ts":5,"content":{"algorithm":"m.megolm.v1.aes-sha2"}}),
    );
    server.state.lock().unwrap().route_overrides.insert(
        (
            "GET".into(),
            format!("/_matrix/client/v3/rooms/{ROOM}/members"),
        ),
        (200, json!({"chunk":[state[1]]})),
    );
    sync(&server, "first", data);
    let mut cursor = SpaceChildSync::default();
    cursor.sync_once(&client, Default::default()).await.unwrap();
    server.state.lock().unwrap().credential = Some("password".into());
    crate::commands::pax_auth::bootstrap_identity(&client, "password")
        .await
        .unwrap();
    let room = client.get_room(&RoomId::parse(ROOM).unwrap()).unwrap();
    let session = Session {
        room: room.clone(),
        encrypted: true,
        id: "test-nonce".into(),
        focus: Focus {
            url: "wss://sfu.example.org".into(),
            server: "example.org".into(),
        },
        names: Default::default(),
        delay_id: Default::default(),
    };
    session.send(None).await.unwrap();
    assert!(session.schedule_leave().await.is_none());
    {
        let mut mock = server.state.lock().unwrap();
        mock.route_overrides.insert(("GET".into(),"/_matrix/client/v3/capabilities".into()),
            (200,json!({"capabilities":{"m.delayed_events":{"max_delay_ms":20000,"max_scheduled":1}}})));
        for action in ["restart", "cancel"] {
            mock.route_overrides.insert(
                (
                    "POST".into(),
                    format!("/_matrix/client/v1/delayed_events/test-delay/{action}"),
                ),
                (200, json!({})),
            );
        }
    }
    assert_eq!(
        session.schedule_leave().await,
        Some(Duration::from_secs(20))
    );
    assert!(session.manage_delay("restart").await);
    let encrypted = {
        let mock = server.state.lock().unwrap();
        let (_, _, delayed) = mock
            .requests
            .iter()
            .find(|(_, path, _)| path.contains("/delayed_event/m.room.encrypted/"))
            .unwrap();
        assert_eq!(delayed["delay_ms"], 20000);
        assert_eq!(delayed["sticky_duration_ms"], LEASE_MS);
        assert_eq!(delayed["content"]["algorithm"], "m.megolm.v1.aes-sha2");
        assert!(!delayed.to_string().contains("test-nonce"));
        let (url, body) = &mock.sticky_sends[0];
        assert!(url.contains("/send/m.room.encrypted/"));
        assert!(!body.to_string().contains("test-nonce"));
        body.clone()
    };
    let mut wire = membership("$encrypted", 100, true);
    wire["sender"] = json!(USER);
    wire["type"] = json!("m.room.encrypted");
    wire["content"] = encrypted;
    let mut plaintext = membership("$plain", 101, true);
    plaintext["sender"] = json!(USER);
    sync(
        &server,
        "second",
        json!({"sticky":{"events":[wire,plaintext]}}),
    );
    cursor.sync_once(&client, Default::default()).await.unwrap();
    let list = members(&room).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, session.id);
    assert!(list[0].own_device(&client).await);
    sync(
        &server,
        "third",
        json!({"timeline":{"events":[{"type":"m.room.redaction","sender":USER,
        "event_id":"$redaction","origin_server_ts":105,"redacts":"$encrypted","content":{}}]}}),
    );
    cursor.sync_once(&client, Default::default()).await.unwrap();
    assert!(members(&room).await.unwrap().is_empty());
}

#[tokio::test]
async fn legacy_fallback_and_overlapping_devices_share_one_presence_row() {
    let server = Server::start().await;
    let dir = TestDir::new();
    let client = client(&server, &dir).await;
    let mut cursor = SpaceChildSync::default();
    sync(&server, "old", room_state());
    cursor.sync_once(&client, Default::default()).await.unwrap();
    let room = client.get_room(&RoomId::parse(ROOM).unwrap()).unwrap();
    assert!(Session::select(&room, None, None).await.unwrap().is_none());
    {
        let mut mock = server.state.lock().unwrap();
        assert!(!mock
            .requests
            .iter()
            .any(|(_, path, _)| path.ends_with("/rtc/transports")));
        mock.route_overrides.insert(
            ("GET".into(), "/_matrix/client/versions".into()),
            (200, json!({"versions":["v1.20"]})),
        );
    }
    // v1.20 without the optional transport endpoint also keeps the legacy path.
    assert!(Session::select(&room, None, None).await.unwrap().is_none());
    server.state.lock().unwrap().route_overrides.insert(
        ("GET".into(), "/_matrix/client/v1/rtc/transports".into()),
        (
            200,
            json!({"transports":[{"type":TRANSPORT,"url":"wss://sfu.example.org"}]}),
        ),
    );
    assert!(Session::select(&room, None, None).await.unwrap().is_some());
    assert!(Session::select(&room, None, Some(false))
        .await
        .unwrap()
        .is_none());
    let legacy = json!({
        "type":"org.matrix.msc3401.call.member","state_key":format!("_{BOB}_PHONE_m.call"),
        "sender":BOB,"event_id":"$legacy","origin_server_ts":now_ms(),
        "content":{"application":"m.call","call_id":"","device_id":"PHONE","expires":60000,"scope":"m.room"}
    });
    sync(&server, "legacy", json!({"timeline":{"events":[legacy]}}));
    cursor.sync_once(&client, Default::default()).await.unwrap();
    assert!(Session::select(&room, None, Some(true))
        .await
        .unwrap()
        .is_none());
    let mut second = membership("$other", 105, true);
    second["content"]["sticky_key"] = json!("device2");
    second["content"]["member"]["id"] = json!("device2");
    sync(
        &server,
        "both",
        json!({"sticky":{"events":[membership("$one",100,true),second]}}),
    );
    cursor.sync_once(&client, Default::default()).await.unwrap();
    let (users, expiry) = crate::voice_presence::active_call_users(&room)
        .await
        .unwrap();
    assert_eq!(users.len(), 1);
    assert!(users.contains(BOB));
    assert!(expiry.unwrap() <= now_ms() + 14000);
    assert!(Session::select(&room, Some(false), None)
        .await
        .unwrap()
        .is_none());
    assert!(Session::select(&room, Some(true), None)
        .await
        .unwrap()
        .is_some());
    assert!(server.state.lock().unwrap().sticky_sends.is_empty());
}
