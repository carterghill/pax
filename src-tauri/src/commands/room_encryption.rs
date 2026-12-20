use std::sync::Arc;

use matrix_sdk::{
    ruma::{
        api::{client::state::get_state_event_for_key::v3::Request, error::ErrorKind},
        events::StateEventType,
    },
    EncryptionState, Room, RoomState,
};
use tauri::{AppHandle, Emitter, State};

use super::{fmt_error_chain, get_client, resolve_room};
use crate::AppState;

/// The SDK only fetches unknown state. A cached plaintext room may have
/// changed since sync, so confirm absence before offering to enable or upload.
pub(super) async fn checked_encryption(room: &Room) -> Result<bool, String> {
    if matches!(room.encryption_state(), EncryptionState::NotEncrypted) {
        let request = Request::new(
            room.room_id().to_owned(),
            StateEventType::RoomEncryption,
            String::new(),
        );
        match room.client().send(request).await {
            Err(e) if matches!(e.client_api_error_kind(), Some(ErrorKind::NotFound)) => {}
            Ok(_) if room.encryption_state().is_encrypted() => return Ok(true),
            Ok(_) => return Err("Room encryption changed. Wait for sync and try again.".into()),
            Err(e) => {
                return Err(format!(
                    "Could not check room encryption: {}",
                    fmt_error_chain(&e)
                ))
            }
        }
    }
    let state = room
        .latest_encryption_state()
        .await
        .map_err(|e| format!("Could not check room encryption: {}", fmt_error_chain(&e)))?;
    match state {
        EncryptionState::NotEncrypted => Ok(false),
        state if state.is_encrypted() => Ok(true),
        _ => Err("Room encryption is unknown. Try again after syncing.".into()),
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomEncryption {
    enabled: bool,
    can_enable: bool,
}

async fn status(room: &Room) -> Result<RoomEncryption, String> {
    if room.is_space() || room.state() != RoomState::Joined {
        return Err("Encryption settings are only available in rooms you’ve joined.".into());
    }
    let enabled = checked_encryption(room).await?;
    let can_enable = !enabled
        && !room.is_tombstoned()
        && room
            .power_levels()
            .await
            .map_err(|e| fmt_error_chain(&e))?
            .user_can_send_state(room.own_user_id(), StateEventType::RoomEncryption);
    Ok(RoomEncryption {
        enabled,
        can_enable,
    })
}

#[tauri::command]
pub async fn get_room_encryption(
    state: State<'_, Arc<AppState>>,
    room_id: String,
) -> Result<RoomEncryption, String> {
    let client = get_client(&state).await?;
    status(&resolve_room(&client, &room_id)?).await
}

async fn enable(room: &Room) -> Result<(), String> {
    let current = status(room).await?;
    if current.enabled {
        return Ok(());
    }
    if !current.can_enable {
        return Err("You don’t have permission to enable encryption in this room.".into());
    }
    room.enable_encryption()
        .await
        .map_err(|e| format!("Could not enable encryption: {}", fmt_error_chain(&e)))?;
    // A successful PUT can precede sync. The SDK marks the state unknown
    // after a timeout, so verify before reporting success to the composer UI.
    if !checked_encryption(room).await? {
        return Err("Encryption is not confirmed yet. Check again after syncing.".into());
    }
    Ok(())
}

#[tauri::command]
pub async fn enable_room_encryption(
    state: State<'_, Arc<AppState>>,
    app: AppHandle,
    room_id: String,
) -> Result<(), String> {
    let client = get_client(&state).await?;
    enable(&resolve_room(&client, &room_id)?).await?;
    let _ = app.emit("rooms-changed", ());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        auth::SavedSession,
        pax_auth::tests::{client, Server, TestDir, USER},
    };
    use serde_json::{json, Value};

    const ID: &str = "!test:example.org";
    const EVENT: &str = "/_matrix/client/v3/rooms/!test:example.org/state/m.room.encryption/";
    const SYNC: &str = "/_matrix/client/v3/sync";

    async fn fixture(level: u8) -> (Server, TestDir, Room) {
        let server = Server::start().await;
        let dir = TestDir::new();
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), SYNC.into()),
            (200, json!({"next_batch":"s1", "rooms":{"join":{ID:{"state":{"events":[
                {"type":"m.room.create","sender":USER,"event_id":"$create","state_key":"","origin_server_ts":1,
                 "content":{"creator":"@owner:example.org","room_version":"10"}},
                {"type":"m.room.member","sender":USER,"event_id":"$me","state_key":USER,"origin_server_ts":2,
                 "content":{"membership":"join"}},
                {"type":"m.room.power_levels","sender":USER,"event_id":"$pl","state_key":"","origin_server_ts":3,
                 "content":{"users":{USER:level},"state_default":0,"events":{"m.room.encryption":75}}}
            ]}}}}})),
        );
        let sdk = client(
            &server.home,
            &dir.0,
            SavedSession {
                user_id: USER.into(),
                device_id: "ONE".into(),
                access_token: "token".into(),
                refresh_token: None,
            },
        )
        .await;
        (server, dir, resolve_room(&sdk, ID).unwrap())
    }

    fn writes(server: &Server) -> Vec<Value> {
        server
            .state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(method, path, _)| {
                method == "PUT" && path.trim_end_matches('/') == EVENT.trim_end_matches('/')
            })
            .map(|(_, _, body)| body.clone())
            .collect()
    }

    #[tokio::test]
    async fn requires_specific_permission_and_confirmed_plaintext() {
        let (server, _dir, room) = fixture(50).await;
        let current = status(&room).await.unwrap();
        assert!(!current.enabled && !current.can_enable);
        assert!(enable(&room).await.unwrap_err().contains("permission"));
        assert!(writes(&server).is_empty());

        let (server, _dir2, room) = fixture(75).await;
        assert!(status(&room).await.unwrap().can_enable);
        for response in [
            (
                403,
                json!({"errcode":"M_FORBIDDEN","error":"Cannot read state"}),
            ),
            (200, json!({"algorithm":"m.megolm.v1.aes-sha2"})),
        ] {
            server
                .state
                .lock()
                .unwrap()
                .route_overrides
                .insert(("GET".into(), EVENT.into()), response);
            assert!(enable(&room).await.is_err());
            assert!(writes(&server).is_empty());
        }
    }

    #[tokio::test]
    async fn enabling_waits_for_sync_and_is_idempotent() {
        let (server, _dir, room) = fixture(75).await;
        {
            let mut state = server.state.lock().unwrap();
            for path in [EVENT, EVENT.trim_end_matches('/')] {
                state.route_overrides.insert(
                    ("PUT".into(), path.into()),
                    (200, json!({"event_id":"$encrypted"})),
                );
            }
        }
        let sync = async {
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                while writes(&server).is_empty() {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            server.state.lock().unwrap().route_overrides.insert(
                ("GET".into(), SYNC.into()),
                (200, json!({"next_batch":"s2","rooms":{"join":{ID:{"timeline":{"events":[
                    {"type":"m.room.encryption","state_key":"","sender":USER,"event_id":"$encrypted",
                     "origin_server_ts":4,"content":{"algorithm":"m.megolm.v1.aes-sha2"}}
                ]}}}}})),
            );
            room.client().sync_once(Default::default()).await.unwrap();
        };
        let (result, ()) = tokio::join!(enable(&room), sync);
        result.unwrap();
        let current = status(&room).await.unwrap();
        assert!(current.enabled && !current.can_enable);
        enable(&room).await.unwrap();
        assert_eq!(
            writes(&server),
            vec![json!({"algorithm":"m.megolm.v1.aes-sha2"})]
        );
    }
}
