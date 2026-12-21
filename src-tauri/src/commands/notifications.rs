//! Message banners and local mobile notification delivery.

use std::sync::Arc;

use matrix_sdk::{
    ruma::{RoomId, UserId},
    Room,
};
use tauri::{AppHandle, State};
use tauri_plugin_notification::{NotificationExt, PermissionState};

use crate::AppState;

/// Return a member's display name only when the room's member list is synced
/// and the name is confirmed unambiguous (across joined and invited members).
/// Otherwise return the exact Matrix ID so notification and call titles stay
/// unambiguous even under Android title truncation.
pub(crate) async fn notification_sender_label(room: &Room, sender: &UserId) -> String {
    if !room.are_members_synced() {
        return sender.as_str().to_owned();
    }
    room.get_member_no_sync(sender)
        .await
        .ok()
        .flatten()
        .filter(|member| !member.name_ambiguous())
        .and_then(|member| member.display_name().map(str::to_owned))
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| sender.as_str().to_owned())
}

#[tauri::command]
pub fn set_active_room(
    state: State<'_, Arc<AppState>>,
    app: AppHandle,
    room_id: Option<String>,
) {
    let parsed = room_id.as_deref().and_then(|id| RoomId::parse(id).ok());
    if let Ok(mut active) = state.active_room.lock() {
        *active = parsed.clone();
    }
    #[cfg(desktop)]
    if let Some(id) = parsed {
        if desktop::is_main_window_focused(&app) {
            desktop::dismiss_rooms(&app, &[id]);
        }
    }
    #[cfg(not(desktop))]
    let _ = app;
}

#[tauri::command]
pub fn message_notification_delivery() -> &'static str {
    if cfg!(desktop) {
        "desktop"
    } else if super::push::push_gateway_url().is_some() {
        "mobilePush"
    } else {
        "mobileLocal"
    }
}

#[tauri::command]
pub async fn notify_supported(app: AppHandle) -> Result<bool, String> {
    notification_permission(&app)
}

fn notification_permission(app: &AppHandle) -> Result<bool, String> {
    let notifications = app.notification();
    let state = notifications
        .permission_state()
        .map_err(|e| e.to_string())?;
    match state {
        PermissionState::Granted => Ok(true),
        PermissionState::Denied => Ok(false),
        _ => notifications
            .request_permission()
            .map(|state| state == PermissionState::Granted)
            .map_err(|e| e.to_string()),
    }
}

/// Local delivery for a mobile client without a push gateway.
#[tauri::command]
pub async fn notify_send(
    app: AppHandle,
    title: String,
    body: String,
    icon_path: Option<String>,
) -> Result<(), String> {
    let mut builder = app.notification().builder().title(&title).body(&body);
    #[cfg(target_os = "android")]
    {
        builder = builder.channel_id("pax_message_alerts");
    }
    if let Some(path) = icon_path.as_ref() {
        builder = builder.icon(path);
    }
    builder
        .show()
        .map_err(|e| format!("notification show: {e}"))
}

#[cfg(desktop)]
pub(super) mod desktop;

#[cfg(desktop)]
pub(crate) mod message_open;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        auth::SavedSession,
        pax_auth::tests::{client_without_sync, Server, TestDir, USER},
    };
    use matrix_sdk::{
        config::SyncSettings,
        ruma::{api::client::filter::FilterDefinition, RoomId},
    };
    use serde_json::{json, Value};

    fn member_event(user_id: &str, display_name: &str, membership: &str, event_id: &str) -> Value {
        json!({
            "type": "m.room.member",
            "state_key": user_id,
            "sender": user_id,
            "event_id": event_id,
            "origin_server_ts": 1,
            "content": {
                "membership": membership,
                "displayname": display_name,
            }
        })
    }

    fn room_sync_payload(state_events: Vec<Value>, timeline_events: Vec<Value>) -> Value {
        json!({
            "state": { "events": state_events },
            "timeline": { "events": timeline_events, "limited": false },
            "ephemeral": { "events": [] },
            "account_data": { "events": [] },
            "unread_notifications": {}
        })
    }

    #[tokio::test]
    async fn notification_sender_label_disambiguates_collisions_unsynced_cache_and_renames() {
        const ROOM: &str = "!notify:example.org";
        const SAM1: &str = "@sam1:example.org";
        const SAM2: &str = "@sam2:example.org";
        const SAM_INV: &str = "@sam_inv:example.org";

        let server = Server::start().await;
        let dir = TestDir::new();
        let sdk = client_without_sync(
            &server.home,
            &dir.0,
            SavedSession {
                user_id: USER.into(),
                device_id: "DEV".into(),
                access_token: "token".into(),
                refresh_token: None,
            },
        )
        .await;

        let room_id = RoomId::parse(ROOM).unwrap();
        let sam1 = UserId::parse(SAM1).unwrap();

        // 1. Unsynced / lazy-loaded member cache: even though only one "Sam" is
        //    present locally, uniqueness is unknown so we must return exact MXID.
        let initial_state = vec![
            member_event(USER, "Alice", "join", "$m_me"),
            member_event(SAM1, "Sam", "join", "$m_sam1"),
        ];
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), "/_matrix/client/v3/sync".into()),
            (
                200,
                json!({
                    "next_batch": "s1",
                    "rooms": { "join": { ROOM: room_sync_payload(initial_state.clone(), vec![]) } }
                }),
            ),
        );
        sdk.sync_once(
            SyncSettings::default().filter(FilterDefinition::with_lazy_loading().into()),
        )
        .await
        .unwrap();
        let room = sdk.get_room(&room_id).unwrap();
        assert!(
            !room.are_members_synced(),
            "lazy-loaded room should start with unsynced members"
        );
        assert_eq!(notification_sender_label(&room, &sam1).await, SAM1);

        // 2. Sync full member list with colliding joined names ("Sam" + "Sam").
        let members_path = format!("/_matrix/client/v3/rooms/{ROOM}/members");
        let mut joined_collision = vec![
            member_event(USER, "Alice", "join", "$m_me"),
            member_event(SAM1, "Sam", "join", "$m_sam1"),
            member_event(SAM2, "Sam", "join", "$m_sam2"),
        ];
        for member in &mut joined_collision {
            member["room_id"] = json!(ROOM);
        }
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), members_path),
            (200, json!({ "chunk": joined_collision })),
        );
        room.sync_members().await.unwrap();
        assert!(room.are_members_synced());
        assert_eq!(notification_sender_label(&room, &sam1).await, SAM1);

        // 3. Second joined "Sam" renames to "Samuel", removing the collision ->
        //    display name "Sam" is now safe to show.
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), "/_matrix/client/v3/sync".into()),
            (
                200,
                json!({
                    "next_batch": "s2",
                    "rooms": {
                        "join": {
                            ROOM: room_sync_payload(
                                vec![],
                                vec![member_event(SAM2, "Samuel", "join", "$m_sam2_rename")],
                            )
                        }
                    }
                }),
            ),
        );
        sdk.sync_once(SyncSettings::default().token("s1"))
            .await
            .unwrap();
        assert_eq!(notification_sender_label(&room, &sam1).await, "Sam");

        // 4. An invited user named "Sam" collides with joined "Sam" -> must
        //    fall back to exact MXID again.
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), "/_matrix/client/v3/sync".into()),
            (
                200,
                json!({
                    "next_batch": "s3",
                    "rooms": {
                        "join": {
                            ROOM: room_sync_payload(
                                vec![],
                                vec![member_event(SAM_INV, "Sam", "invite", "$m_sam_inv")],
                            )
                        }
                    }
                }),
            ),
        );
        sdk.sync_once(SyncSettings::default().token("s2"))
            .await
            .unwrap();
        assert_eq!(notification_sender_label(&room, &sam1).await, SAM1);
    }
}
