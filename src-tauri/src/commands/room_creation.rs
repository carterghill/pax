use std::sync::Arc;
use std::time::Duration;

use tauri::State;

use crate::AppState;

use super::room_settings::{build_chat_room_creation_content, http_get_room_state};
use super::rss::{add_feed_to_creation, RssFeedConfig};
use super::{get_authed_client, upload_media_b64};

/// Shared parameters for creating a Matrix space (used by both top-level and sub-space creation).
struct SpaceCreationParams<'a> {
    name: &'a str,
    topic: Option<&'a str>,
    is_public: bool,
    room_alias: Option<&'a str>,
    federate: bool,
    avatar_mxc: Option<&'a str>,
    history_visibility: Option<&'a str>,
    guest_access: Option<&'a str>,
    join_rule: Option<&'a str>,
    extra_initial_state: Vec<serde_json::Value>,
}

fn space_creation_body(params: SpaceCreationParams<'_>) -> serde_json::Value {
    let mut initial_state = params.extra_initial_state;

    if let Some(mxc) = params.avatar_mxc {
        initial_state.push(serde_json::json!({
            "type": "m.room.avatar",
            "state_key": "",
            "content": { "url": mxc }
        }));
    }

    if let Some(hv) = params.history_visibility {
        let valid = ["joined", "shared", "invited", "world_readable"];
        if valid.contains(&hv) {
            initial_state.push(serde_json::json!({
                "type": "m.room.history_visibility",
                "state_key": "",
                "content": { "history_visibility": hv }
            }));
        }
    }

    if let Some(ga) = params.guest_access {
        let valid = ["can_join", "forbidden"];
        if valid.contains(&ga) {
            initial_state.push(serde_json::json!({
                "type": "m.room.guest_access",
                "state_key": "",
                "content": { "guest_access": ga }
            }));
        }
    }

    if let Some(jr) = params.join_rule {
        let valid = ["public", "invite", "knock"];
        if valid.contains(&jr) {
            initial_state.push(serde_json::json!({
                "type": "m.room.join_rules",
                "state_key": "",
                "content": { "join_rule": jr }
            }));
        }
    }

    let effective_join_rule =
        params
            .join_rule
            .unwrap_or(if params.is_public { "public" } else { "invite" });
    let preset = if effective_join_rule == "public" {
        "public_chat"
    } else {
        "private_chat"
    };
    let visibility = if params.is_public {
        "public"
    } else {
        "private"
    };

    let mut body = serde_json::json!({
        "name": params.name,
        "preset": preset,
        "visibility": visibility,
        "creation_content": {
            "type": "m.space",
            "m.federate": params.federate,
        },
        "initial_state": initial_state,
        "power_level_content_override": {
            "events_default": 100,
        },
    });

    if let Some(t) = params.topic {
        if !t.is_empty() {
            body["topic"] = serde_json::json!(t);
        }
    }

    if let Some(alias) = params.room_alias {
        if !alias.is_empty() {
            body["room_alias_name"] = serde_json::json!(alias);
        }
    }

    body
}

async fn post_create_room(
    http_client: &reqwest::Client,
    homeserver: &str,
    access_token: &str,
    body: &serde_json::Value,
) -> Result<String, String> {
    let create_url = format!(
        "{}/_matrix/client/v3/createRoom",
        homeserver.trim_end_matches('/')
    );

    let resp = http_client
        .post(&create_url)
        .timeout(Duration::from_secs(30))
        .bearer_auth(access_token)
        .json(body)
        .send()
        .await
        .map_err(|e| format!("Failed to create room: {}", super::fmt_error_chain(&e)))?;

    let status = resp.status();
    let resp_body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse create response: {e}"))?;

    if !status.is_success() {
        let errcode = resp_body["errcode"].as_str().unwrap_or("UNKNOWN");
        let error = resp_body["error"].as_str().unwrap_or("Unknown error");
        return Err(format!("{}: {}", errcode, error));
    }

    resp_body["room_id"]
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| "No room_id in create response".to_string())
}

/// Link a child room/space to a parent space via `m.space.child`.
async fn link_space_child(
    http_client: &reqwest::Client,
    homeserver: &str,
    access_token: &str,
    parent_space_id: &str,
    child_room_id: &str,
    via: &[String],
) -> Result<(), String> {
    let child_url = format!(
        "{}/_matrix/client/v3/rooms/{}/state/m.space.child/{}",
        homeserver.trim_end_matches('/'),
        urlencoding::encode(parent_space_id),
        urlencoding::encode(child_room_id),
    );

    let child_content = serde_json::json!({
        "via": via,
        "suggested": false,
    });

    let child_resp = http_client
        .put(&child_url)
        .timeout(Duration::from_secs(15))
        .bearer_auth(access_token)
        .json(&child_content)
        .send()
        .await
        .map_err(|e| format!("Failed to update the space: {}", super::fmt_error_chain(&e)))?;

    if !child_resp.status().is_success() {
        let status = child_resp.status();
        let text = child_resp.text().await.unwrap_or_default();
        return Err(format!("Failed to update the space ({}): {}", status, text));
    }

    Ok(())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedSpaceChild {
    room_id: String,
    link_error: Option<String>,
}

async fn create_space_child(
    http: &reqwest::Client,
    homeserver: &str,
    token: &str,
    parent: &str,
    child_via: &[String],
    body: &serde_json::Value,
) -> Result<CreatedSpaceChild, String> {
    let room_id = post_create_room(http, homeserver, token, body).await?;
    let link_error = link_space_child(http, homeserver, token, parent, &room_id, child_via)
        .await
        .err();
    log::info!(
        "Created {room_id} for space {parent} (link confirmed: {})",
        link_error.is_none()
    );
    Ok(CreatedSpaceChild {
        room_id,
        link_error,
    })
}

async fn ensure_created_child_link(
    http: &reqwest::Client,
    homeserver: &str,
    token: &str,
    parent: &str,
    child: &str,
    child_via: &[String],
) -> Result<(), String> {
    // A lost PUT response can leave a perfectly good link, possibly already reordered.
    let path = format!("m.space.child/{}", urlencoding::encode(child));
    let existing = http_get_room_state(http, homeserver, token, parent, &path).await?;
    if existing
        .as_ref()
        .and_then(|content| content["via"].as_array())
        .is_some_and(|via| !via.is_empty())
    {
        return Ok(());
    }
    link_space_child(http, homeserver, token, parent, child, child_via).await
}

/// Select Matrix federation routing servers (`via`) for a specific room,
/// respecting domainless v12 room IDs and server names with ports.
async fn room_via_servers(
    client: &matrix_sdk::Client,
    room_id: &str,
) -> Result<Vec<String>, String> {
    let mut via: Vec<String> = Vec::new();
    if let Ok(parsed) = matrix_sdk::ruma::RoomId::parse(room_id) {
        if let Some(room) = client.get_room(&parsed) {
            if let Ok(route) = room.route().await {
                for server in route {
                    let s = server.as_str().to_string();
                    if !via.contains(&s) {
                        via.push(s);
                    }
                }
            }
        }
        if via.is_empty() {
            if let Some(server) = parsed.server_name() {
                via.push(server.as_str().to_string());
            }
        }
    }
    if via.is_empty() {
        let local = client
            .user_id()
            .map(|id| id.server_name().as_str().to_string())
            .ok_or_else(|| "Not logged in".to_string())?;
        via.push(local);
    }
    Ok(via)
}

fn local_account_via(client: &matrix_sdk::Client) -> Result<Vec<String>, String> {
    let server = client
        .user_id()
        .map(|id| id.server_name().as_str().to_string())
        .ok_or_else(|| "Not logged in".to_string())?;
    Ok(vec![server])
}

/// Choose a room version override for restricted (`space_members`) rooms only
/// when the homeserver's default version does not already support restricted
/// join rules (v9+). Avoids hardcoding v10 on v11/v12 servers or servers that
/// disable v10.
fn restricted_room_version_override(
    default_version: &matrix_sdk::ruma::RoomVersionId,
    available: &std::collections::BTreeMap<
        matrix_sdk::ruma::RoomVersionId,
        matrix_sdk::ruma::api::client::discovery::get_capabilities::v3::RoomVersionStability,
    >,
) -> Option<String> {
    use matrix_sdk::ruma::api::client::discovery::get_capabilities::v3::RoomVersionStability;
    if default_version
        .as_str()
        .parse::<u32>()
        .is_ok_and(|n| n >= 9)
    {
        return None;
    }
    available
        .iter()
        .filter_map(|(version, stability)| {
            let number = version.as_str().parse::<u32>().ok()?;
            (*stability == RoomVersionStability::Stable && number >= 8)
                .then_some((number, version.as_str().to_string()))
        })
        .max_by_key(|(number, _)| *number)
        .map(|(_, version)| version)
}

#[tauri::command]
pub async fn retry_created_space_child_link(
    state: State<'_, Arc<AppState>>,
    parent_space_id: String,
    child_room_id: String,
) -> Result<(), String> {
    if parent_space_id == child_room_id {
        return Err("A space cannot be its own child.".into());
    }
    let ac = get_authed_client(&state).await?;
    let child_via = room_via_servers(&ac.client, &child_room_id).await?;
    ensure_created_child_link(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &parent_space_id,
        &child_room_id,
        &child_via,
    )
    .await
}

/// Check whether the logged-in user is allowed to create rooms on the homeserver.
///
/// There is no standard Matrix client API to query this permission directly.
/// Synapse controls it via the `enable_room_creation` config (defaults to `true`).
/// We probe by inspecting the server capabilities endpoint and fall back to
/// assuming creation is allowed — the actual create request will fail with
/// `M_FORBIDDEN` if the server disallows it, and we surface that error in the UI.
#[tauri::command]
pub async fn can_create_rooms(state: State<'_, Arc<AppState>>) -> Result<bool, String> {
    let ac = get_authed_client(&state).await?;

    // The capabilities endpoint doesn't expose room creation directly, but if
    // we can reach it we know the session is valid. Room creation is almost
    // universally enabled, so default to true.
    let url = format!(
        "{}/_matrix/client/v3/capabilities",
        ac.homeserver
    );

    let resp = state
        .http_client
        .get(&url)
        .timeout(Duration::from_secs(10))
        .bearer_auth(&ac.access_token)
        .send()
        .await;

    match resp {
        Ok(r) if r.status().is_success() => Ok(true),
        Ok(r) if r.status().as_u16() == 403 => Ok(false),
        Ok(_) => Ok(true), // Assume allowed if capabilities endpoint returns unexpected status
        Err(_) => Ok(true), // Network error — optimistic default
    }
}

/// Create a new Matrix space.
///
/// Calls `POST /_matrix/client/v3/createRoom` with `creation_content.type = "m.space"`.
/// If an avatar is provided (base64 + MIME), it is uploaded first and included
/// in the initial room state.
#[tauri::command]
pub async fn create_space(
    state: State<'_, Arc<AppState>>,
    name: String,
    topic: Option<String>,
    is_public: bool,
    room_alias: Option<String>,
    federate: bool,
    avatar_data: Option<String>,
    avatar_mime: Option<String>,
    history_visibility: Option<String>,
    guest_access: Option<String>,
    join_rule: Option<String>,
) -> Result<String, String> {
    let ac = get_authed_client(&state).await?;

    let avatar_mxc = match (&avatar_data, &avatar_mime) {
        (Some(data), Some(mime)) => {
            Some(upload_media_b64(&state.http_client, &ac.homeserver, &ac.access_token, data, mime).await?)
        }
        _ => None,
    };

    let body = space_creation_body(SpaceCreationParams {
        name: &name,
        topic: topic.as_deref(),
        is_public,
        room_alias: room_alias.as_deref(),
        federate,
        avatar_mxc: avatar_mxc.as_deref(),
        history_visibility: history_visibility.as_deref(),
        guest_access: guest_access.as_deref(),
        join_rule: join_rule.as_deref(),
        extra_initial_state: Vec::new(),
    });
    let room_id =
        post_create_room(&state.http_client, &ac.homeserver, &ac.access_token, &body).await?;

    log::info!(
        "create_space: created '{}' → {} (public={}, federate={})",
        name,
        room_id,
        is_public,
        federate,
    );

    Ok(room_id)
}

/// Create a nested Matrix space under a parent space.
///
/// Same options as [`create_space`], plus linking the new space to `parent_space_id`
/// via `m.space.parent` / `m.space.child`. Requires permission to send `m.space.child`
/// in the parent (same as [`create_room_in_space`]).
#[tauri::command]
pub async fn create_sub_space(
    state: State<'_, Arc<AppState>>,
    parent_space_id: String,
    name: String,
    topic: Option<String>,
    is_public: bool,
    room_alias: Option<String>,
    federate: bool,
    avatar_data: Option<String>,
    avatar_mime: Option<String>,
    history_visibility: Option<String>,
    guest_access: Option<String>,
    join_rule: Option<String>,
) -> Result<CreatedSpaceChild, String> {
    if !can_manage_space_children_for_user(&state, &parent_space_id).await? {
        return Err(
            "You don't have permission to add rooms to this space (insufficient power level). Ask a space admin to raise your level or create the sub-space for you.".to_string(),
        );
    }

    let ac = get_authed_client(&state).await?;

    let parent_via = room_via_servers(&ac.client, &parent_space_id).await?;
    let child_via = local_account_via(&ac.client)?;

    let avatar_mxc = match (&avatar_data, &avatar_mime) {
        (Some(data), Some(mime)) => {
            Some(upload_media_b64(&state.http_client, &ac.homeserver, &ac.access_token, data, mime).await?)
        }
        _ => None,
    };

    let parent_event = serde_json::json!({
        "type": "m.space.parent",
        "state_key": parent_space_id,
        "content": {
            "via": parent_via,
            "canonical": true,
        }
    });

    let body = space_creation_body(SpaceCreationParams {
        name: &name,
        topic: topic.as_deref(),
        is_public,
        room_alias: room_alias.as_deref(),
        federate,
        avatar_mxc: avatar_mxc.as_deref(),
        history_visibility: history_visibility.as_deref(),
        guest_access: guest_access.as_deref(),
        join_rule: join_rule.as_deref(),
        extra_initial_state: vec![parent_event],
    });
    create_space_child(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &parent_space_id,
        &child_via,
        &body,
    )
    .await
}

/// Include encryption in createRoom itself so there is no plaintext window
/// between creation and the first sync (or a failed space link).
fn chat_room_body(
    name: &str,
    access: &str,
    history_visibility: Option<&str>,
    encrypted: bool,
    mut initial_state: Vec<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    use matrix_sdk::ruma::events::{room::encryption::RoomEncryptionEventContent, InitialStateEvent};
    use serde_json::json;

    let (preset, visibility) = match access {
        "public" if encrypted => return Err("Choose a private room to enable encryption.".into()),
        "public" => ("public_chat", "public"),
        _ => ("private_chat", "private"),
    };
    if let Some(hv @ ("joined" | "shared" | "invited" | "world_readable")) = history_visibility {
        if encrypted && hv == "world_readable" {
            return Err("Choose a members-only history setting for an encrypted room.".into());
        }
        initial_state.push(json!({
            "type": "m.room.history_visibility",
            "state_key": "",
            "content": { "history_visibility": hv }
        }));
    }
    if encrypted {
        initial_state.push(json!(InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )));
    }
    Ok(json!({
        "name": name,
        "preset": preset,
        "visibility": visibility,
        "initial_state": initial_state,
    }))
}

/// Check whether the logged-in user has permission to add/remove children
/// in a space (i.e. can send `m.space.child` state events).
///
/// Uses the SDK's version-aware `RoomPowerLevels` so Room v12 creators and
/// additional creators (who have infinite power outside the `users` map) are
/// authorized properly.
async fn can_manage_space_children_for_user(
    state: &AppState,
    space_id: &str,
) -> Result<bool, String> {
    let ac = get_authed_client(state).await?;
    let user_id = ac.client.user_id().ok_or("No user ID")?;
    let parsed = matrix_sdk::ruma::RoomId::parse(space_id)
        .map_err(|e| format!("Invalid space ID: {e}"))?;
    let Some(room) = ac.client.get_room(&parsed) else {
        return Ok(false);
    };
    let Ok(levels) = room.power_levels().await else {
        return Ok(false);
    };
    Ok(levels.user_can_send_state(user_id, matrix_sdk::ruma::events::StateEventType::SpaceChild))
}

#[tauri::command]
pub async fn can_manage_space_children(
    state: State<'_, Arc<AppState>>,
    space_id: String,
) -> Result<bool, String> {
    can_manage_space_children_for_user(&state, &space_id).await
}

/// Create a new room and add it as a child of the specified space.
///
/// Creates the room via `POST /createRoom`, then sends an `m.space.child`
/// state event in the parent space and an `m.space.parent` state event
/// in the new room to link them bidirectionally.
///
/// `space_room_access` controls directory visibility and join rules:
/// - `space_members` (default): not in the public directory; joined members of
///   the parent space may join without an invite (`join_rule: restricted`).
/// - `public`: public directory + open join.
/// - `invite`: not in the public directory; invite-only.
#[tauri::command]
pub async fn create_room_in_space(
    state: State<'_, Arc<AppState>>,
    space_id: String,
    name: String,
    topic: Option<String>,
    space_room_access: String,
    encrypted: bool,
    room_type: Option<String>,
    room_alias: Option<String>,
    history_visibility: Option<String>,
    federate: bool,
    rss_feed: Option<RssFeedConfig>,
) -> Result<CreatedSpaceChild, String> {
    if !can_manage_space_children_for_user(&state, &space_id).await? {
        return Err(
            "You don't have permission to add rooms to this space (insufficient power level). Ask a space admin to raise your level or create the channel for you.".to_string(),
        );
    }

    let ac = get_authed_client(&state).await?;

    let parent_via = room_via_servers(&ac.client, &space_id).await?;
    let child_via = local_account_via(&ac.client)?;

    // Build initial state
    let mut initial_state: Vec<serde_json::Value> = Vec::new();

    // Link back to the parent space
    initial_state.push(serde_json::json!({
        "type": "m.space.parent",
        "state_key": space_id,
        "content": {
            "via": parent_via,
            "canonical": true,
        }
    }));

    let access = space_room_access.trim().to_ascii_lowercase();
    let access = match access.as_str() {
        "public" => "public",
        "invite" => "invite",
        _ => "space_members",
    };

    // Restricted join: members of the parent space can join without an invite.
    // Use private_chat preset and override join_rules (same idea as knock in create_space).
    if access == "space_members" {
        initial_state.push(serde_json::json!({
            "type": "m.room.join_rules",
            "state_key": "",
            "content": {
                "join_rule": "restricted",
                "allow": [
                    {
                        "type": "m.room_membership",
                        "room_id": space_id,
                    }
                ]
            }
        }));
    }

    let mut body = chat_room_body(
        &name, access, history_visibility.as_deref(), encrypted, initial_state,
    )?;

    // Only override room_version for restricted join rules if the homeserver's
    // default version does not already support them.
    if access == "space_members" {
        if let Ok(caps) = ac.client.homeserver_capabilities().room_versions().await {
            if let Some(version) = restricted_room_version_override(&caps.default, &caps.available)
            {
                body["room_version"] = serde_json::json!(version);
            }
        }
    }

    if let Some(t) = &topic {
        if !t.is_empty() {
            body["topic"] = serde_json::json!(t);
        }
    }

    if let Some(alias) = &room_alias {
        if !alias.is_empty() {
            body["room_alias_name"] = serde_json::json!(alias);
        }
    }

    let rt = room_type.as_deref().filter(|s| !s.is_empty());
    body["creation_content"] = build_chat_room_creation_content(rt, federate);

    add_feed_to_creation(
        &mut body,
        rss_feed.as_ref(),
        federate,
        ac.client.user_id().ok_or("Not logged in")?,
    )?;

    create_space_child(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &space_id,
        &child_via,
        &body,
    )
    .await
}

/// Create a normal room not attached to any space (appears under the global Home list).
///
/// `room_access` matches [`create_room_in_space`] semantics except `space_members` is treated as
/// a private room (not in the public directory; invite to join), since there is no parent space.
#[tauri::command]
pub async fn create_standalone_room(
    state: State<'_, Arc<AppState>>,
    name: String,
    topic: Option<String>,
    room_access: String,
    encrypted: bool,
    room_type: Option<String>,
    room_alias: Option<String>,
    history_visibility: Option<String>,
    federate: bool,
    rss_feed: Option<RssFeedConfig>,
) -> Result<String, String> {
    let ac = get_authed_client(&state).await?;

    let access = room_access.trim().to_ascii_lowercase();
    let access = match access.as_str() {
        "public" => "public",
        "invite" => "invite",
        _ => "private", // space_members or unknown: private chat, not in public directory
    };

    let mut body = chat_room_body(
        &name, access, history_visibility.as_deref(), encrypted, Vec::new(),
    )?;

    if let Some(t) = &topic {
        if !t.is_empty() {
            body["topic"] = serde_json::json!(t);
        }
    }

    if let Some(alias) = &room_alias {
        if !alias.is_empty() {
            body["room_alias_name"] = serde_json::json!(alias);
        }
    }

    let rt = room_type.as_deref().filter(|s| !s.is_empty());
    body["creation_content"] = build_chat_room_creation_content(rt, federate);

    add_feed_to_creation(
        &mut body,
        rss_feed.as_ref(),
        federate,
        ac.client.user_id().ok_or("Not logged in")?,
    )?;

    let new_room_id = post_create_room(&state.http_client, &ac.homeserver, &ac.access_token, &body).await?;

    log::info!(
        "create_standalone_room: created '{}' → {} (access={}, type={:?})",
        name,
        new_room_id,
        access,
        room_type,
    );

    Ok(new_room_id)
}

/// Link an existing room or sub-space to a parent space via `m.space.parent` / `m.space.child`.
///
/// The user must be able to send `m.space.child` in the parent and `m.space.parent` in the
/// child (typically admin in both rooms).
#[tauri::command]
pub async fn link_room_to_space(
    state: State<'_, Arc<AppState>>,
    parent_space_id: String,
    child_room_id: String,
) -> Result<(), String> {
    if parent_space_id == child_room_id {
        return Err("Cannot link a room to itself.".to_string());
    }

    if !can_manage_space_children_for_user(&state, &parent_space_id).await? {
        return Err(
            "You don't have permission to add rooms to this space (insufficient power level)."
                .to_string(),
        );
    }

    let ac = get_authed_client(&state).await?;

    let parent_via = room_via_servers(&ac.client, &parent_space_id).await?;
    let child_via = room_via_servers(&ac.client, &child_room_id).await?;

    // 1) Child points to parent (same shape as create_room_in_space / create_sub_space)
    let parent_state_url = format!(
        "{}/_matrix/client/v3/rooms/{}/state/m.space.parent/{}",
        ac.homeserver,
        urlencoding::encode(&child_room_id),
        urlencoding::encode(&parent_space_id),
    );

    let parent_content = serde_json::json!({
        "via": parent_via,
        "canonical": true,
    });

    let parent_resp = state
        .http_client
        .put(&parent_state_url)
        .timeout(Duration::from_secs(15))
        .bearer_auth(&ac.access_token)
        .json(&parent_content)
        .send()
        .await
        .map_err(|e| {
            format!(
                "Failed to link room to parent space: {}",
                super::fmt_error_chain(&e)
            )
        })?;

    if !parent_resp.status().is_success() {
        let status = parent_resp.status();
        let text = parent_resp.text().await.unwrap_or_default();
        return Err(format!(
            "Could not add parent link in the room ({}): {}",
            status, text
        ));
    }

    link_space_child(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &parent_space_id,
        &child_room_id,
        &child_via,
    )
    .await
    .map_err(|e| format!("Parent link was set but failed to update the space: {e}"))?;

    log::info!(
        "link_room_to_space: linked {} as child of {}",
        child_room_id,
        parent_space_id
    );

    Ok(())
}

/// Update the `order` field on a space's `m.space.child` state event for a
/// given child room or sub-space.
///
/// Reads the existing event content, preserves `via` and `suggested`, and
/// replaces only the `order` field.  Passing `order: None` clears the field
/// (so the child falls back to `origin_server_ts` / room id sort order per
/// MSC2946).
///
/// Permission is gated on `can_manage_space_children_for_user` — i.e. the
/// caller's power level must be >= the required level for `m.space.child`
/// state events in this space.  The homeserver will enforce this too, but we
/// check up front so we can return a clear error without a round-trip.
///
/// `order` must contain only ASCII characters in the 0x20..=0x7e range per
/// MSC1772 and be <= 50 codepoints.  The frontend's order-string generator
/// satisfies both constraints.
#[tauri::command]
pub async fn set_space_child_order(
    state: State<'_, Arc<AppState>>,
    space_id: String,
    child_room_id: String,
    order: Option<String>,
) -> Result<(), String> {
    if space_id == child_room_id {
        return Err("A space cannot be its own child.".to_string());
    }

    // Validate the order string before hitting the homeserver so we can
    // return a helpful error.  MSC1772: printable ASCII (0x20..=0x7e) only,
    // length <= 50.
    if let Some(ref s) = order {
        if s.len() > 50 {
            return Err("Order string must be 50 characters or fewer.".to_string());
        }
        if !s.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
            return Err("Order string must only contain printable ASCII (0x20–0x7e).".to_string());
        }
    }

    if !can_manage_space_children_for_user(&state, &space_id).await? {
        return Err(
            "You don't have permission to reorder rooms in this space (insufficient power level)."
                .to_string(),
        );
    }

    let ac = get_authed_client(&state).await?;

    // Read the existing `m.space.child` event so we preserve `via` and
    // `suggested` — both are load-bearing and not ours to clobber.  A 404
    // here means the child isn't actually linked to this space, so there's
    // nothing to reorder.
    let read_url = format!(
        "{}/_matrix/client/v3/rooms/{}/state/m.space.child/{}",
        ac.homeserver,
        urlencoding::encode(&space_id),
        urlencoding::encode(&child_room_id),
    );

    let read_resp = state
        .http_client
        .get(&read_url)
        .timeout(Duration::from_secs(15))
        .bearer_auth(&ac.access_token)
        .send()
        .await
        .map_err(|e| {
            format!(
                "Failed to read existing m.space.child event: {}",
                super::fmt_error_chain(&e)
            )
        })?;

    if read_resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(
            "This room isn't listed as a child of the space — nothing to reorder.".to_string(),
        );
    }
    if !read_resp.status().is_success() {
        let status = read_resp.status();
        let text = read_resp.text().await.unwrap_or_default();
        return Err(format!(
            "Failed to read m.space.child ({}): {}",
            status, text
        ));
    }

    let existing: serde_json::Value = read_resp.json().await.map_err(|e| {
        format!(
            "Malformed m.space.child response: {}",
            super::fmt_error_chain(&e)
        )
    })?;

    // Preserve `via` (required) and `suggested` (optional).  If `via` is
    // missing or empty per some odd server state, fail rather than write an
    // event that would tombstone the relationship.
    let via = existing
        .get("via")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if via.is_empty() {
        return Err(
            "Existing m.space.child event has no `via`; refusing to rewrite \
and tombstone the child relationship."
                .to_string(),
        );
    }

    let suggested = existing.get("suggested").cloned();

    // Build the new content.  Only include `order` when the caller supplied
    // one; leaving it out is a valid "no order" state per MSC1772.
    let mut new_content = serde_json::json!({ "via": via });
    if let Some(s) = suggested {
        new_content["suggested"] = s;
    }
    if let Some(order_val) = order {
        new_content["order"] = serde_json::Value::String(order_val);
    }

    let write_url = format!(
        "{}/_matrix/client/v3/rooms/{}/state/m.space.child/{}",
        ac.homeserver,
        urlencoding::encode(&space_id),
        urlencoding::encode(&child_room_id),
    );

    let write_resp = state
        .http_client
        .put(&write_url)
        .timeout(Duration::from_secs(15))
        .bearer_auth(&ac.access_token)
        .json(&new_content)
        .send()
        .await
        .map_err(|e| {
            format!(
                "Failed to update m.space.child event: {}",
                super::fmt_error_chain(&e)
            )
        })?;

    if !write_resp.status().is_success() {
        let status = write_resp.status();
        let text = write_resp.text().await.unwrap_or_default();
        return Err(format!(
            "Failed to update m.space.child order ({}): {}",
            status, text
        ));
    }

    log::info!(
        "set_space_child_order: space={} child={} order={:?}",
        space_id,
        child_room_id,
        new_content.get("order")
    );

    Ok(())
}

#[cfg(test)]
mod creation_tests {
    use super::*;
    use crate::commands::pax_auth::tests::Server;
    use serde_json::json;

    #[test]
    fn room_encryption_is_part_of_private_initial_state_only() {
        for access in ["private", "invite", "space_members"] {
            let parent = json!({"type":"m.space.parent","state_key":"!parent:example.org"});
            let body = chat_room_body("Design", access, Some("joined"), true, vec![parent.clone()]).unwrap();
            assert_eq!(body["preset"], "private_chat");
            assert_eq!(body["visibility"], "private");
            let events = body["initial_state"].as_array().unwrap();
            assert_eq!(events.len(), 3);
            assert_eq!(events[0], parent);
            assert_eq!(events[1]["content"]["history_visibility"], "joined");
            assert_eq!(events[2]["type"], "m.room.encryption");
            assert_eq!(events[2]["state_key"], "");
            assert_eq!(events[2]["content"]["algorithm"], "m.megolm.v1.aes-sha2");
            let plain = chat_room_body("Design", access, None, false, vec![]).unwrap();
            assert_eq!(plain["initial_state"], json!([]));
        }
        assert!(chat_room_body("Design", "public", None, true, vec![]).is_err());
        assert!(chat_room_body("Design", "invite", Some("world_readable"), true, vec![]).is_err());
        let public = chat_room_body("News", "public", Some("world_readable"), false, vec![]).unwrap();
        assert_eq!(public["preset"], "public_chat");
        assert_eq!(public["initial_state"][0]["content"]["history_visibility"], "world_readable");
    }

    #[tokio::test]
    async fn failed_child_link_retries_with_one_create_and_preserves_an_acknowledged_link() {
        let server = Server::start().await;
        let http = reqwest::Client::new();
        let parent = "!parent:example.org";
        let child = "!created:example.org";
        let create = "/_matrix/client/v3/createRoom";
        let link = format!("/_matrix/client/v3/rooms/{parent}/state/m.space.child/{child}");
        let respond = |method: &str, path: &str, status, value| {
            server
                .state
                .lock()
                .unwrap()
                .route_overrides
                .insert((method.to_owned(), path.to_owned()), (status, value));
        };
        respond("POST", create, 200, json!({"room_id":child}));
        respond("PUT", &link, 403, json!({"errcode":"M_FORBIDDEN"}));
        let via = vec!["example.org".to_string()];
        let created = create_space_child(
            &http,
            &server.home,
            "token",
            parent,
            &via,
            &json!({"name":"Design"}),
        )
        .await
        .unwrap();
        assert_eq!(created.room_id, child);
        assert!(created.link_error.unwrap().contains("403"));

        respond("GET", &link, 404, json!({"errcode":"M_NOT_FOUND"}));
        respond("PUT", &link, 200, json!({"event_id":"$linked"}));
        ensure_created_child_link(
            &http,
            &server.home,
            "token",
            parent,
            &created.room_id,
            &via,
        )
        .await
        .unwrap();
        respond(
            "GET",
            &link,
            200,
            json!({"via":["example.org"],"suggested":true,"order":"a"}),
        );
        ensure_created_child_link(
            &http,
            &server.home,
            "token",
            parent,
            &created.room_id,
            &via,
        )
        .await
        .unwrap();

        let state = server.state.lock().unwrap();
        let requests: Vec<_> = state
            .requests
            .iter()
            .map(|(method, path, _)| (method.as_str(), path.as_str()))
            .collect();
        assert_eq!(
            requests,
            [
                ("POST", create),
                ("PUT", &link),
                ("GET", &link),
                ("PUT", &link),
                ("GET", &link)
            ]
        );
    }

    #[test]
    fn restricted_version_override_respects_homeserver_capabilities() {
        use matrix_sdk::ruma::{
            api::client::discovery::get_capabilities::v3::RoomVersionStability, RoomVersionId,
        };
        use std::collections::BTreeMap;

        let mut avail = BTreeMap::new();
        avail.insert(RoomVersionId::V10, RoomVersionStability::Stable);
        avail.insert(RoomVersionId::V11, RoomVersionStability::Stable);
        avail.insert(RoomVersionId::V12, RoomVersionStability::Stable);

        // Modern servers defaulting to v11 or v12 need no override.
        assert_eq!(restricted_room_version_override(&RoomVersionId::V11, &avail), None);
        assert_eq!(restricted_room_version_override(&RoomVersionId::V12, &avail), None);

        // Older default (v7) selects the highest available stable version (v12).
        assert_eq!(
            restricted_room_version_override(&RoomVersionId::V7, &avail),
            Some("12".to_string())
        );

        // When v10 is unavailable and only v11 is stable, selects v11 rather than hardcoding v10.
        let mut no_v10 = BTreeMap::new();
        no_v10.insert(RoomVersionId::V7, RoomVersionStability::Stable);
        no_v10.insert(RoomVersionId::V11, RoomVersionStability::Stable);
        assert_eq!(
            restricted_room_version_override(&RoomVersionId::V7, &no_v10),
            Some("11".to_string())
        );
    }

    #[tokio::test]
    async fn v12_creators_and_domainless_routing_work_without_users_map_entries() {
        use crate::commands::{
            auth::SavedSession,
            pax_auth::tests::{client_without_sync, TestDir, USER},
        };
        use matrix_sdk::ruma::{
            events::{room::power_levels::UserPowerLevel, StateEventType},
            RoomId, UserId,
        };

        const V12_SPACE: &str = "!v12domainless";
        const CO_CREATOR: &str = "@co:example.org";
        const MEMBER: &str = "@bob:example.org";

        let server = Server::start().await;
        let dir = TestDir::new();
        let sdk = client_without_sync(
            &server.home,
            &dir.0,
            SavedSession {
                user_id: USER.into(),
                device_id: "DEV".into(),
                access_token: "tok".into(),
                refresh_token: None,
            },
        )
        .await;
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), "/_matrix/client/v3/sync".into()),
            (
                200,
                json!({
                    "next_batch": "s1",
                    "rooms": {
                        "join": {
                            V12_SPACE: {
                                "state": {
                                    "events": [
                                        {
                                            "type": "m.room.create",
                                            "sender": USER,
                                            "state_key": "",
                                            "event_id": "$v12domainless",
                                            "origin_server_ts": 1,
                                            "content": {
                                                "room_version": "12",
                                                "type": "m.space",
                                                "additional_creators": [CO_CREATOR]
                                            }
                                        },
                                        {
                                            "type": "m.room.power_levels",
                                            "sender": USER,
                                            "state_key": "",
                                            "event_id": "$pl",
                                            "origin_server_ts": 2,
                                            "content": {
                                                "users": {},
                                                "users_default": 0,
                                                "state_default": 50
                                            }
                                        },
                                        {
                                            "type": "m.room.member",
                                            "sender": USER,
                                            "state_key": USER,
                                            "event_id": "$m1",
                                            "origin_server_ts": 3,
                                            "content": { "membership": "join" }
                                        }
                                    ]
                                }
                            }
                        }
                    }
                }),
            ),
        );
        sdk.sync_once(Default::default()).await.unwrap();

        let room = sdk.get_room(&RoomId::parse(V12_SPACE).unwrap()).unwrap();
        let levels = room.power_levels().await.unwrap();
        let creator = UserId::parse(USER).unwrap();
        let co = UserId::parse(CO_CREATOR).unwrap();
        let ordinary = UserId::parse(MEMBER).unwrap();

        assert_eq!(levels.for_user(&creator), UserPowerLevel::Infinite);
        assert_eq!(levels.for_user(&co), UserPowerLevel::Infinite);
        assert!(levels.user_can_send_state(&creator, StateEventType::SpaceChild));
        assert!(levels.user_can_send_state(&co, StateEventType::SpaceChild));
        assert!(levels.user_can_send_state(&creator, StateEventType::RoomName));
        assert!(levels.user_can_send_state(&co, StateEventType::RoomName));
        assert!(!levels.user_can_send_state(&ordinary, StateEventType::SpaceChild));

        let via = room_via_servers(&sdk, V12_SPACE).await.unwrap();
        assert_eq!(via, vec!["example.org".to_string()]);
        assert!(!via.iter().any(|s| s == "localhost"));
    }
}
