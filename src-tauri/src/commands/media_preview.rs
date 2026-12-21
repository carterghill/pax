//! Matrix v1.20 `m.media_preview_config` account data (MSC4278).
//!
//! Reads global and per-room `m.media_preview_config` from the local Matrix
//! state store (populated by sync) and writes updates back via Matrix account
//! data while preserving unknown fields.

use std::collections::HashMap;
use std::sync::Arc;

use matrix_sdk::ruma::api::client::config::set_room_account_data;
use matrix_sdk::ruma::events::{GlobalAccountDataEventType, RoomAccountDataEventType};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tauri::{AppHandle, Emitter, State};

use super::{fmt_error_chain, get_client, resolve_room};
use crate::AppState;

pub(super) const MEDIA_PREVIEW_CONFIG_EVENT_TYPE: &str = "m.media_preview_config";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MediaPreviewConfigSnapshot {
    pub global: Option<Value>,
    pub rooms: HashMap<String, Value>,
}

fn extract_content(raw_json: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(raw_json).ok()?;
    let content = value.get("content").unwrap_or(&value);
    content.is_object().then(|| content.clone())
}

// A failed store read must not look like a missing setting (which permits previews).
pub(super) async fn read_snapshot(client: &Client) -> Result<MediaPreviewConfigSnapshot, String> {
    let global = client
        .account()
        .account_data_raw(GlobalAccountDataEventType::from(
            MEDIA_PREVIEW_CONFIG_EVENT_TYPE,
        ))
        .await
        .map_err(|e| fmt_error_chain(&e))?
        .map(|raw| extract_content(raw.json().get()).ok_or("Invalid global media preview config"))
        .transpose()?;

    let mut rooms = HashMap::new();
    let room_event_type = RoomAccountDataEventType::from(MEDIA_PREVIEW_CONFIG_EVENT_TYPE);
    for room in client.rooms() {
        if let Some(raw) = room
            .account_data(room_event_type.clone())
            .await
            .map_err(|e| fmt_error_chain(&e))?
        {
            let content =
                extract_content(raw.json().get()).ok_or("Invalid room media preview config")?;
            rooms.insert(room.room_id().to_string(), content);
        }
    }

    Ok(MediaPreviewConfigSnapshot { global, rooms })
}

fn apply_field(map: &mut Map<String, Value>, key: &str, update: Option<Option<String>>) {
    match update {
        Some(Some(val)) => {
            map.insert(key.to_string(), Value::String(val));
        }
        Some(None) => {
            map.remove(key);
        }
        None => {}
    }
}

#[tauri::command]
pub async fn get_media_preview_config(
    state: State<'_, Arc<AppState>>,
) -> Result<MediaPreviewConfigSnapshot, String> {
    // Before the first sync, an empty store doesn't confirm Matrix's permissive defaults.
    if !state.sync_ready.load(std::sync::atomic::Ordering::Acquire) {
        return Err("Waiting for initial Matrix sync".into());
    }
    let client = get_client(&state).await?;
    read_snapshot(&client).await
}

/// Update global or per-room `m.media_preview_config` account data.
///
/// Each field uses `Option<Option<String>>`:
/// - `None` (omitted): leave unchanged
/// - `Some(None)` (null): clear field so it falls back to parent/default
/// - `Some(Some("on" | "off" | "private"))`: set field value
#[tauri::command]
pub async fn set_media_preview_config(
    state: State<'_, Arc<AppState>>,
    app: AppHandle,
    room_id: Option<String>,
    media_previews: Option<Option<String>>,
    invite_avatars: Option<Option<String>>,
) -> Result<MediaPreviewConfigSnapshot, String> {
    if let Some(Some(ref val)) = media_previews {
        if !matches!(val.as_str(), "on" | "off" | "private") {
            return Err("Invalid media_previews value.".into());
        }
    }
    if let Some(Some(ref val)) = invite_avatars {
        if !matches!(val.as_str(), "on" | "off") {
            return Err("Invalid invite_avatars value.".into());
        }
    }

    let client = get_client(&state).await?;
    let mut snapshot = read_snapshot(&client).await?;

    if let Some(rid) = room_id {
        let room = resolve_room(&client, &rid)?;
        let user_id = client.user_id().ok_or("Not logged in")?.to_owned();
        let mut obj = snapshot
            .rooms
            .get(room.room_id().as_str())
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        apply_field(&mut obj, "media_previews", media_previews);
        apply_field(&mut obj, "invite_avatars", invite_avatars);
        let value = Value::Object(obj);
        let raw = Raw::new(&value)
            .map_err(|e| format!("Could not serialize media preview config: {e}"))?;
        let req = set_room_account_data::v3::Request::new_raw(
            user_id,
            room.room_id().to_owned(),
            RoomAccountDataEventType::from(MEDIA_PREVIEW_CONFIG_EVENT_TYPE),
            raw.cast_unchecked(),
        );
        client
            .send(req)
            .await
            .map_err(|e| format!("Could not save room media preview config: {}", fmt_error_chain(&e)))?;
        snapshot.rooms.insert(room.room_id().to_string(), value);
    } else {
        let mut obj = snapshot
            .global
            .as_ref()
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        apply_field(&mut obj, "media_previews", media_previews);
        apply_field(&mut obj, "invite_avatars", invite_avatars);
        let value = Value::Object(obj);
        let raw = Raw::new(&value)
            .map_err(|e| format!("Could not serialize media preview config: {e}"))?;
        client
            .account()
            .set_account_data_raw(
                GlobalAccountDataEventType::from(MEDIA_PREVIEW_CONFIG_EVENT_TYPE),
                raw.cast_unchecked(),
            )
            .await
            .map_err(|e| format!("Could not save media preview config: {}", fmt_error_chain(&e)))?;
        snapshot.global = Some(value);
    }

    let _ = app.emit("media-preview-config-changed", &snapshot);
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        auth::SavedSession,
        pax_auth::tests::{client_without_sync, Server, TestDir, USER},
        room_listing::tests::joined_room,
    };
    use serde_json::json;

    #[tokio::test]
    async fn reads_global_and_room_media_preview_config_synced_from_another_client() {
        const ROOM: &str = "!preview:example.org";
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
        let mut room_data = joined_room(&[(USER, "Alice")]);
        room_data["account_data"] = json!({
            "events": [{
                "type": "m.media_preview_config",
                "content": { "media_previews": "on" }
            }]
        });
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), "/_matrix/client/v3/sync".into()),
            (
                200,
                json!({
                    "next_batch": "s1",
                    "account_data": {
                        "events": [{
                            "type": "m.media_preview_config",
                            "content": { "media_previews": "private", "invite_avatars": "off" }
                        }]
                    },
                    "rooms": { "join": { ROOM: room_data } }
                }),
            ),
        );
        sdk.sync_once(Default::default()).await.unwrap();

        let snap = read_snapshot(&sdk).await.unwrap();
        assert_eq!(
            snap.global,
            Some(json!({ "media_previews": "private", "invite_avatars": "off" }))
        );
        assert_eq!(
            snap.rooms.get(ROOM),
            Some(&json!({ "media_previews": "on" }))
        );
    }
}
