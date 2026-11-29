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
    server_name: &str,
) -> Result<(), String> {
    let child_url = format!(
        "{}/_matrix/client/v3/rooms/{}/state/m.space.child/{}",
        homeserver.trim_end_matches('/'),
        urlencoding::encode(parent_space_id),
        urlencoding::encode(child_room_id),
    );

    let child_content = serde_json::json!({
        "via": [server_name],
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
    server_name: &str,
    body: &serde_json::Value,
) -> Result<CreatedSpaceChild, String> {
    let room_id = post_create_room(http, homeserver, token, body).await?;
    let link_error = link_space_child(http, homeserver, token, parent, &room_id, server_name)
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
    server_name: &str,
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
    link_space_child(http, homeserver, token, parent, child, server_name).await
}

fn space_routing_server<'a>(
    parent: &'a str,
    ac: &'a super::AuthedClient,
) -> Result<&'a str, String> {
    if let Some((_, server)) = parent.split_once(':') {
        return Ok(server);
    }
    ac.client
        .user_id()
        .map(|id| id.server_name().as_str())
        .ok_or_else(|| "Not logged in".into())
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
    ensure_created_child_link(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &parent_space_id,
        &child_room_id,
        space_routing_server(&parent_space_id, &ac)?,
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

    let server_name = space_routing_server(&parent_space_id, &ac)?;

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
            "via": [server_name],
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
        server_name,
        &body,
    )
    .await
}

/// Check whether the logged-in user has permission to add/remove children
/// in a space (i.e. can send `m.space.child` state events).
///
/// Compares the user's power level against the level required for
/// `m.space.child` in the space's `m.room.power_levels` state.
async fn can_manage_space_children_for_user(
    state: &AppState,
    space_id: &str,
) -> Result<bool, String> {
    let ac = get_authed_client(state).await?;
    let user_id = ac.client.user_id().ok_or("No user ID")?.to_owned();

    // Fetch m.room.power_levels from the space
    let pl_url = format!(
        "{}/_matrix/client/v3/rooms/{}/state/m.room.power_levels/",
        ac.homeserver,
        urlencoding::encode(space_id),
    );

    let resp = state
        .http_client
        .get(&pl_url)
        .timeout(Duration::from_secs(10))
        .bearer_auth(&ac.access_token)
        .send()
        .await
        .map_err(|e| {
            format!(
                "Failed to fetch power levels: {}",
                super::fmt_error_chain(&e)
            )
        })?;

    if !resp.status().is_success() {
        // If we can't read power levels, assume no permission
        return Ok(false);
    }

    let pl: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse power levels: {e}"))?;

    // Determine the required power level for m.space.child state events.
    // Check events["m.space.child"] first, then fall back to state_default (spec default 50).
    let required = pl
        .get("events")
        .and_then(|e| e.get("m.space.child"))
        .and_then(|v| v.as_i64())
        .unwrap_or_else(|| {
            pl.get("state_default")
                .and_then(|v| v.as_i64())
                .unwrap_or(50)
        });

    // Determine this user's power level.
    // Check users[user_id] first, then fall back to users_default (spec default 0).
    let user_id_str = user_id.to_string();
    let user_pl = pl
        .get("users")
        .and_then(|u| u.get(&user_id_str))
        .and_then(|v| v.as_i64())
        .unwrap_or_else(|| {
            pl.get("users_default")
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
        });

    Ok(user_pl >= required)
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

    let server_name = space_routing_server(&space_id, &ac)?;

    // Build initial state
    let mut initial_state: Vec<serde_json::Value> = Vec::new();

    // Link back to the parent space
    initial_state.push(serde_json::json!({
        "type": "m.space.parent",
        "state_key": space_id,
        "content": {
            "via": [server_name],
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

    // History visibility
    if let Some(hv) = &history_visibility {
        let valid = ["joined", "shared", "invited", "world_readable"];
        if valid.contains(&hv.as_str()) {
            initial_state.push(serde_json::json!({
                "type": "m.room.history_visibility",
                "state_key": "",
                "content": {
                    "history_visibility": hv,
                }
            }));
        }
    }

    // Build createRoom body
    let (preset, visibility) = match access {
        "public" => ("public_chat", "public"),
        _ => ("private_chat", "private"),
    };

    let mut body = serde_json::json!({
        "name": name,
        "preset": preset,
        "visibility": visibility,
        "initial_state": initial_state,
    });

    // Room versions that support restricted join rules (MSC3083).
    if access == "space_members" {
        body["room_version"] = serde_json::json!("10");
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
        server_name,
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
    room_type: Option<String>,
    room_alias: Option<String>,
    history_visibility: Option<String>,
    federate: bool,
    rss_feed: Option<RssFeedConfig>,
) -> Result<String, String> {
    let ac = get_authed_client(&state).await?;

    let mut initial_state: Vec<serde_json::Value> = Vec::new();

    let access = room_access.trim().to_ascii_lowercase();
    let access = match access.as_str() {
        "public" => "public",
        "invite" => "invite",
        _ => "private", // space_members or unknown: private chat, not in public directory
    };

    let (preset, visibility) = match access {
        "public" => ("public_chat", "public"),
        _ => ("private_chat", "private"),
    };

    if let Some(hv) = &history_visibility {
        let valid = ["joined", "shared", "invited", "world_readable"];
        if valid.contains(&hv.as_str()) {
            initial_state.push(serde_json::json!({
                "type": "m.room.history_visibility",
                "state_key": "",
                "content": {
                    "history_visibility": hv,
                }
            }));
        }
    }

    let mut body = serde_json::json!({
        "name": name,
        "preset": preset,
        "visibility": visibility,
        "initial_state": initial_state,
    });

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

    let server_name = parent_space_id
        .split(':')
        .nth(1)
        .unwrap_or("localhost")
        .to_string();

    // 1) Child points to parent (same shape as create_room_in_space / create_sub_space)
    let parent_state_url = format!(
        "{}/_matrix/client/v3/rooms/{}/state/m.space.parent/{}",
        ac.homeserver,
        urlencoding::encode(&child_room_id),
        urlencoding::encode(&parent_space_id),
    );

    let parent_content = serde_json::json!({
        "via": [server_name.clone()],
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
        &server_name,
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
        let created = create_space_child(
            &http,
            &server.home,
            "token",
            parent,
            "example.org",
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
            "example.org",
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
            "example.org",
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
}
