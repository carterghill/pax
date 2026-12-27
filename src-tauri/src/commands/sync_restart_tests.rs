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
            Arc::default(),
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

#[tokio::test]
async fn room_thread_sync_delivers_the_reply_without_counting_it_as_main_chat() {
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
    let mut handlers = SyncHandlers::new(&sdk);
    let raw: RawUnreadMessageCounts = Default::default();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    register_room_message_handler(
        &mut handlers,
        Arc::new(crate::avatars::AvatarService::new(Arc::new(
            crate::file_cache::FileCache::new(),
        ))),
        raw.clone(),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        move |update| { let _ = tx.send(update); },
    );
    next_message(&server, "$child");
    {
        let mut state = server.state.lock().unwrap();
        let (_, response) = state.route_overrides
            .get_mut(&("GET".into(), "/_matrix/client/v3/sync".into())).unwrap();
        response["rooms"]["join"]["!test:example.org"]["timeline"]["events"][0]
            ["content"]["m.relates_to"] = json!({
                "rel_type": "m.thread", "event_id": "$root",
                "is_falling_back": true, "m.in_reply_to": { "event_id": "$previous" }
            });
    }
    sdk.sync_once(SyncSettings::default()).await.unwrap();
    let RoomMessageUpdate::ThreadReply(activity) = rx.try_recv().unwrap() else {
        panic!("Missing thread activity");
    };
    assert_eq!(activity["rootId"], "$root");
    assert_eq!(activity["eventId"], "$child");
    let RoomMessageUpdate::Message(payload) = rx.try_recv().unwrap() else {
        panic!("Missing reply");
    };
    assert_eq!(payload.message.thread_root_id.as_deref(), Some("$root"));
    assert_eq!(payload.message.reply_to.unwrap().event_id, "$previous");
    assert!(raw.lock().await.is_empty());
}

#[tokio::test]
async fn live_notices_require_the_room_tag_and_announcement_markers_are_only_hints() {
    let server = Server::start().await;
    server.state.lock().unwrap().joined_test_room = true;
    let dir = TestDir::new();
    let sdk = client(&server.home, &dir.0, SavedSession {
        user_id: USER.into(), device_id: "ONE".into(), access_token: "one".into(), refresh_token: None,
    }).await;
    let avatars = Arc::new(crate::avatars::AvatarService::new(Arc::new(
        crate::file_cache::FileCache::new(),
    )));
    let raw: RawUnreadMessageCounts = Default::default();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut handlers = SyncHandlers::new(&sdk);
    register_room_message_handler(
        &mut handlers, avatars, raw.clone(), Arc::default(), Arc::default(), Arc::default(),
        move |update| { tx.send(update).ok(); },
    );
    for (id, tagged, content, expected) in [
        ("outside", false, json!({"msgtype":"m.server_notice","body":"Hidden",
            "server_notice_type":"m.server_notice.usage_limit_reached"}), None),
        ("marked", false, json!({"msgtype":"m.text","body":"Hello","com.carter.pax.announcement":true,
            "role":"administrator"}), Some(Notice::AnnouncementCandidate)),
        ("inside", true, json!({"msgtype":"m.server_notice","body":"Server limit",
            "server_notice_type":"m.server_notice.usage_limit_reached"}), Some(Notice::Server)),
    ] {
        let tags = if tagged { json!({"m.server_notice":{}}) } else { json!({}) };
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), "/_matrix/client/v3/sync".into()),
            (200, json!({"next_batch":id,"rooms":{"join":{"!test:example.org":{
                "account_data":{"events":[{"type":"m.tag","content":{"tags":tags}}]},
                "timeline":{"events":[{"type":"m.room.message","sender":"@bob:example.org",
                    "event_id":format!("${id}"),"origin_server_ts":100,"content":content}]}
            }}}})),
        );
        sdk.sync_once(Default::default()).await.unwrap();
        if expected.is_none() {
            assert!(raw.lock().await.is_empty());
        } else {
            let RoomMessageUpdate::Message(update) = rx.try_recv().unwrap() else {
                panic!("expected a message");
            };
            assert_eq!(update.message.notice, expected);
        }
        assert!(rx.try_recv().is_err());
    }
}

#[tokio::test]
async fn sticker_sync_and_history_show_the_same_media_and_reply() {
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
    ).await;
    let room = resolve_room(&sdk, "!test:example.org").unwrap();
    let avatars = Arc::new(crate::avatars::AvatarService::new(Arc::new(
        crate::file_cache::FileCache::new(),
    )));
    let raw: RawUnreadMessageCounts = Default::default();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut handlers = SyncHandlers::new(&sdk);
    register_room_message_handler(
        &mut handlers, avatars.clone(), raw.clone(), Arc::default(),
        Arc::default(), Arc::default(), move |update| { tx.send(update).ok(); },
    );

    let event = json!({
        "type": "m.sticker", "sender": "@bob:example.org",
        "event_id": "$sticker", "origin_server_ts": 123,
        "content": {
            "url": "mxc://example.org/wave", "body": "Waving",
            "info": { "w": 128, "h": 64, "mimetype": "image/webp" },
            "m.relates_to": { "m.in_reply_to": { "event_id": "$parent" } }
        }
    });
    server.state.lock().unwrap().route_overrides.insert(
        ("GET".into(), "/_matrix/client/v3/sync".into()),
        (200, json!({
            "next_batch": "sticker-sync",
            "rooms": {"join": {"!test:example.org": {"timeline": {"events": [event]}}}}
        })),
    );
    sdk.sync_once(SyncSettings::default()).await.unwrap();
    let RoomMessageUpdate::Message(payload) = rx.try_recv().unwrap() else {
        panic!("expected a room message");
    };
    assert_eq!(raw.lock().await[room.room_id()].count(), 1);
    let live = serde_json::to_value(payload.message).unwrap();
    assert_eq!(live["sticker"], true);
    assert_eq!(live["body"], "Waving");
    assert_eq!(live["replyTo"]["eventId"], "$parent");
    assert_eq!(live["imageWidth"], 128);
    assert_eq!(live["imageHeight"], 64);
    assert_eq!(live["imageMediaRequest"], json!({
        "source": {"url": "mxc://example.org/wave"}, "format": "File"
    }));

    let timeline = TimelineEvent::from_plaintext(Raw::from_json_string(event.to_string()).unwrap());
    let batch = build_message_infos_from_timeline_events(
        &room, vec![timeline], &avatars, &HashSet::new(),
    ).await.unwrap();
    assert_eq!(serde_json::to_value(&batch.messages).unwrap(), json!([live]));

    // No /messages route is supplied. The cold-room preview must come
    // from the SDK event cache, without claiming a live receipt or cursor.
    let events = local_tail(&room).await.expect("synced room tail");
    let preview = project_timeline(&room, events, &avatars, &HashSet::new(), false).await.unwrap();
    assert!(preview.latest_event_id.is_none());
    assert!(preview.prev_batch.is_none());
    let sticker = preview.messages.iter().find(|m| m.event_id == "$sticker").unwrap();
    assert_eq!(serde_json::to_value(sticker).unwrap(), live);
}
