use super::*;
use crate::commands::{
    auth::SavedSession,
    pax_auth::tests::{client, Server, TestDir, USER},
    unread::RawUnreadMessageCounts,
};
use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::room_id;
use serde_json::json;

fn next_message(server: &Server, event_id: &str) {
    server.state.lock().unwrap().route_overrides.insert(
        ("GET".into(), "/_matrix/client/v3/sync".into()),
        (
            200,
            json!({
                "next_batch": format!("after-{event_id}"),
                "rooms": { "join": { "!test:example.org": { "timeline": { "events": [{
                    "type": "m.room.message", "event_id": event_id, "sender": "@bob:example.org",
                    "origin_server_ts": 100, "content": { "msgtype": "m.text", "body": "hello" }
                }] } } } },
            }),
        ),
    );
}

#[tokio::test]
async fn restarting_sync_on_the_same_client_counts_and_delivers_each_message_once() {
    let server = Server::start().await;
    server.state.lock().unwrap().joined_test_room = true;
    let dir = TestDir::new();
    let sdk = client(
        &server.home,
        &dir.0,
        SavedSession {
            user_id: USER.into(),
            device_id: "ONE".into(),
            access_token: "one".into(),
            refresh_token: None,
        },
    )
    .await;
    let delivered = Arc::new(std::sync::Mutex::new(Vec::new()));
    let room_id = room_id!("!test:example.org");
    let raw: RawUnreadMessageCounts = Default::default();
    let avatars = Arc::new(crate::avatars::AvatarService::new(Arc::new(
        crate::file_cache::FileCache::new(),
    )));
    let pending = Default::default();
    let ignored = Default::default();
    let register = || {
        let mut handlers = SyncHandlers::new(&sdk);
        let delivered = delivered.clone();
        register_room_message_handler(
            &mut handlers,
            avatars.clone(),
            raw.clone(),
            Arc::clone(&pending),
            Arc::clone(&ignored),
            move |update| match update {
                RoomMessageUpdate::Message(payload) => {
                    delivered.lock().unwrap().push(payload.message.event_id)
                }
                _ => panic!("Expected a new room message"),
            },
        );
        handlers
    };

    next_message(&server, "$before");
    let (synced, first_poll) = tokio::sync::oneshot::channel();
    let first_client = sdk.clone();
    let first_run = register().spawn(async move {
        first_client
            .sync_once(SyncSettings::default())
            .await
            .unwrap();
        synced.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    first_poll.await.unwrap();
    assert_eq!(raw.lock().await[room_id].count(), 1);
    first_run.abort();
    assert!(first_run.await.unwrap_err().is_cancelled());

    // A poll by another caller while Pax sync is stopped must have no Pax callbacks.
    next_message(&server, "$paused");
    sdk.sync_once(SyncSettings::default()).await.unwrap();
    assert_eq!(raw.lock().await[room_id].count(), 1);

    next_message(&server, "$after");
    let second_client = sdk.clone();
    register()
        .spawn(async move {
            second_client
                .sync_once(SyncSettings::default())
                .await
                .unwrap();
        })
        .await
        .unwrap();

    next_message(&server, "$finished");
    sdk.sync_once(SyncSettings::default()).await.unwrap();
    assert_eq!(raw.lock().await[room_id].count(), 2);
    assert_eq!(*delivered.lock().unwrap(), ["$before", "$after"]);
}
