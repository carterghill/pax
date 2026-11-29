use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::{ruma::OwnedRoomId, RoomState};
use serde::{Deserialize, Serialize};
use tauri::State;

use super::{fmt_error_chain, get_authed_client};
use crate::AppState;

#[derive(Deserialize)]
struct HierarchyRoom {
    room_id: OwnedRoomId,
    name: Option<String>,
    room_type: Option<String>,
}

#[derive(Deserialize)]
struct Page {
    rooms: Vec<HierarchyRoom>,
    next_batch: Option<String>,
}

async fn direct_hierarchy(
    http: &reqwest::Client,
    homeserver: &str,
    token: &str,
    root: &str,
) -> Result<Vec<HierarchyRoom>, String> {
    let url = format!(
        "{}/_matrix/client/v1/rooms/{}/hierarchy",
        homeserver.trim_end_matches('/'),
        urlencoding::encode(root)
    );
    let mut rooms = Vec::new();
    let mut tokens = HashSet::new();
    let mut from = None;
    loop {
        let mut request = http
            .get(&url)
            .query(&[("limit", "200"), ("max_depth", "1")]);
        if let Some(cursor) = &from {
            request = request.query(&[("from", cursor)]);
        }
        let page: Page = request
            .bearer_auth(token)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .and_then(|res| res.error_for_status())
            .map_err(|e| {
                format!(
                    "Could not load the space hierarchy: {}",
                    fmt_error_chain(&e)
                )
            })?
            .json()
            .await
            .map_err(|e| format!("Invalid space hierarchy: {e}"))?;
        rooms.extend(page.rooms);
        let Some(next) = page.next_batch else { break };
        if !tokens.insert(next.clone()) {
            return Err("The homeserver repeated a space hierarchy page.".into());
        }
        from = Some(next);
    }
    if rooms.first().map(|room| room.room_id.as_str()) != Some(root) {
        return Err("The homeserver did not return the requested space.".into());
    }
    Ok(rooms)
}

// Servers can cap hierarchy depth. Page one level at a time and expand
// each visible subspace before changing any memberships.
async fn hierarchy(
    http: &reqwest::Client,
    homeserver: &str,
    token: &str,
    root: &str,
) -> Result<Vec<HierarchyRoom>, String> {
    let mut pending = vec![root.to_owned()];
    let mut seen = HashSet::new();
    let mut rooms = Vec::new();
    while let Some(space) = pending.pop() {
        for room in direct_hierarchy(http, homeserver, token, &space).await? {
            if seen.insert(room.room_id.clone()) {
                if room.room_id.as_str() != space && room.room_type.as_deref() == Some("m.space") {
                    pending.push(room.room_id.to_string());
                }
                rooms.push(room);
            }
        }
    }
    Ok(rooms)
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModerationAction {
    Kick,
    Ban,
    Unban,
}

impl ModerationAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Kick => "kick",
            Self::Ban => "ban",
            Self::Unban => "unban",
        }
    }
}

async fn moderate(
    http: &reqwest::Client,
    homeserver: &str,
    token: &str,
    root: &str,
    user: &str,
    action: ModerationAction,
) -> Result<(), String> {
    let rooms = hierarchy(http, homeserver, token, root).await?;
    let total = rooms.len();
    let mut failures = Vec::new();
    for room in rooms {
        if let Err(error) = super::members::room_membership_action(
            http,
            homeserver,
            token,
            room.room_id.as_str(),
            action.as_str(),
            user,
            None,
        )
        .await
        {
            let id = room.room_id;
            let label = room
                .name
                .map_or_else(|| id.to_string(), |name| format!("{name} ({id})"));
            failures.push(format!("{label}: {error}"));
        }
    }
    if failures.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Completed in {} of {total} rooms.\n{}",
        total - failures.len(),
        failures.join("\n")
    ))
}

#[tauri::command]
pub async fn moderate_space_tree(
    state: State<'_, Arc<AppState>>,
    space_id: String,
    user_id: String,
    action: ModerationAction,
) -> Result<(), String> {
    let ac = get_authed_client(&state).await?;
    moderate(
        &state.http_client,
        &ac.homeserver,
        &ac.access_token,
        &space_id,
        &user_id,
        action,
    )
    .await
}

fn leave_order(
    rooms: impl Iterator<Item = (String, bool)>,
    replacements: &HashMap<String, String>,
    histories: &HashMap<String, Vec<String>>,
) -> Vec<String> {
    let mut channels = Vec::new();
    let mut spaces = Vec::new();
    let mut seen = HashSet::new();
    for (id, is_space) in rooms {
        if is_space {
            spaces.push(id);
            continue;
        }
        let latest = replacements.get(&id).unwrap_or(&id);
        // Leaving an upgraded conversation also leaves its verified history,
        // including old versions that still have their own space child links.
        for room in histories
            .get(latest)
            .into_iter()
            .flatten()
            .chain(std::iter::once(latest))
        {
            if seen.insert(room.clone()) {
                channels.push(room.clone());
            }
        }
    }
    channels.extend(spaces.into_iter().rev());
    channels
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LeaveSpaceResult {
    left: Vec<String>,
    remaining: Vec<String>,
    error: Option<String>,
}

async fn leave_rooms(
    http: &reqwest::Client,
    ac: &super::AuthedClient,
    targets: Vec<String>,
) -> LeaveSpaceResult {
    let mut left = Vec::new();
    let mut rooms = targets.into_iter();
    while let Some(id) = rooms.next() {
        if let Err(error) = super::room_membership::leave_single_room(http, ac, &id).await {
            // A lost response can follow a successful leave. Sync can confirm
            // that membership before this request or a retry reports an error.
            if matrix_sdk::ruma::RoomId::parse(&id)
                .ok()
                .and_then(|id| ac.client.get_room(&id))
                .is_some_and(|room| room.state() == RoomState::Left)
            {
                left.push(id);
                continue;
            }
            let error = format!(
                "Left {} rooms this attempt. Could not leave {id}: {error}",
                left.len()
            );
            return LeaveSpaceResult {
                left,
                remaining: std::iter::once(id).chain(rooms).collect(),
                error: Some(error),
            };
        }
        left.push(id);
    }
    LeaveSpaceResult {
        left,
        remaining: Vec::new(),
        error: None,
    }
}

#[tauri::command]
pub async fn leave_space_tree(
    state: State<'_, Arc<AppState>>,
    space_id: String,
    remaining: Option<Vec<String>>,
) -> Result<LeaveSpaceResult, String> {
    let ac = get_authed_client(&state).await?;
    let _guard = state.room_upgrade_operation.lock().await;
    let targets = match remaining {
        // An earlier leave may already have removed the route to a pending room.
        Some(ids) => ids,
        None => {
            let rooms = hierarchy(
                &state.http_client,
                &ac.homeserver,
                &ac.access_token,
                &space_id,
            )
            .await?;
            let (replacements, histories) =
                super::room_upgrades::joined_upgrade_links(&ac.client).await;
            let memberships = rooms.into_iter().filter_map(|entry| {
                let room = ac.client.get_room(&entry.room_id)?;
                matches!(room.state(), RoomState::Joined | RoomState::Invited)
                    .then(|| (entry.room_id.to_string(), room.is_space()))
            });
            leave_order(memberships, &replacements, &histories)
        }
    };
    Ok(leave_rooms(&state.http_client, &ac, targets).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::pax_auth::tests::Server;
    use serde_json::json;

    const ROOT: &str = "!root:example.org";
    const SUB: &str = "!sub:example.org";
    const DEEP: &str = "!deep:example.org";
    const SHARED: &str = "!shared:example.org";
    const DESIGN: &str = "!design:example.org";
    const OTHER: &str = "!other:example.org";

    fn endpoint(id: &str) -> String {
        format!(
            "/_matrix/client/v1/rooms/{}/hierarchy?limit=200&max_depth=1",
            urlencoding::encode(id)
        )
    }

    #[tokio::test]
    async fn paginated_moderation_visits_each_room_once_and_reports_denials() {
        let server = Server::start().await;
        let page_two = format!("{}&from=next%2Bpage", endpoint(ROOT));
        {
            let mut state = server.state.lock().unwrap();
            state.route_overrides.insert(("GET".into(), endpoint(ROOT)), (200, json!({
                "rooms":[{"room_id":ROOT,"room_type":"m.space"},{"room_id":SHARED}], "next_batch":"next+page"
            })));
            state.route_overrides.insert(
                ("GET".into(), page_two),
                (
                    200,
                    json!({
                        "rooms":[{"room_id":SHARED},{"room_id":SUB,"room_type":"m.space"}]
                    }),
                ),
            );
            state.route_overrides.insert(("GET".into(), endpoint(SUB)), (200, json!({
                "rooms":[{"room_id":SUB,"room_type":"m.space"},{"room_id":DEEP,"room_type":"m.space"}]
            })));
            state.route_overrides.insert(("GET".into(), endpoint(DEEP)), (200, json!({
                "rooms":[{"room_id":DEEP,"room_type":"m.space"},{"room_id":ROOT,"room_type":"m.space"},{"room_id":SHARED},{"room_id":DESIGN,"name":"Design"},{"room_id":OTHER}]
            })));
            for id in [ROOT, SUB, SHARED, DEEP, DESIGN, OTHER] {
                let result = if id == DESIGN {
                    (403, json!({"error":"Forbidden"}))
                } else {
                    (200, json!({}))
                };
                state.route_overrides.insert(
                    ("POST".into(), format!("/_matrix/client/v3/rooms/{id}/ban")),
                    result,
                );
            }
        }
        let error = moderate(
            &reqwest::Client::new(),
            &server.home,
            "test",
            ROOT,
            "@target:example.org",
            ModerationAction::Ban,
        )
        .await
        .unwrap_err();
        assert!(
            error.contains("5 of 6")
                && error.contains("Design")
                && error.contains(DESIGN)
                && error.contains("403"),
            "{error}"
        );
        let state = server.state.lock().unwrap();
        let posts: Vec<_> = state
            .requests
            .iter()
            .filter(|(m, _, _)| m == "POST")
            .map(|(_, path, _)| path.clone())
            .collect();
        assert_eq!(
            posts,
            [ROOT, SHARED, SUB, DEEP, DESIGN, OTHER]
                .map(|id| format!("/_matrix/client/v3/rooms/{id}/ban"))
        );
    }

    #[tokio::test]
    async fn leaving_keeps_the_root_until_last_and_retries_only_outstanding_memberships() {
        use crate::commands::{
            auth::SavedSession,
            pax_auth::tests::{client_without_sync, TestDir, USER},
        };
        let server = Server::start().await;
        let dir = TestDir::new();
        let client = client_without_sync(
            &server.home,
            &dir.0,
            SavedSession {
                user_id: USER.into(),
                device_id: "ONE".into(),
                access_token: "test".into(),
                refresh_token: None,
            },
        )
        .await;
        let ac = super::super::AuthedClient {
            client,
            homeserver: server.home.clone(),
            access_token: "test".into(),
        };
        let targets = leave_order(
            [
                (ROOT, true),
                (SHARED, false),
                (SUB, true),
                (DESIGN, false),
                (DEEP, true),
            ]
            .map(|(id, space)| (id.to_owned(), space))
            .into_iter(),
            &HashMap::from([(SHARED.into(), DESIGN.into())]),
            &HashMap::from([(DESIGN.into(), vec![SHARED.into()])]),
        );
        assert_eq!(targets, [SHARED, DESIGN, DEEP, SUB, ROOT]);
        let path = |id: &str| format!("/_matrix/client/v3/rooms/{id}/leave");
        for id in &targets {
            let reply = if id == DESIGN {
                (503, json!({}))
            } else {
                (200, json!({}))
            };
            server
                .state
                .lock()
                .unwrap()
                .route_overrides
                .insert(("POST".into(), path(id)), reply);
        }
        let http = reqwest::Client::new();
        let first = leave_rooms(&http, &ac, targets).await;
        assert!(first.error.unwrap().contains(DESIGN));
        assert_eq!(first.left, [SHARED]);
        assert_eq!(first.remaining, [DESIGN, DEEP, SUB, ROOT]);
        server
            .state
            .lock()
            .unwrap()
            .route_overrides
            .insert(("POST".into(), path(DESIGN)), (200, json!({})));
        let second = leave_rooms(&http, &ac, first.remaining).await;
        assert_eq!(second.left, [DESIGN, DEEP, SUB, ROOT]);
        assert!(second.error.is_none() && second.remaining.is_empty());
        let state = server.state.lock().unwrap();
        let posts: Vec<_> = state
            .requests
            .iter()
            .filter(|(_, p, _)| p.ends_with("/leave"))
            .map(|(_, p, _)| p.clone())
            .collect();
        assert_eq!(posts, [SHARED, DESIGN, DESIGN, DEEP, SUB, ROOT].map(path));
    }

    #[tokio::test]
    async fn incomplete_or_repeated_hierarchy_pages_make_no_membership_writes() {
        let server = Server::start().await;
        let endpoint = endpoint(ROOT);
        let page = json!({"rooms":[{"room_id":ROOT}], "next_batch":"again"});
        server
            .state
            .lock()
            .unwrap()
            .route_overrides
            .insert(("GET".into(), endpoint.clone()), (200, page.clone()));
        for response in [(503, json!({})), (200, page)] {
            server
                .state
                .lock()
                .unwrap()
                .route_overrides
                .insert(("GET".into(), format!("{endpoint}&from=again")), response);
            assert!(moderate(
                &reqwest::Client::new(),
                &server.home,
                "test",
                ROOT,
                "@target:example.org",
                ModerationAction::Unban
            )
            .await
            .is_err());
        }
        assert!(server
            .state
            .lock()
            .unwrap()
            .requests
            .iter()
            .all(|(method, _, _)| method == "GET"));
    }
}
