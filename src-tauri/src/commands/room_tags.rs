//! Per-user room tagging via the Matrix spec `m.tag` room-account-data event
//! ("Room Tagging", https://spec.matrix.org/latest/client-server-api/#room-tagging).
//!
//! Pax currently only uses the spec-defined `m.favourite` tag (favourited /
//! "starred" rooms).  Tags are private per-user account data synced by the
//! homeserver, so a room favourited here also shows as favourited in other
//! spec-compliant clients (Element, Cinny).
//!
//! Writes go through matrix-sdk's `Room::set_is_favourite`, which issues the
//! `PUT`/`DELETE /user/{userId}/rooms/{roomId}/tags/m.favourite` endpoints and
//! also drops `m.lowpriority` when adding the favourite (per spec, favourites
//! take precedence).  The local store only learns about the change once the
//! tag event arrives on the next `/sync`, so `get_room_favorite` may lag a
//! freshly written value by one sync iteration.

use std::sync::Arc;

use tauri::State;

use crate::AppState;

use super::{fmt_error_chain, get_client, resolve_room};

/// Whether the room currently carries the `m.favourite` tag.  Read from the
/// SDK's store cache (synchronous); updated by the sync loop.
#[tauri::command]
pub(crate) async fn get_room_favorite(
    state: State<'_, Arc<AppState>>,
    room_id: String,
) -> Result<bool, String> {
    let client = get_client(&state).await?;
    let room = resolve_room(&client, &room_id)?;
    Ok(room.is_favourite())
}

/// Add or remove the `m.favourite` tag on the room.
#[tauri::command]
pub(crate) async fn set_room_favorite(
    state: State<'_, Arc<AppState>>,
    room_id: String,
    favorite: bool,
) -> Result<(), String> {
    let client = get_client(&state).await?;
    let room = resolve_room(&client, &room_id)?;
    room.set_is_favourite(favorite, None)
        .await
        .map_err(|e| fmt_error_chain(&e))
}