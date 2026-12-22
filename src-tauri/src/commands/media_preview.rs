//! Matrix v1.20 `m.media_preview_config` account data (MSC4278).
//!
//! Reads global and per-room `m.media_preview_config` from the local Matrix
//! state store (populated by sync) and writes updates back via Matrix account
//! data while preserving unknown fields.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use matrix_sdk::ruma::api::client::config::{get_room_account_data, set_room_account_data};
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::{GlobalAccountDataEventType, RoomAccountDataEventType};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

use super::{fmt_error_chain, get_client, pax_auth::atomic_write, resolve_room};
use crate::AppState;

pub(super) const MEDIA_PREVIEW_CONFIG_EVENT_TYPE: &str = "m.media_preview_config";

// Per-item choices belong to this installation, independent of the session
// directory, webview storage and the Matrix account data synced below.
type PreviewChoices = HashMap<String, bool>;
static CHOICE_WRITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn choices_path(base: &Path, user_id: &str) -> PathBuf {
    let account = Uuid::new_v5(&Uuid::NAMESPACE_URL, user_id.as_bytes());
    base.join(format!("media-preview-{account}.json"))
}

async fn account_choices_path(
    app: &AppHandle,
    state: &AppState,
    expected_user_id: &str,
) -> Result<PathBuf, String> {
    let client = get_client(state).await?;
    if client.user_id().map(|id| id.as_str()) != Some(expected_user_id) {
        return Err("The signed-in account changed.".into());
    }
    let base = app.path().app_data_dir().map_err(|e| e.to_string())?;
    Ok(choices_path(&base, expected_user_id))
}

fn read_choices(path: &Path) -> Result<PreviewChoices, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(PreviewChoices::new()),
        Err(e) => Err(e.to_string()),
    }
}

fn write_choice(path: &Path, key: String, visible: bool) -> Result<(), String> {
    // Only accept the opaque identifiers produced by previewChoiceKey.
    key.strip_prefix("pax_preview_v1:")
        .and_then(|id| Uuid::try_parse(id).ok())
        .ok_or("Invalid media preview key")?;
    let mut choices = read_choices(path)?;
    choices.insert(key, visible);
    let bytes = serde_json::to_vec(&choices).map_err(|e| e.to_string())?;
    atomic_write(path, &bytes).map_err(|_| "Could not save media preview choices.".into())
}

#[tauri::command]
pub async fn get_media_preview_choices(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    expected_user_id: String,
) -> Result<PreviewChoices, String> {
    let path = account_choices_path(&app, &state, &expected_user_id).await?;
    tokio::task::spawn_blocking(move || read_choices(&path))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn set_media_preview_choice(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    expected_user_id: String,
    key: String,
    visible: bool,
) -> Result<(), String> {
    let path = account_choices_path(&app, &state, &expected_user_id).await?;
    let _guard = CHOICE_WRITE.lock().await;
    tokio::task::spawn_blocking(move || write_choice(&path, key, visible))
        .await
        .map_err(|e| e.to_string())?
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MediaPreviewConfigSnapshot {
    pub global: Option<Value>,
    pub rooms: HashMap<String, Value>,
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
        // account_data_raw already returns the content, including any extension fields.
        .map(|raw| {
            raw.deserialize_as_unchecked::<Map<String, Value>>()
                .map(Value::Object)
                .map_err(|_| "Invalid global media preview config")
        })
        .transpose()?;

    let mut rooms = HashMap::new();
    let room_event_type = RoomAccountDataEventType::from(MEDIA_PREVIEW_CONFIG_EVENT_TYPE);
    for room in client.rooms() {
        if let Some(raw) = room
            .account_data(room_event_type.clone())
            .await
            .map_err(|e| fmt_error_chain(&e))?
        {
            let content = raw
                .get_field::<Map<String, Value>>("content")
                .ok()
                .flatten()
                .ok_or("Invalid room media preview config")?;
            rooms.insert(room.room_id().to_string(), Value::Object(content));
        }
    }

    Ok(MediaPreviewConfigSnapshot { global, rooms })
}

// A required, single-field patch keeps explicit null (inherit) distinct
// from an omitted field, including when deserialized by Tauri.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PreviewChange {
    MediaPreviews(Option<String>),
    InviteAvatars(Option<String>),
}

impl PreviewChange {
    fn field(self) -> Result<(&'static str, Option<String>), String> {
        let (key, value) = match self {
            Self::MediaPreviews(value) => ("media_previews", value),
            Self::InviteAvatars(value) => ("invite_avatars", value),
        };
        match value.as_deref() {
            None | Some("on" | "off") => Ok((key, value)),
            Some("private") if key == "media_previews" => Ok((key, value)),
            _ => Err(format!("Invalid {key} value.")),
        }
    }
}

async fn ready_client(state: &AppState, expected: &str) -> Result<Client, String> {
    let client = get_client(state).await?;
    if client.user_id().map(|id| id.as_str()) != Some(expected) {
        return Err("The signed-in account changed.".into());
    }
    // An empty store before the first sync cannot confirm the permissive defaults.
    if !state.sync_ready.load(std::sync::atomic::Ordering::Acquire) {
        return Err("Waiting for initial Matrix sync".into());
    }
    Ok(client)
}

#[tauri::command]
pub async fn get_media_preview_config(
    state: State<'_, Arc<AppState>>,
    expected_user_id: String,
) -> Result<MediaPreviewConfigSnapshot, String> {
    read_snapshot(&ready_client(&state, &expected_user_id).await?).await
}

// A PUT replaces the entire account data object. Read the latest server
// content inside the write lock so two quick saves work before /sync echoes.
static CONFIG_WRITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn save_config(
    client: &Client,
    room_id: Option<&str>,
    change: PreviewChange,
) -> Result<Map<String, Value>, String> {
    let (key, value) = change.field()?;
    let me = client.user_id().ok_or("Not logged in")?;
    let room = room_id.map(|id| resolve_room(client, id)).transpose()?;
    let kind = MEDIA_PREVIEW_CONFIG_EVENT_TYPE;
    let _guard = CONFIG_WRITE.lock().await;
    let current = if let Some(room) = &room {
        let request = get_room_account_data::v3::Request::new(
            me.to_owned(),
            room.room_id().to_owned(),
            kind.into(),
        );
        match client.send(request).await {
            Ok(response) => Some(response.account_data.into_json()),
            Err(e) if matches!(e.client_api_error_kind(), Some(ErrorKind::NotFound)) => None,
            Err(e) => return Err(fmt_error_chain(&e)),
        }
    } else {
        client
            .account()
            .fetch_account_data(kind.into())
            .await
            .map_err(|e| fmt_error_chain(&e))?
            .map(|raw| raw.into_json())
    };
    let mut content: Map<String, Value> = current
        .map(|raw| serde_json::from_str(raw.get()))
        .transpose()
        .map_err(|_| "Invalid media preview settings on the homeserver.")?
        .unwrap_or_default();
    match value {
        Some(value) => {
            content.insert(key.into(), Value::String(value));
        }
        None => {
            content.remove(key);
        }
    }
    let raw = Raw::new(&content).map_err(|e| e.to_string())?;
    if let Some(room) = room {
        let request = set_room_account_data::v3::Request::new_raw(
            me.to_owned(),
            room.room_id().to_owned(),
            kind.into(),
            raw.cast_unchecked(),
        );
        client.send(request).await.map_err(|e| fmt_error_chain(&e))?;
    } else {
        client
            .account()
            .set_account_data_raw(kind.into(), raw.cast_unchecked())
            .await
            .map_err(|e| fmt_error_chain(&e))?;
    }
    // Return only this scope. Other rooms may have pending sync updates.
    Ok(content)
}

#[tauri::command]
pub async fn set_media_preview_config(
    state: State<'_, Arc<AppState>>,
    expected_user_id: String,
    room_id: Option<String>,
    change: PreviewChange,
) -> Result<Map<String, Value>, String> {
    let client = ready_client(&state, &expected_user_id).await?;
    save_config(&client, room_id.as_deref(), change).await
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

    #[test]
    fn item_choices_survive_reopening_and_stay_local_to_the_account() {
        let dir = TestDir::new();
        let path = choices_path(&dir.0, USER);
        let first = format!("pax_preview_v1:{}", Uuid::new_v4());
        let second = format!("pax_preview_v1:{}", Uuid::new_v4());
        assert!(read_choices(&path).unwrap().is_empty());
        write_choice(&path, first.clone(), true).unwrap();
        write_choice(&path, second.clone(), true).unwrap();
        write_choice(&path, first.clone(), false).unwrap();
        assert_eq!(
            read_choices(&choices_path(&dir.0, USER)).unwrap(),
            HashMap::from([(first, false), (second, true)])
        );
        assert!(read_choices(&choices_path(&dir.0, "@other:example.org")).unwrap().is_empty());
        assert!(write_choice(&path, "https://example.org/image.png".into(), true).is_err());
    }

    #[test]
    fn patches_require_one_valid_field_and_allow_explicit_reset() {
        assert_eq!(
            serde_json::from_value::<PreviewChange>(json!({"mediaPreviews":null}))
                .unwrap().field().unwrap(),
            ("media_previews", None)
        );
        assert!(serde_json::from_value::<PreviewChange>(json!({})).is_err());
        assert!(serde_json::from_value::<PreviewChange>(json!({
            "mediaPreviews":"off", "inviteAvatars":"on"
        })).is_err());
        assert!(PreviewChange::InviteAvatars(Some("private".into())).field().is_err());
        assert!(PreviewChange::MediaPreviews(Some("unknown".into())).field().is_err());
    }

    const ROOM: &str = "!preview:example.org";

    async fn preview_client() -> (Server, TestDir, Client) {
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
                            "content": { "media_previews": "private", "invite_avatars": "off", "content": {} }
                        }]
                    },
                    "rooms": { "join": { ROOM: room_data } }
                }),
            ),
        );
        sdk.sync_once(Default::default()).await.unwrap();
        (server, dir, sdk)
    }

    #[tokio::test]
    async fn reads_global_and_room_media_preview_config_synced_from_another_client() {
        let (_server, _dir, sdk) = preview_client().await;
        let snap = read_snapshot(&sdk).await.unwrap();
        assert_eq!(
            snap.global,
            Some(json!({ "media_previews": "private", "invite_avatars": "off", "content": {} }))
        );
        assert_eq!(
            snap.rooms.get(ROOM),
            Some(&json!({ "media_previews": "on" }))
        );
    }

    #[tokio::test]
    async fn creates_missing_settings_and_reports_failed_writes() {
        let (server, _dir, sdk) = preview_client().await;
        let change = PreviewChange::MediaPreviews(Some("off".into()));
        let saved = save_config(&sdk, None, change).await.unwrap();
        assert_eq!(Value::Object(saved), json!({"media_previews":"off"}));
        let path = format!("/_matrix/client/v3/user/{USER}/account_data/m.media_preview_config");
        server.state.lock().unwrap().route_overrides.insert(
            ("PUT".into(), path),
            (403, json!({"errcode":"M_FORBIDDEN","error":"Denied"})),
        );
        let change = PreviewChange::InviteAvatars(Some("off".into()));
        assert!(save_config(&sdk, None, change).await.is_err());
        assert_eq!(
            server.state.lock().unwrap().account_data[MEDIA_PREVIEW_CONFIG_EVENT_TYPE],
            json!({"media_previews":"off"})
        );
    }

    #[tokio::test]
    async fn successive_saves_merge_with_latest_account_data_before_sync() {
        let (server, _dir, sdk) = preview_client().await;
        let kind = MEDIA_PREVIEW_CONFIG_EVENT_TYPE;
        server.state.lock().unwrap().account_data.insert(
            kind.into(),
            json!({"media_previews":"on", "org.example.future":true}),
        );
        let change = serde_json::from_value(json!({"inviteAvatars":"off"})).unwrap();
        let first = save_config(&sdk, None, change).await.unwrap();
        assert_eq!(first["media_previews"], "on");
        let change = serde_json::from_value(json!({"mediaPreviews":"private"})).unwrap();
        let second = save_config(&sdk, None, change).await.unwrap();
        let expected = json!({
            "media_previews":"private", "invite_avatars":"off", "org.example.future":true
        });
        assert_eq!(Value::Object(second), expected);
        assert_eq!(server.state.lock().unwrap().account_data[kind], expected);
    }

    #[tokio::test]
    async fn inherit_only_removes_room_media_and_a_failed_read_never_overwrites_settings() {
        let (server, _dir, sdk) = preview_client().await;
        let path = format!("/_matrix/client/v3/user/{USER}/rooms/{ROOM}/account_data/m.media_preview_config");
        let get = ("GET".to_owned(), path.clone());
        let reset = || PreviewChange::MediaPreviews(None);
        for (current, expected) in [
            (json!({"media_previews":"on", "invite_avatars":"off", "org.example.future":1}),
             json!({"invite_avatars":"off", "org.example.future":1})),
            (json!({"media_previews":"off"}), json!({})),
        ] {
            server.state.lock().unwrap().route_overrides.insert(get.clone(), (200, current));
            let saved = save_config(&sdk, Some(ROOM), reset()).await.unwrap();
            assert_eq!(Value::Object(saved), expected);
            assert!(server.state.lock().unwrap().requests.contains(&("PUT".into(), path.clone(), expected)));
        }
        {
            let mut state = server.state.lock().unwrap();
            state.requests.clear();
            state.route_overrides.insert(get, (403, json!({"errcode":"M_FORBIDDEN","error":"Denied"})));
        }
        assert!(save_config(&sdk, Some(ROOM), reset()).await.is_err());
        assert!(!server.state.lock().unwrap().requests.iter().any(|(method, p, _)| method == "PUT" && p == &path));
    }
}
