use std::{collections::{BTreeMap, BTreeSet, HashSet}, sync::Arc};

use matrix_sdk::{
    ruma::{
        events::{
            relation::{InReplyTo, Reply},
            room::{message::Relation, ImageInfo},
            sticker::StickerEventContent,
            MessageLikeEventType,
        },
        OwnedEventId, OwnedMxcUri, OwnedUserId, UInt,
    },
    Client, Room, RoomState,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, State};

use super::{direct_messages, fmt_error_chain, get_client, media_files, message_display::MessageThreadTarget, resolve_room};
use crate::AppState;

#[derive(Serialize)]
pub struct StickerPack {
    name: String,
    stickers: Vec<Sticker>,
}

#[derive(Serialize)]
struct Sticker {
    shortcode: String,
    body: String,
    url: OwnedMxcUri,
    info: ImageInfo,
}

// Read individual entries so one malformed image doesn't hide the entire pack.
// Some legacy clients also support overriding pack usage per image.
fn parse_pack(content: &Value, fallback: &str) -> Option<StickerPack> {
    let meta = &content["pack"];
    let name = meta["display_name"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or(fallback);
    let stickers: Vec<_> = content["images"].as_object()?.iter().filter_map(|(code, image)| {
        let usage = image["usage"].as_array().or_else(|| meta["usage"].as_array());
        if usage.is_some_and(|uses| !uses.is_empty() && !uses.iter().any(|u| u == "sticker")) {
            return None;
        }
        let url: OwnedMxcUri = image["url"].as_str()?.into();
        if !url.is_valid() { return None; }
        Some(Sticker {
            shortcode: code.clone(),
            body: image["body"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or(code).to_owned(),
            url,
            info: serde_json::from_value(image["info"].clone()).unwrap_or_default(),
        })
    }).collect();
    (!stickers.is_empty()).then(|| StickerPack { name: name.to_owned(), stickers })
}

async fn account_content(client: &Client, kind: &str) -> Result<Value, String> {
    let data = client.account().account_data_raw(kind.into()).await.map_err(|e| fmt_error_chain(&e))?;
    Ok(data.and_then(|raw| raw.deserialize_as().ok()).unwrap_or(Value::Null))
}

async fn room_packs(room: &Room, keys: Option<&BTreeSet<String>>, seen: &mut HashSet<(String, String)>, packs: &mut Vec<StickerPack>) -> Result<(), String> {
    let id = room.room_id().to_string();
    let name = room.name().unwrap_or_else(|| "Room stickers".into());
    for kind in ["m.room.image_pack", "im.ponies.room_emotes"] {
        for raw in room.get_state_events(kind.into()).await.map_err(|e| fmt_error_chain(&e))? {
            let Ok(event) = serde_json::to_value(raw) else { continue };
            let Some(key) = event["state_key"].as_str() else { continue };
            if keys.is_some_and(|set| !set.contains(key)) { continue; }
            if let Some(pack) = parse_pack(&event["content"], &name) {
                if seen.insert((id.clone(), key.to_owned())) {
                    packs.push(pack);
                }
            }
        }
    }
    Ok(())
}

async fn canonical_parent(room: &Room) -> Option<Room> {
    let parents = room.get_state_events("m.space.parent".into()).await.ok()?;
    let id = parents.into_iter().filter_map(|raw| {
        let event = serde_json::to_value(raw).ok()?;
        let content = &event["content"];
        if content["canonical"] != true || !content["via"].is_array() { return None; }
        matrix_sdk::ruma::RoomId::parse(event["state_key"].as_str()?).ok()
    }).min()?;
    room.client().get_room(&id).filter(|r| r.is_space() && r.state() == RoomState::Joined)
}

async fn load_packs(client: &Client, mut current: Option<Room>) -> Result<Vec<StickerPack>, String> {
    let mut packs = Vec::new();
    if let Some(pack) = parse_pack(&account_content(client, "im.ponies.user_emotes").await?, "My stickers") {
        packs.push(pack);
    }

    // Only explicitly enabled state keys are global, including the empty key.
    let mut enabled = BTreeMap::<String, BTreeSet<String>>::new();
    for kind in ["m.image_pack.rooms", "im.ponies.emote_rooms"] {
        if let Some(rooms) = account_content(client, kind).await?["rooms"].as_object() {
            for (id, value) in rooms {
                if let Some(keys) = value.as_object() {
                    enabled.entry(id.clone()).or_default().extend(keys.keys().cloned());
                }
            }
        }
    }
    let mut seen = HashSet::new();
    for (id, keys) in enabled {
        let Ok(room) = resolve_room(client, &id) else { continue };
        if room.state() == RoomState::Joined && !keys.is_empty() {
            room_packs(&room, Some(&keys), &mut seen, &mut packs).await?;
        }
    }
    let mut visited = HashSet::new();
    while let Some(room) = current {
        if visited.len() >= 10 || !visited.insert(room.room_id().to_owned()) { break; }
        room_packs(&room, None, &mut seen, &mut packs).await?;
        current = canonical_parent(&room).await;
    }
    Ok(packs)
}

#[tauri::command]
pub async fn get_sticker_packs(state: State<'_, Arc<AppState>>, room_id: Option<String>) -> Result<Vec<StickerPack>, String> {
    let client = get_client(&state).await?;
    let room = room_id.map(|id| resolve_room(&client, &id)).transpose()?;
    load_packs(&client, room).await
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum StickerSelection {
    Pack { body: String, url: OwnedMxcUri, info: ImageInfo },
    Upload { upload_id: String, body: String, mimetype: String, width: UInt, height: UInt },
}

fn relate(content: &mut StickerEventContent, thread: Option<MessageThreadTarget>, reply: Option<OwnedEventId>) {
    content.relates_to = match thread {
        Some(target) => Some(Relation::Thread(target.into_thread())),
        None => reply.map(|id| Relation::Reply(Reply::new(InReplyTo::new(id)))),
    };
}

#[tauri::command]
pub async fn send_sticker(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    room_id: Option<String>,
    expected_dm_peer_user_id: Option<OwnedUserId>,
    sticker: StickerSelection,
    thread: Option<MessageThreadTarget>,
    reply_to_event_id: Option<OwnedEventId>,
) -> Result<(String, String), String> {
    let client = get_client(&state).await?;
    let peer = expected_dm_peer_user_id.as_deref();
    let room = match room_id {
        Some(id) => resolve_room(&client, &id)?,
        None => direct_messages::first_message_room(&client, peer.ok_or("Missing recipient")?).await?,
    };
    if room.is_tombstoned() || room.state() != RoomState::Joined {
        return Err("You can no longer send stickers in this room.".into());
    }
    if !room.power_levels().await.map_err(|e| fmt_error_chain(&e))?
        .user_can_send_message(room.own_user_id(), MessageLikeEventType::Sticker) {
        return Err("You don't have permission to send stickers in this room.".into());
    }
    let mut content = match sticker {
        // Pack media already lives on Matrix. Local files go through the same
        // encryption checks and staged upload as other room attachments.
        StickerSelection::Pack { body, url, info } => {
            if !url.is_valid() { return Err("Invalid sticker URL.".into()); }
            StickerEventContent::new(body, info, url)
        }
        StickerSelection::Upload { upload_id, body, mimetype, width, height } => {
            if !matches!(mimetype.as_str(), "image/png" | "image/jpeg" | "image/webp" | "image/gif") {
                return Err("Choose a PNG, JPEG, WebP or GIF image.".into());
            }
            direct_messages::ensure_recipient(&room, peer).await?;
            let (uri, bytes, file) = media_files::upload_room_file_staged_impl(
                &app, &state, room.room_id().as_str(), &upload_id, "sticker", &mimetype,
            ).await?;
            let source = media_files::AttachmentMode::for_room(&room).await?.media_source(&uri, file)?;
            let mut info = ImageInfo::new();
            info.width = Some(width);
            info.height = Some(height);
            info.size = UInt::try_from(bytes).ok();
            info.mimetype = Some(mimetype);
            info.thumbnail_source = Some(source.clone());
            StickerEventContent::with_source(body, info, source.into())
        }
    };
    relate(&mut content, thread, reply_to_event_id);
    direct_messages::ensure_recipient(&room, peer).await?;
    let result = room.send(content).await.map_err(|e| format!("Failed to send sticker: {}", fmt_error_chain(&e)))?;
    Ok((room.room_id().to_string(), result.response.event_id.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        auth::SavedSession,
        pax_auth::tests::{client, Server, TestDir, USER},
        room_listing::tests::joined_room,
    };
    use matrix_sdk::ruma::owned_event_id;
    use serde_json::json;

    #[test]
    fn sticker_usage_and_invalid_images_are_filtered_individually() {
        let pack = parse_pack(&json!({
            "pack": {"usage": ["emoticon"]},
            "images": {
                "hidden": {"url":"mxc://example.org/hidden"},
                "remote": {"url":"https://example.org/bad.png", "usage":["sticker"]},
                "wave": {"url":"mxc://example.org/wave", "usage":["sticker"]}
            }
        }), "My stickers").unwrap();
        assert_eq!(pack.stickers.len(), 1);
        assert_eq!(pack.stickers[0].body, "wave");
        assert_eq!(pack.name, "My stickers");
    }

    #[tokio::test]
    async fn sticker_packs_sync_and_send_as_matrix_events() {
        let server = Server::start().await;
        let dir = TestDir::new();
        let mut room = joined_room(&[(USER, "Alice")]);
        let state = room["state"]["events"].as_array_mut().unwrap();
        for (index, kind, key) in [
            (0, "m.room.image_pack", ""),
            (1, "im.ponies.room_emotes", ""),
            (2, "im.ponies.room_emotes", "local"),
        ] {
            state.push(json!({
                "type": kind, "state_key": key, "event_id": format!("$pack{index}"),
                "sender": USER, "origin_server_ts": 5,
                "content": {
                    "pack": {"display_name": format!("Cats {index}")},
                    "images": {"cat": {
                        "url": "mxc://example.org/cat", "body": "A happy cat",
                        "info": {"w": 96, "h": 72, "mimetype": "image/png"}
                    }}
                }
            }));
        }
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), "/_matrix/client/v3/sync".into()),
            (200, json!({
                "next_batch": "pack-sync", "rooms": {"join": {"!test:example.org": room}},
                "account_data": {"events": [
                    {"type":"m.image_pack.rooms", "content":{"rooms":{"!test:example.org":{"":{}}}}},
                    {"type":"im.ponies.user_emotes", "content":{"images":{"wave":{"url":"mxc://example.org/wave"}}}}
                ]}
            })),
        );
        let sdk = client(&server.home, &dir.0, SavedSession {
            user_id: USER.into(), device_id: "ONE".into(),
            access_token: "one".into(), refresh_token: None,
        }).await;
        let room = resolve_room(&sdk, "!test:example.org").unwrap();
        let global = load_packs(&sdk, None).await.unwrap();
        assert_eq!(global.len(), 2);
        assert_eq!(global[0].stickers[0].body, "wave");
        assert_eq!(global[1].name, "Cats 0");
        let packs = load_packs(&sdk, Some(room.clone())).await.unwrap();
        assert_eq!(packs.len(), 3);
        assert_eq!(packs[2].name, "Cats 2");

        let mut selection = serde_json::to_value(&packs[1].stickers[0]).unwrap();
        selection["kind"] = "pack".into();
        let StickerSelection::Pack { body, url, info } = serde_json::from_value(selection).unwrap() else {
            panic!("expected pack sticker");
        };
        let mut content = StickerEventContent::new(body, info, url);
        relate(&mut content, None, Some(owned_event_id!("$parent")));
        assert_eq!(serde_json::to_value(&content).unwrap()["m.relates_to"]["m.in_reply_to"]["event_id"], "$parent");
        relate(&mut content, Some(MessageThreadTarget {
            root_event_id: owned_event_id!("$root"),
            latest_event_id: Some(owned_event_id!("$latest")),
        }), None);
        room.send(content).await.unwrap();
        let state = server.state.lock().unwrap();
        let (_, _, body) = state.requests.iter().find(|(_, path, _)| path.contains("/send/m.sticker/")).unwrap();
        assert_eq!(body["body"], "A happy cat");
        assert_eq!(body["url"], "mxc://example.org/cat");
        assert_eq!(body["info"]["w"], 96);
        assert_eq!(body["m.relates_to"]["event_id"], "$root");
        assert_eq!(body["m.relates_to"]["m.in_reply_to"]["event_id"], "$latest");
    }
}
