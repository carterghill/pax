//! Exercise the same sync, SQLite and encrypted send path as a signed-in client.
use crate::{
    commands::{
        auth::SavedSession,
        pax_auth::tests::{client_without_sync, Server, TestDir, USER},
        room_listing::tests::joined_room,
    },
    room_relationships::SpaceChildSync,
};
use matrix_sdk::{
    ruma::{
        events::room::{member::OriginalSyncRoomMemberEvent, message::RoomMessageEventContent},
        serde::Raw,
        RoomId, UserId,
    },
    store::StateStoreDataKey,
    Client, Room,
};
use matrix_sdk_crypto::{store::CryptoStore, DecryptionSettings, OlmMachine, TrustRequirement};
use matrix_sdk_sqlite::SqliteCryptoStore;
use serde_json::{json, Value};

const ROOM: &str = "!rotation:example.org";
const BOB: &str = "@bob:example.org";

fn member(id: &str, membership: &str) -> Value {
    json!({
        "event_id": format!("${id}"), "origin_server_ts": 15, "sender": USER,
        "type": "m.room.member", "state_key": BOB, "content": {"membership": membership}
    })
}

async fn sync(server: &Server, client: &Client, token: &str, update: Value) {
    server.state.lock().unwrap().route_overrides.insert(
        ("GET".into(), "/_matrix/client/v3/sync".into()),
        (
            200,
            json!({"next_batch":token, "rooms":{"join":{ROOM:update}}}),
        ),
    );
    client.sync_once(Default::default()).await.unwrap();
}

async fn open(server: &Server, dir: &TestDir) -> Client {
    client_without_sync(
        &server.home,
        &dir.0,
        SavedSession {
            user_id: USER.into(),
            device_id: "SENDER".into(),
            access_token: "token".into(),
            refresh_token: None,
        },
    )
    .await
}

fn room(client: &Client) -> Room {
    client.get_room(&RoomId::parse(ROOM).unwrap()).unwrap()
}

async fn setup(server: &Server, dir: &TestDir) -> Client {
    let client = open(server, dir).await;
    let mut data = joined_room(&[(USER, "Alice")]);
    let events = data["state"]["events"].as_array_mut().unwrap();
    let mut own = events[1].clone();
    own["room_id"] = json!(ROOM);
    server.state.lock().unwrap().route_overrides.insert(
        (
            "GET".into(),
            format!("/_matrix/client/v3/rooms/{ROOM}/members"),
        ),
        (200, json!({"chunk":[own]})),
    );
    events.push(
        json!({"type":"m.room.history_visibility","sender":USER,"state_key":"",
        "event_id":"$history","origin_server_ts":3,"content":{"history_visibility":"shared"}}),
    );
    events.push(json!({"type":"m.room.encryption","sender":USER,"state_key":"",
        "event_id":"$encryption","origin_server_ts":4,"content":{"algorithm":"m.megolm.v1.aes-sha2"}}));
    sync(server, &client, "first", data).await;
    client
}

async fn send(server: &Server, client: &Client, id: &str) -> Value {
    let path = format!("/_matrix/client/v3/rooms/{ROOM}/send/m.room.encrypted/{id}");
    server.state.lock().unwrap().route_overrides.insert(
        ("PUT".into(), path.clone()),
        (200, json!({"event_id":format!("${id}")})),
    );
    room(client)
        .send(RoomMessageEventContent::text_plain(id))
        .with_transaction_id(id.into())
        .await
        .unwrap();
    let mock = server.state.lock().unwrap();
    let (_, _, body) = mock
        .requests
        .iter()
        .find(|(_, url, _)| *url == path)
        .unwrap();
    assert!(body["session_id"].is_string());
    body.clone()
}

#[tokio::test]
async fn invite_then_leave_between_sends_retires_even_a_history_shared_key() {
    let server = Server::start().await;
    let dir = TestDir::new();
    let client = setup(&server, &dir).await;
    let old = send(&server, &client, "before").await;
    assert_eq!(
        old["session_id"],
        send(&server, &client, "another").await["session_id"]
    );
    sync(
        &server,
        &client,
        "invite",
        json!({"timeline":{"events":[member("i", "invite")]}}),
    )
    .await;

    assert!(
        !persisted_invalidation(&dir).await,
        "an ordinary invite alone is not a departure"
    );

    // Simulate another device forwarding the eligible history to the invitee.
    let id = RoomId::parse(ROOM).unwrap();
    let store = SqliteCryptoStore::open(&dir.0, None).await.unwrap();
    let session = store
        .get_inbound_group_session(&id, old["session_id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert!(session.shared_history());
    let forwarder = OlmMachine::new(&UserId::parse(USER).unwrap(), "SECOND".into()).await;
    forwarder
        .store()
        .import_exported_room_keys(vec![session.export().await], |_, _| {})
        .await
        .unwrap();
    let keys = forwarder
        .store()
        .export_room_keys(|s| s.shared_history())
        .await
        .unwrap();
    assert_eq!(keys.len(), 1);
    let bob = OlmMachine::new(&UserId::parse(BOB).unwrap(), "BOB".into()).await;
    bob.store()
        .import_exported_room_keys(keys, |_, _| {})
        .await
        .unwrap();
    let settings = DecryptionSettings {
        sender_device_trust_requirement: TrustRequirement::Untrusted,
    };
    let encrypted = |body: &Value, event: &str| {
        Raw::new(&json!({
            "type":"m.room.encrypted", "sender":USER, "event_id":event,
            "origin_server_ts":25, "content":body
        }))
        .unwrap()
        .cast_unchecked()
    };
    bob.decrypt_room_event(&encrypted(&old, "$before"), &id, &settings)
        .await
        .unwrap();

    sync(
        &server,
        &client,
        "leave",
        json!({"timeline":{"events":[member("l","leave")]}}),
    )
    .await;
    let new = send(&server, &client, "after").await;
    assert_ne!(old["session_id"], new["session_id"]);
    assert!(bob
        .decrypt_room_event(&encrypted(&new, "$after"), &id, &settings)
        .await
        .is_err());
    assert_eq!(
        new["session_id"],
        send(&server, &client, "again").await["session_id"]
    );
}

#[tokio::test]
async fn limited_sync_rotates_a_session_still_on_disk() {
    let server = Server::start().await;
    let dir = TestDir::new();
    let client = setup(&server, &dir).await;
    let before = send(&server, &client, "before").await;
    drop(client);
    let client = open(&server, &dir).await;
    sync(
        &server,
        &client,
        "gap",
        json!({
            "state":{"events":[member("gone","leave")]},
            "timeline":{"limited":true,"prev_batch":"p1","events":[]}
        }),
    )
    .await;
    // Check the persisted flag before sending can trigger a /members reload.
    assert!(persisted_invalidation(&dir).await);
    drop(client);
    let client = open(&server, &dir).await;
    let after = send(&server, &client, "after").await;
    assert_ne!(before["session_id"], after["session_id"]);
}

#[tokio::test]
async fn state_after_does_not_hide_a_departure_in_the_timeline() {
    let server = Server::start().await;
    let dir = TestDir::new();
    let client = setup(&server, &dir).await;
    let before = send(&server, &client, "before").await;
    sync(
        &server,
        &client,
        "change",
        json!({
            "timeline":{"events":[member("depart","ban"),member("return","join")]},
            "state_after":{"events":[member("return","join")]}
        }),
    )
    .await;
    assert_ne!(
        before["session_id"],
        send(&server, &client, "after").await["session_id"]
    );
}

async fn persisted_invalidation(dir: &TestDir) -> bool {
    let store = SqliteCryptoStore::open(&dir.0, None).await.unwrap();
    store.load_account().await.unwrap().unwrap();
    store
        .get_outbound_group_session(&RoomId::parse(ROOM).unwrap())
        .await
        .unwrap()
        .unwrap()
        .invalidated()
}

#[tokio::test]
async fn limited_invite_rotates_on_send_natively_even_after_restart() {
    let server = Server::start().await;
    let dir = TestDir::new();
    let client = setup(&server, &dir).await;
    let old = send(&server, &client, "before").await;
    sync(
        &server,
        &client,
        "gap",
        json!({
            "state_after":{"events":[member("invited","invite")]},
            "timeline":{"limited":true,"prev_batch":"p1","events":[]}
        }),
    )
    .await;
    drop(client);
    let client = open(&server, &dir).await;
    let rotated = send(&server, &client, "rotated").await;
    assert_ne!(old["session_id"], rotated["session_id"]);
}

#[tokio::test]
async fn pax_sync_retires_keys_on_limited_sync_and_state_reset_only_when_token_advances() {
    let server = Server::start().await;
    let dir = TestDir::new();
    let client = setup(&server, &dir).await;
    let old = send(&server, &client, "before").await;
    let mut pax_sync = SpaceChildSync::default();

    server.state.lock().unwrap().route_overrides.insert(
        ("GET".into(), "/_matrix/client/v3/sync".into()),
        (
            200,
            json!({
                "next_batch": "gap",
                "rooms": {
                    "join": {
                        ROOM: {
                            "state_after": {"events": [member("invited", "invite")]},
                            "timeline": {"limited": true, "prev_batch": "p1", "events": []}
                        }
                    }
                }
            }),
        ),
    );
    pax_sync
        .sync_once(&client, Default::default())
        .await
        .unwrap();
    assert!(persisted_invalidation(&dir).await);
    let rotated = send(&server, &client, "rotated").await;
    assert_ne!(old["session_id"], rotated["session_id"]);

    // Duplicate tokens remain no-ops, even when re-delivering the same limited batch.
    pax_sync
        .sync_once(&client, Default::default())
        .await
        .unwrap();
    assert!(!persisted_invalidation(&dir).await);

    // Clearing the persisted sync cursor forces an initial/reset sync against an
    // existing crypto store. Pax must retire the pre-reset outbound key.
    client
        .state_store()
        .remove_kv_data(StateStoreDataKey::SyncToken)
        .await
        .unwrap();
    drop(client);
    let client = open(&server, &dir).await;
    server.state.lock().unwrap().route_overrides.insert(
        ("GET".into(), "/_matrix/client/v3/sync".into()),
        (
            200,
            json!({"next_batch":"reset","rooms":{"join":{ROOM:joined_room(&[(USER,"Alice")])}}}),
        ),
    );
    SpaceChildSync::default()
        .sync_once(&client, Default::default())
        .await
        .unwrap();
    assert!(persisted_invalidation(&dir).await);
    let after_reset = send(&server, &client, "after-reset").await;
    assert_ne!(rotated["session_id"], after_reset["session_id"]);
}

#[tokio::test]
async fn departure_has_rotated_before_sync_handlers_can_send() {
    let server = Server::start().await;
    let dir = TestDir::new();
    let client = setup(&server, &dir).await;
    let before = send(&server, &client, "before").await;
    sync(
        &server,
        &client,
        "ordinary",
        json!({"timeline":{"events":[]}}),
    )
    .await;
    assert_eq!(
        before["session_id"],
        send(&server, &client, "ordinary").await["session_id"]
    );

    let path = format!("/_matrix/client/v3/rooms/{ROOM}/send/m.room.encrypted/handler");
    server.state.lock().unwrap().route_overrides.insert(
        ("PUT".into(), path.clone()),
        (200, json!({"event_id":"$handler"})),
    );
    client.add_event_handler(|_: OriginalSyncRoomMemberEvent, room: Room| async move {
        room.send(RoomMessageEventContent::text_plain("handler"))
            .with_transaction_id("handler".into())
            .await
            .unwrap();
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(15),
        sync(
            &server,
            &client,
            "departure",
            json!({"state":{"events":[member("exit","leave")]}}),
        ),
    )
    .await
    .expect("sync must release the room lock before handlers run");
    let mock = server.state.lock().unwrap();
    let (_, _, content) = mock
        .requests
        .iter()
        .find(|(_, url, _)| *url == path)
        .unwrap();
    assert!(content["session_id"].is_string());
    assert_ne!(before["session_id"], content["session_id"]);
}
