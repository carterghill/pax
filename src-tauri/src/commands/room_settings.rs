use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::ruma::events::StateEventType;
use tauri::State;

use crate::types::{SpaceChildInfo, SpaceInfo};
use crate::AppState;

use super::room_discovery::discover_client_base_urls;
use super::room_listing::{direct_chat_display_name, direct_chat_summary};
use super::{fmt_error_chain, get_authed_client};

/// Convert an MXC URI to an unauthenticated thumbnail URL.
fn mxc_to_thumbnail_url(base_url: &str, mxc: &str, width: u32, height: u32) -> Option<String> {
    let stripped = mxc.strip_prefix("mxc://")?;
    let (server, media_id) = stripped.split_once('/')?;
    Some(format!(
        "{}/_matrix/media/v3/thumbnail/{}/{}?width={}&height={}&method=crop",
        base_url.trim_end_matches('/'),
        server,
        media_id,
        width,
        height,
    ))
}

pub(super) async fn mxc_to_discovered_thumbnail_url(
    http_client: &reqwest::Client,
    discovery_cache: &mut std::collections::HashMap<String, String>,
    mxc: &str,
    width: u32,
    height: u32,
) -> Option<String> {
    let stripped = mxc.strip_prefix("mxc://")?;
    let (server, _) = stripped.split_once('/')?;

    let base_url = if let Some(base_url) = discovery_cache.get(server) {
        base_url.clone()
    } else {
        let discovered = discover_client_base_urls(http_client, server)
            .await
            .into_iter()
            .next()
            .unwrap_or_else(|| format!("https://{server}"));
        discovery_cache.insert(server.to_string(), discovered.clone());
        discovered
    };

    mxc_to_thumbnail_url(&base_url, mxc, width, height)
}

#[tauri::command]
pub async fn get_space_info(
    state: State<'_, Arc<AppState>>,
    space_id: String,
) -> Result<SpaceInfo, String> {
    let ac = get_authed_client(&state).await?;
    let parsed =
        matrix_sdk::ruma::RoomId::parse(&space_id).map_err(|e| format!("Invalid room ID: {e}"))?;

    let space = ac.client.get_room(&parsed).ok_or("Space not found")?;

    let avatars = state.avatars.clone();
    let space_avatar = avatars.cached(space.avatar_url().as_deref()).await;

    let space_name = space.name().unwrap_or_else(|| "Unnamed".to_string());
    let space_topic = space.topic();

    // Call the room hierarchy API to discover child rooms (including ones not yet joined)
    let url = format!(
        "{}/_matrix/client/v1/rooms/{}/hierarchy?limit=50",
        ac.homeserver, space_id,
    );

    let resp = state
        .http_client
        .get(&url)
        .timeout(Duration::from_secs(15))
        .bearer_auth(&ac.access_token)
        .send()
        .await
        .map_err(|e| format!("Hierarchy request failed: {}", fmt_error_chain(&e)))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("Hierarchy API error ({}): {}", status, text));
    }

    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse hierarchy response: {e}"))?;

    let mut children = Vec::new();
    let mut media_base_url_cache = std::collections::HashMap::new();
    let mut upgrade_hints = HashMap::new();

    if let Some(rooms) = body["rooms"].as_array() {
        let mut room_index_by_id: HashMap<String, usize> = HashMap::new();
        for (idx, room_data) in rooms.iter().enumerate() {
            if let Some(room_id) = room_data["room_id"].as_str() {
                room_index_by_id.insert(room_id.to_string(), idx);
            }
        }

        let mut direct_child_ids: Vec<String> = Vec::new();
        let mut routes = HashMap::new();
        if let Some(root) = rooms
            .iter()
            .find(|room_data| room_data["room_id"].as_str() == Some(space_id.as_str()))
        {
            if let Some(children_state) = root["children_state"].as_array() {
                let mut seen = HashSet::new();
                for event in children_state {
                    if event["type"].as_str() != Some("m.space.child") {
                        continue;
                    }
                    let Some(child_id) = event["state_key"].as_str() else {
                        continue;
                    };
                    let via: Vec<_> = event["content"]["via"].as_array().into_iter().flatten()
                        .filter_map(|entry| entry.as_str().map(str::to_owned)).collect();
                    if via.is_empty() || !seen.insert(child_id.to_string()) {
                        continue;
                    }
                    routes.insert(child_id, via);
                    if let Some(old_id) = event["content"][super::room_upgrades::SPACE_PREDECESSOR].as_str() {
                        upgrade_hints.insert(old_id.to_owned(), child_id.to_owned());
                    }
                    direct_child_ids.push(child_id.to_string());
                }
            }
        }

        // Some homeservers omit `children_state` for inaccessible roots. Fall
        // back to the old behaviour instead of showing an empty space, but keep
        // the normal path direct-child only so nested rooms don't flash under
        // the parent while sub-space fetches catch up.
        if direct_child_ids.is_empty() {
            for room_data in rooms {
                let Some(child_id) = room_data["room_id"].as_str() else {
                    continue;
                };
                if child_id != space_id {
                    direct_child_ids.push(child_id.to_string());
                }
            }
        }

        for child_id in direct_child_ids {
            let Some(idx) = room_index_by_id.get(&child_id).copied() else {
                continue;
            };
            let room_data = &rooms[idx];

            let mut name = room_data["name"].as_str().unwrap_or("Unnamed").to_string();
            let topic = room_data["topic"]
                .as_str()
                .filter(|t| !t.is_empty())
                .map(|t| t.to_string());
            let join_rule = room_data["join_rule"].as_str().map(|s| s.to_string());
            let room_type = room_data["room_type"].as_str().map(|s| s.to_string());
            let num_joined_members = room_data["num_joined_members"].as_u64().unwrap_or(0);

            // Determine this user's membership in the child room
            let membership = if let Ok(rid) = matrix_sdk::ruma::RoomId::parse(&child_id) {
                if let Some(r) = ac.client.get_room(&rid) {
                    match r.state() {
                        matrix_sdk::RoomState::Joined => "joined",
                        matrix_sdk::RoomState::Invited => "invited",
                        _ => "none",
                    }
                } else {
                    "none"
                }
            } else {
                "none"
            }
            .to_string();

            // Invite avatars are fetched by the UI only after checking account data.
            let mut avatar_url = if matches!(membership.as_str(), "joined" | "invited") {
                if let Ok(rid) = matrix_sdk::ruma::RoomId::parse(&child_id) {
                    if let Some(r) = ac.client.get_room(&rid) {
                        avatars.cached(r.avatar_url().as_deref()).await
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                match room_data["avatar_url"].as_str() {
                    Some(mxc) => {
                        mxc_to_discovered_thumbnail_url(
                            &state.http_client,
                            &mut media_base_url_cache,
                            mxc,
                            64,
                            64,
                        )
                        .await
                    }
                    None => None,
                }
            };

            let mut is_direct = false;
            let mut dm_peer_user_id: Option<String> = None;
            let mut dm_peer_presence: Option<String> = None;
            let mut dm_peer_status_msg: Option<String> = None;

            if matches!(membership.as_str(), "joined" | "invited") {
                if let Ok(rid) = matrix_sdk::ruma::RoomId::parse(&child_id) {
                    if let Some(r) = ac.client.get_room(&rid) {
                        let (direct, peer) = direct_chat_summary(&r, &avatars, &state.presence).await;
                        is_direct = direct;
                        if let Some((dname, dav, pid, pres, smsg)) = peer {
                            name = dname;
                            avatar_url = dav;
                            dm_peer_user_id = Some(pid);
                            dm_peer_presence = Some(pres);
                            dm_peer_status_msg = smsg;
                        } else if is_direct && room_data["name"].as_str().is_none_or(|name| name.trim().is_empty()) {
                            name = direct_chat_display_name(&r).await.unwrap_or(name);
                        }
                    }
                }
            }

            children.push(SpaceChildInfo {
                via_servers: routes.remove(child_id.as_str()).unwrap_or_default(),
                id: child_id,
                name,
                topic,
                avatar_url,
                membership,
                join_rule,
                upgrade_join_from: None,
                room_type,
                num_joined_members,
                is_direct,
                dm_peer_user_id,
                dm_peer_presence,
                dm_peer_status_msg,
            });
        }
    }

    if !children.is_empty() {
        let (verified, _) = super::room_upgrades::joined_upgrade_links(&ac.client).await;
        upgrade_hints.extend(verified);
        children = collapse_upgraded_children(children, &upgrade_hints);
    }
    Ok(SpaceInfo {
        name: space_name,
        topic: space_topic,
        avatar_url: space_avatar,
        children,
    })
}

fn collapse_upgraded_children(
    mut children: Vec<SpaceChildInfo>,
    replacements: &HashMap<String, String>,
) -> Vec<SpaceChildInfo> {
    let indices: HashMap<_, _> = children.iter().enumerate()
        .filter(|(_, child)| child.room_type.as_deref() != Some("m.space"))
        .map(|(index, child)| (child.id.clone(), index)).collect();
    let mut hidden = HashSet::new();
    for old in 0..children.len() {
        if !indices.contains_key(&children[old].id) {
            continue;
        }
        let mut latest = old;
        let mut seen = HashSet::from([old]);
        while let Some(&next) = replacements.get(&children[latest].id).and_then(|id| indices.get(id)) {
            if !seen.insert(next) {
                latest = old;
                break;
            }
            latest = next;
        }
        if latest == old {
            continue;
        }
        if children[latest].membership != "joined" && children[old].membership == "joined" {
            // Keep the usable room visible while a replacement join is pending.
            hidden.insert(latest);
            continue;
        }
        if children[latest].membership == "none"
            && (children[old].membership == "invited"
                || matches!(children[old].join_rule.as_deref(), Some("public" | "restricted" | "knock_restricted")))
        {
            children[latest].upgrade_join_from = Some(children[old].id.clone());
        }
        hidden.insert(old);
    }
    children.into_iter().enumerate().filter_map(|(index, child)| (!hidden.contains(&index)).then_some(child)).collect()
}

#[tauri::command]
pub async fn get_history_visibility(
    state: State<'_, Arc<AppState>>,
    room_id: String,
) -> Result<String, String> {
    let ac = get_authed_client(&state).await?;
    // Validate the room exists
    let _ = super::resolve_room(&ac.client, &room_id)?;

    let state_url = format!(
        "{}/_matrix/client/v3/rooms/{}/state/m.room.history_visibility/",
        ac.homeserver,
        urlencoding::encode(&room_id),
    );

    let resp = state
        .http_client
        .get(&state_url)
        .timeout(Duration::from_secs(15))
        .bearer_auth(&ac.access_token)
        .send()
        .await
        .map_err(|e| {
            format!(
                "Failed to get history visibility: {}",
                super::fmt_error_chain(&e)
            )
        })?;

    if !resp.status().is_success() {
        // If the event doesn't exist yet, the spec default is "shared"
        return Ok("shared".to_string());
    }

    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse history visibility response: {e}"))?;

    Ok(body
        .get("history_visibility")
        .and_then(|v| v.as_str())
        .unwrap_or("shared")
        .to_string())
}

#[tauri::command]
pub async fn set_history_visibility(
    state: State<'_, Arc<AppState>>,
    room_id: String,
    visibility: String,
) -> Result<(), String> {
    let valid = ["joined", "shared", "invited", "world_readable"];
    if !valid.contains(&visibility.as_str()) {
        return Err(format!(
            "Invalid history_visibility '{}'. Must be one of: {}",
            visibility,
            valid.join(", ")
        ));
    }

    let ac = get_authed_client(&state).await?;
    // Validate the room exists
    let _ = super::resolve_room(&ac.client, &room_id)?;

    let content = serde_json::json!({
        "history_visibility": visibility,
    });

    let state_url = format!(
        "{}/_matrix/client/v3/rooms/{}/state/m.room.history_visibility/",
        ac.homeserver,
        urlencoding::encode(&room_id),
    );

    let resp = state
        .http_client
        .put(&state_url)
        .timeout(Duration::from_secs(15))
        .bearer_auth(&ac.access_token)
        .json(&content)
        .send()
        .await
        .map_err(|e| {
            format!(
                "Failed to send history visibility event: {}",
                super::fmt_error_chain(&e)
            )
        })?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!(
            "Failed to set history visibility ({}): {}",
            status, body
        ));
    }

    log::info!(
        "set_history_visibility: room={} visibility={}",
        room_id,
        visibility
    );
    Ok(())
}

// ─── Space settings (edit existing space; excludes m.federate — immutable after creation) ───

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceSettingsSnapshot {
    pub room_id: String,
    pub name: String,
    pub topic: String,
    pub avatar_url: Option<String>,
    pub join_rule: String,
    pub history_visibility: String,
    pub guest_access: String,
    pub listed_in_directory: bool,
    pub room_alias_local: Option<String>,
    pub homeserver_name: String,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceSettingsPermissions {
    pub name: bool,
    pub topic: bool,
    pub avatar: bool,
    pub join_rules: bool,
    pub history_visibility: bool,
    pub guest_access: bool,
    pub directory_listing: bool,
    pub room_alias: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceSettingsData {
    pub snapshot: SpaceSettingsSnapshot,
    pub permissions: SpaceSettingsPermissions,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplySpaceSettingsPatch {
    pub name: Option<String>,
    pub topic: Option<String>,
    pub avatar_data: Option<String>,
    pub avatar_mime: Option<String>,
    #[serde(default)]
    pub remove_avatar: bool,
    pub listed_in_directory: Option<bool>,
    pub join_rule: Option<String>,
    pub room_alias_local: Option<String>,
    pub history_visibility: Option<String>,
    pub guest_access: Option<String>,
}

fn local_server_name(client: &matrix_sdk::Client) -> Result<String, String> {
    client
        .user_id()
        .map(|id| id.server_name().as_str().to_string())
        .ok_or_else(|| "Not logged in".to_string())
}

fn alias_local_part(canonical_alias: &str) -> Option<String> {
    let s = canonical_alias.strip_prefix('#')?;
    s.split_once(':').map(|(local, _)| local.to_string())
}

/// Create a local room alias on the user's own homeserver and publish it as
/// `m.room.canonical_alias`. On a 409 directory conflict, verify the existing
/// alias actually resolves to `room_id` before publishing it.
async fn publish_local_canonical_alias(
    http: &reqwest::Client,
    ac: &super::AuthedClient,
    room_id: &str,
    local: &str,
) -> Result<(), String> {
    let server = local_server_name(&ac.client)?;
    let alias = format!("#{local}:{server}");
    let encoded_alias = urlencoding::encode(&alias);
    let alias_url = format!(
        "{}/_matrix/client/v3/directory/room/{}",
        ac.homeserver.trim_end_matches('/'),
        encoded_alias
    );
    let alias_resp = http
        .put(&alias_url)
        .timeout(Duration::from_secs(15))
        .bearer_auth(&ac.access_token)
        .json(&serde_json::json!({ "room_id": room_id }))
        .send()
        .await
        .map_err(|e| format!("Alias PUT failed: {}", fmt_error_chain(&e)))?;
    let alias_status = alias_resp.status();
    if alias_status.as_u16() == 409 {
        let lookup = http
            .get(&alias_url)
            .timeout(Duration::from_secs(15))
            .bearer_auth(&ac.access_token)
            .send()
            .await
            .map_err(|e| format!("Could not verify existing alias: {}", fmt_error_chain(&e)))?;
        if !lookup.status().is_success() {
            return Err("That room address is already in use.".to_string());
        }
        let body: serde_json::Value = lookup
            .json()
            .await
            .map_err(|_| "Could not verify existing alias.".to_string())?;
        if body.get("room_id").and_then(|v| v.as_str()) != Some(room_id) {
            return Err("That room address already belongs to another room.".to_string());
        }
    } else if !alias_status.is_success() {
        let t = alias_resp.text().await.unwrap_or_default();
        return Err(format!("Failed to create alias ({alias_status}): {t}"));
    }

    http_put_room_state(
        http,
        &ac.homeserver,
        &ac.access_token,
        room_id,
        "m.room.canonical_alias/",
        &serde_json::json!({ "alias": alias }),
    )
    .await
}

pub(super) async fn http_get_room_state(
    http_client: &reqwest::Client,
    homeserver: &str,
    access_token: &str,
    room_id: &str,
    event_path: &str,
) -> Result<Option<serde_json::Value>, String> {
    let state_url = format!(
        "{}/_matrix/client/v3/rooms/{}/state/{}",
        homeserver.trim_end_matches('/'),
        urlencoding::encode(room_id),
        event_path
    );
    let resp = http_client
        .get(&state_url)
        .timeout(Duration::from_secs(15))
        .bearer_auth(access_token.to_string())
        .send()
        .await
        .map_err(|e| format!("State GET failed: {}", fmt_error_chain(&e)))?;
    if resp.status().as_u16() == 404 {
        return Ok(None);
    }
    if !resp.status().is_success() {
        let status = resp.status();
        let t = resp.text().await.unwrap_or_default();
        return Err(format!("State GET error ({}): {}", status, t));
    }
    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("State GET parse: {e}"))?;
    Ok(Some(body))
}

async fn http_put_room_state(
    http_client: &reqwest::Client,
    homeserver: &str,
    access_token: &str,
    room_id: &str,
    event_path: &str,
    body: &serde_json::Value,
) -> Result<(), String> {
    let state_url = format!(
        "{}/_matrix/client/v3/rooms/{}/state/{}",
        homeserver.trim_end_matches('/'),
        urlencoding::encode(room_id),
        event_path
    );
    let resp = http_client
        .put(&state_url)
        .timeout(Duration::from_secs(30))
        .bearer_auth(access_token.to_string())
        .json(body)
        .send()
        .await
        .map_err(|e| format!("State PUT failed: {}", fmt_error_chain(&e)))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let t = resp.text().await.unwrap_or_default();
        return Err(format!("State PUT error ({}): {}", status, t));
    }
    Ok(())
}

/// Normal chat room `creation_content`: federation flag plus optional custom `type` (e.g. voice).
pub(super) fn build_chat_room_creation_content(
    room_type: Option<&str>,
    federate: bool,
) -> serde_json::Value {
    let mut cc = serde_json::json!({
        "m.federate": federate,
    });
    if let Some(rt) = room_type {
        if !rt.is_empty() {
            cc["type"] = serde_json::json!(rt);
        }
    }
    cc
}

// ─── Room general settings ───

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomGeneralSettingsSnapshot {
    pub room_id: String,
    pub name: String,
    pub topic: String,
    pub homeserver_name: String,
    /// From `m.room.create` (`m.federate`); defaults to true if absent.
    pub federate: bool,
    pub join_rule: String,
    pub room_alias_local: Option<String>,
    /// Full canonical alias when set (e.g. `#name:server`), for display/copy.
    pub canonical_alias: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomGeneralSettingsPermissions {
    pub name: bool,
    pub topic: bool,
    pub room_alias: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomGeneralSettingsData {
    pub snapshot: RoomGeneralSettingsSnapshot,
    pub permissions: RoomGeneralSettingsPermissions,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyRoomGeneralSettingsPatch {
    pub name: Option<String>,
    pub topic: Option<String>,
    pub room_alias_local: Option<String>,
}

/// Room details and the current user's per-field edit permissions.
#[tauri::command]
pub async fn get_room_general_settings(
    state: State<'_, Arc<AppState>>,
    room_id: String,
) -> Result<RoomGeneralSettingsData, String> {
    let ac = get_authed_client(&state).await?;
    let parsed =
        matrix_sdk::ruma::RoomId::parse(&room_id).map_err(|e| format!("Invalid room ID: {e}"))?;
    let room = ac.client.get_room(&parsed).ok_or("Room not found")?;
    let member = room
        .get_member_no_sync(room.own_user_id())
        .await
        .map_err(|e| e.to_string())?;
    let can_edit = |event_type| {
        member
            .as_ref()
            .is_some_and(|m| m.can_send_state(event_type))
    };
    let perms = RoomGeneralSettingsPermissions {
        name: can_edit(StateEventType::RoomName),
        topic: can_edit(StateEventType::RoomTopic),
        room_alias: can_edit(StateEventType::RoomCanonicalAlias),
    };

    let get_state = |path| {
        http_get_room_state(
            &state.http_client,
            &ac.homeserver,
            &ac.access_token,
            &room_id,
            path,
        )
    };
    let (name_body, topic_body, create_body, join_body, canon_body) = tokio::try_join!(
        get_state("m.room.name/"),
        get_state("m.room.topic/"),
        get_state("m.room.create/"),
        get_state("m.room.join_rules/"),
        get_state("m.room.canonical_alias/"),
    )?;
    let federate = create_body
        .as_ref()
        .and_then(|b| b.get("m.federate"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let join_rule = join_body
        .as_ref()
        .and_then(|b| b.get("join_rule"))
        .and_then(|v| v.as_str())
        .unwrap_or("invite")
        .to_string();

    let canonical_alias = canon_body
        .as_ref()
        .and_then(|b| b.get("alias"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let room_alias_local = canonical_alias.as_deref().and_then(|a| alias_local_part(a));

    let homeserver_name = local_server_name(&ac.client)?;

    Ok(RoomGeneralSettingsData {
        snapshot: RoomGeneralSettingsSnapshot {
            room_id,
            name: name_body
                .and_then(|body| body["name"].as_str().map(str::to_owned))
                .unwrap_or_default(),
            topic: topic_body
                .and_then(|body| body["topic"].as_str().map(str::to_owned))
                .unwrap_or_default(),
            homeserver_name,
            federate,
            join_rule,
            room_alias_local,
            canonical_alias,
        },
        permissions: perms,
    })
}

#[tauri::command]
pub async fn apply_room_general_settings(
    state: State<'_, Arc<AppState>>,
    room_id: String,
    patch: ApplyRoomGeneralSettingsPatch,
) -> Result<(), String> {
    let ac = get_authed_client(&state).await?;
    let parsed =
        matrix_sdk::ruma::RoomId::parse(&room_id).map_err(|e| format!("Invalid room ID: {e}"))?;
    let room = ac.client.get_room(&parsed).ok_or("Room not found")?;

    if let Some(name) = patch.name.as_deref() {
        let name = name.trim();
        if name.is_empty() {
            return Err("Room name cannot be empty.".into());
        }
        room.set_name(name.to_owned())
            .await
            .map_err(|e| format!("Could not save the room name: {e}"))?;
    }
    if let Some(topic) = patch.topic.as_deref() {
        room.set_room_topic(topic)
            .await
            .map_err(|e| format!("Could not save the room description: {e}"))?;
    }

    let http = &state.http_client;

    if let Some(local_raw) = &patch.room_alias_local {
        let local = local_raw.trim();
        if !local.is_empty() {
            publish_local_canonical_alias(http, &ac, &room_id, local).await?;
        }
    }

    Ok(())
}

/// Full `m.room.power_levels` content plus whether the current user may edit it.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomPowerLevelsSettings {
    pub content: serde_json::Value,
    pub can_edit: bool,
    pub user_power_level: Option<i64>,
    /// True when `m.room.create` has `type: "m.space"`.
    pub is_space: bool,
}

// Room version 12 gives creators infinite power independently of the users map.
fn editing_power(
    room: &matrix_sdk::Room,
    content: &serde_json::Value,
) -> Result<(bool, Option<i64>), String> {
    use matrix_sdk::ruma::events::room::power_levels::{
        RoomPowerLevels, RoomPowerLevelsEventContent, UserPowerLevel,
    };
    let content: RoomPowerLevelsEventContent =
        serde_json::from_value(content.clone()).map_err(|e| e.to_string())?;
    let levels = RoomPowerLevels::new(
        content.into(),
        &room
            .clone_info()
            .room_version_rules_or_default()
            .authorization,
        room.creators()
            .ok_or("Room creator information is unavailable.")?,
    );
    let me = room.own_user_id();
    let value = match levels.for_user(me) {
        UserPowerLevel::Infinite => None,
        UserPowerLevel::Int(level) => Some(level.into()),
        _ => return Err("Unrecognized room power level.".into()),
    };
    Ok((
        levels.user_can_send_state(me, StateEventType::RoomPowerLevels),
        value,
    ))
}

#[tauri::command]
pub async fn get_room_power_levels_settings(
    state: State<'_, Arc<AppState>>,
    room_id: String,
) -> Result<RoomPowerLevelsSettings, String> {
    let ac = get_authed_client(&state).await?;
    let parsed =
        matrix_sdk::ruma::RoomId::parse(&room_id).map_err(|e| format!("Invalid room ID: {e}"))?;
    let room = ac.client.get_room(&parsed).ok_or("Room not found")?;

    let create_body = http_get_room_state(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &room_id,
        "m.room.create/",
    )
    .await?;
    let is_space = create_body
        .as_ref()
        .and_then(|b| b.get("type"))
        .and_then(|v| v.as_str())
        == Some("m.space");

    let pl_body = http_get_room_state(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &room_id,
        "m.room.power_levels/",
    )
    .await?
    .ok_or("This room has no power levels state (unexpected).")?;

    let (can_edit, user_power_level) = editing_power(&room, &pl_body)?;

    Ok(RoomPowerLevelsSettings {
        content: pl_body,
        can_edit,
        user_power_level,
        is_space,
    })
}

#[tauri::command]
pub async fn set_room_power_levels(
    state: State<'_, Arc<AppState>>,
    room_id: String,
    content: serde_json::Value,
) -> Result<(), String> {
    let ac = get_authed_client(&state).await?;
    let parsed =
        matrix_sdk::ruma::RoomId::parse(&room_id).map_err(|e| format!("Invalid room ID: {e}"))?;
    let room = ac.client.get_room(&parsed).ok_or("Room not found")?;

    let pl_body = http_get_room_state(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &room_id,
        "m.room.power_levels/",
    )
    .await?
    .ok_or("Power levels not found")?;

    if !editing_power(&room, &pl_body)?.0 {
        return Err("You don't have permission to change power levels.".to_string());
    }

    if !content.is_object() {
        return Err("Power levels must be a JSON object.".to_string());
    }

    http_put_room_state(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &room_id,
        "m.room.power_levels/",
        &content,
    )
    .await
}

/// Snapshot and per-field edit permissions for a space room (from `m.room.power_levels`).
#[tauri::command]
pub async fn get_space_settings(
    state: State<'_, Arc<AppState>>,
    space_id: String,
) -> Result<SpaceSettingsData, String> {
    let avatar_request = state.avatars.session();
    let ac = get_authed_client(&state).await?;
    let parsed =
        matrix_sdk::ruma::RoomId::parse(&space_id).map_err(|e| format!("Invalid room ID: {e}"))?;
    let room = ac.client.get_room(&parsed).ok_or("Space not found")?;

    let _ = ac.client.user_id().ok_or("No user ID")?;

    let parsed_space = matrix_sdk::ruma::RoomId::parse(&space_id)
        .map_err(|e| format!("Invalid space ID: {e}"))?;
    let space_room = ac.client.get_room(&parsed_space);
    let me = ac.client.user_id().ok_or("Not logged in")?;

    let join_editable = {
        let jr = http_get_room_state(
            &state.http_client,
            &ac.homeserver,
            &ac.access_token,
            &space_id,
            "m.room.join_rules/",
        )
        .await
        .ok()
        .flatten();
        let rule = jr
            .as_ref()
            .and_then(|b| b.get("join_rule"))
            .and_then(|v| v.as_str())
            .unwrap_or("invite");
        matches!(rule, "public" | "invite" | "knock")
    };

    let perms = if let Some(levels) = match space_room {
        Some(ref room) => room.power_levels().await.ok(),
        None => None,
    } {
        SpaceSettingsPermissions {
            name: levels.user_can_send_state(me, StateEventType::RoomName),
            topic: levels.user_can_send_state(me, StateEventType::RoomTopic),
            avatar: levels.user_can_send_state(me, StateEventType::RoomAvatar),
            join_rules: join_editable
                && levels.user_can_send_state(me, StateEventType::RoomJoinRules),
            history_visibility: levels
                .user_can_send_state(me, StateEventType::RoomHistoryVisibility),
            guest_access: levels.user_can_send_state(me, StateEventType::RoomGuestAccess),
            directory_listing: levels.user_can_send_state(me, StateEventType::RoomJoinRules),
            room_alias: levels.user_can_send_state(me, StateEventType::RoomCanonicalAlias),
        }
    } else {
        SpaceSettingsPermissions {
            name: false,
            topic: false,
            avatar: false,
            join_rules: false,
            history_visibility: false,
            guest_access: false,
            directory_listing: false,
            room_alias: false,
        }
    };

    let name_state = http_get_room_state(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &space_id,
        "m.room.name/",
    )
    .await?;
    let name = name_state
        .as_ref()
        .and_then(|b| b.get("name"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| room.name())
        .unwrap_or_else(|| "Unnamed".to_string());

    let topic_state = http_get_room_state(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &space_id,
        "m.room.topic/",
    )
    .await?;
    let topic = topic_state
        .as_ref()
        .and_then(|b| b.get("topic"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let avatar_state = http_get_room_state(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &space_id,
        "m.room.avatar/",
    )
    .await?;
    let avatar_mxc = avatar_state
        .as_ref()
        .and_then(|b| b.get("url"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());

    let avatar_url = if let Some(mxc) = avatar_mxc {
        mxc_to_thumbnail_url(&ac.homeserver, mxc, 96, 96)
    } else {
        match room.avatar_url() {
            Some(mxc) => avatar_request.load(&ac.client, &mxc).await.ok(),
            None => None,
        }
    };

    let join_body = http_get_room_state(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &space_id,
        "m.room.join_rules/",
    )
    .await?;
    let join_rule = join_body
        .as_ref()
        .and_then(|b| b.get("join_rule"))
        .and_then(|v| v.as_str())
        .unwrap_or("invite")
        .to_string();

    let guest_body = http_get_room_state(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &space_id,
        "m.room.guest_access/",
    )
    .await?;
    let guest_access = guest_body
        .as_ref()
        .and_then(|b| b.get("guest_access"))
        .and_then(|v| v.as_str())
        .unwrap_or("forbidden")
        .to_string();

    let history_body = http_get_room_state(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &space_id,
        "m.room.history_visibility/",
    )
    .await?;
    let history_visibility = history_body
        .as_ref()
        .and_then(|b| b.get("history_visibility"))
        .and_then(|v| v.as_str())
        .unwrap_or("shared")
        .to_string();

    let dir_url = format!(
        "{}/_matrix/client/v3/directory/list/room/{}",
        ac.homeserver,
        urlencoding::encode(&space_id)
    );
    let listed_in_directory = match state
        .http_client
        .get(&dir_url)
        .timeout(Duration::from_secs(15))
        .bearer_auth(&ac.access_token)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => resp
            .json::<serde_json::Value>()
            .await
            .ok()
            .and_then(|b| {
                b.get("visibility")
                    .and_then(|v| v.as_str())
                    .map(|v| v == "public")
            })
            .unwrap_or(false),
        _ => false,
    };

    let canon_body = http_get_room_state(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &space_id,
        "m.room.canonical_alias/",
    )
    .await?;
    let room_alias_local = canon_body
        .as_ref()
        .and_then(|b| b.get("alias"))
        .and_then(|v| v.as_str())
        .and_then(|a| alias_local_part(a));

    let homeserver_name = local_server_name(&ac.client)?;

    Ok(SpaceSettingsData {
        snapshot: SpaceSettingsSnapshot {
            room_id: space_id.clone(),
            name,
            topic,
            avatar_url,
            join_rule,
            history_visibility,
            guest_access,
            listed_in_directory,
            room_alias_local,
            homeserver_name,
        },
        permissions: perms,
    })
}

/// Apply updates to space profile, join rules, directory listing, history, and guest access.
#[tauri::command]
pub async fn apply_space_settings(
    state: State<'_, Arc<AppState>>,
    space_id: String,
    patch: ApplySpaceSettingsPatch,
) -> Result<(), String> {
    let ac = get_authed_client(&state).await?;
    let parsed =
        matrix_sdk::ruma::RoomId::parse(&space_id).map_err(|e| format!("Invalid room ID: {e}"))?;
    ac.client.get_room(&parsed).ok_or("Space not found")?;

    let http = &state.http_client;

    if let Some(name) = &patch.name {
        let t = name.trim();
        if t.is_empty() {
            return Err("Space name cannot be empty.".to_string());
        }
        http_put_room_state(
            http,
            &ac.homeserver,
            &ac.access_token,
            &space_id,
            "m.room.name/",
            &serde_json::json!({ "name": t }),
        )
        .await?;
    }

    if let Some(topic) = &patch.topic {
        http_put_room_state(
            http,
            &ac.homeserver,
            &ac.access_token,
            &space_id,
            "m.room.topic/",
            &serde_json::json!({ "topic": topic }),
        )
        .await?;
    }

    if patch.remove_avatar {
        http_put_room_state(
            http,
            &ac.homeserver,
            &ac.access_token,
            &space_id,
            "m.room.avatar/",
            &serde_json::json!({}),
        )
        .await?;
    } else if let (Some(data), Some(mime)) = (&patch.avatar_data, &patch.avatar_mime) {
        let mxc =
            super::upload_media_b64(http, &ac.homeserver, &ac.access_token, data, mime).await?;
        http_put_room_state(
            http,
            &ac.homeserver,
            &ac.access_token,
            &space_id,
            "m.room.avatar/",
            &serde_json::json!({ "url": mxc }),
        )
        .await?;
    }

    if let Some(jr) = &patch.join_rule {
        let valid = ["public", "invite", "knock"];
        if !valid.contains(&jr.as_str()) {
            return Err(format!(
                "Invalid join_rule '{}'. Must be one of: {}",
                jr,
                valid.join(", ")
            ));
        }
        http_put_room_state(
            http,
            &ac.homeserver,
            &ac.access_token,
            &space_id,
            "m.room.join_rules/",
            &serde_json::json!({ "join_rule": jr }),
        )
        .await?;
    }

    if let Some(ga) = &patch.guest_access {
        let valid = ["can_join", "forbidden"];
        if !valid.contains(&ga.as_str()) {
            return Err(format!(
                "Invalid guest_access '{}'. Must be one of: {}",
                ga,
                valid.join(", ")
            ));
        }
        http_put_room_state(
            http,
            &ac.homeserver,
            &ac.access_token,
            &space_id,
            "m.room.guest_access/",
            &serde_json::json!({ "guest_access": ga }),
        )
        .await?;
    }

    if let Some(hv) = &patch.history_visibility {
        set_history_visibility(state.clone(), space_id.clone(), hv.clone()).await?;
    }

    if let Some(local_raw) = &patch.room_alias_local {
        let local = local_raw.trim();
        if !local.is_empty() {
            publish_local_canonical_alias(http, &ac, &space_id, local).await?;
        }
    }

    if let Some(listed) = patch.listed_in_directory {
        let dir_url = format!(
            "{}/_matrix/client/v3/directory/list/room/{}",
            ac.homeserver,
            urlencoding::encode(&space_id)
        );
        if !listed {
            let resp = http
                .delete(&dir_url)
                .timeout(Duration::from_secs(30))
                .bearer_auth(&ac.access_token)
                .send()
                .await
                .map_err(|e| format!("Directory DELETE failed: {}", fmt_error_chain(&e)))?;
            let status = resp.status();
            if !status.is_success() && status.as_u16() != 404 {
                let t = resp.text().await.unwrap_or_default();
                return Err(format!("Directory DELETE ({}): {}", status, t));
            }
        } else {
            let body = serde_json::json!({ "visibility": "public" });
            let resp = http
                .put(&dir_url)
                .timeout(Duration::from_secs(30))
                .bearer_auth(&ac.access_token)
                .json(&body)
                .send()
                .await
                .map_err(|e| format!("Directory PUT failed: {}", fmt_error_chain(&e)))?;
            if !resp.status().is_success() {
                let status = resp.status();
                let t = resp.text().await.unwrap_or_default();
                return Err(format!("Directory PUT ({}): {}", status, t));
            }
        }
    }

    log::info!("apply_space_settings: applied patch for room {}", space_id);
    Ok(())
}

#[cfg(test)]
mod alias_tests {
    use super::*;
    use crate::commands::{
        auth::SavedSession,
        pax_auth::tests::{client_without_sync, Server, TestDir},
        AuthedClient,
    };
    use serde_json::json;

    #[tokio::test]
    async fn local_alias_uses_account_server_with_port_and_checks_conflict_owner() {
        const USER_WITH_PORT: &str = "@alice:example.org:8448";
        const V12_ROOM: &str = "!v12room";
        const OTHER_ROOM: &str = "!other";
        let server = Server::start().await;
        let dir = TestDir::new();
        let sdk = client_without_sync(
            &server.home,
            &dir.0,
            SavedSession {
                user_id: USER_WITH_PORT.into(),
                device_id: "DEV".into(),
                access_token: "tok".into(),
                refresh_token: None,
            },
        )
        .await;
        let ac = AuthedClient {
            client: sdk,
            homeserver: server.home.clone(),
            access_token: "tok".into(),
        };
        let http = reqwest::Client::new();

        assert_eq!(local_server_name(&ac.client).unwrap(), "example.org:8448");

        let alias_path = "/_matrix/client/v3/directory/room/#design:example.org:8448";
        let canon_path = "/_matrix/client/v3/rooms/!v12room/state/m.room.canonical_alias/";
        {
            let mut state = server.state.lock().unwrap();
            // 409 conflict pointing to a DIFFERENT room must fail without setting canonical_alias.
            state
                .route_overrides
                .insert(("PUT".into(), alias_path.into()), (409, json!({ "errcode": "M_UNKNOWN" })));
            state
                .route_overrides
                .insert(("GET".into(), alias_path.into()), (200, json!({ "room_id": OTHER_ROOM })));
        }
        assert!(publish_local_canonical_alias(&http, &ac, V12_ROOM, "design").await.is_err());
        assert!(!server
            .state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|(m, p, _)| m == "PUT" && p == canon_path));

        // 409 conflict pointing to the SAME room succeeds and publishes canonical_alias.
        {
            let mut state = server.state.lock().unwrap();
            state
                .route_overrides
                .insert(("GET".into(), alias_path.into()), (200, json!({ "room_id": V12_ROOM })));
            state
                .route_overrides
                .insert(("PUT".into(), canon_path.into()), (200, json!({ "event_id": "$c" })));
        }
        publish_local_canonical_alias(&http, &ac, V12_ROOM, "design")
            .await
            .unwrap();
        let state = server.state.lock().unwrap();
        assert!(state.requests.iter().any(|(m, p, body)| {
            m == "PUT"
                && p == canon_path
                && body["alias"] == json!("#design:example.org:8448")
        }));
    }
}
