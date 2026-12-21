use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures_util::stream::{self, StreamExt};
use matrix_sdk::{RoomDisplayName, RoomMemberships};
use tauri::State;

use crate::types::{RoomInfo, SpaceChildOrder};
use crate::AppState;
use super::presence::PresenceCache;

use crate::room_relationships::{
    index_parent_spaces, load_space_children, ParentSpaces, SpaceChildMeta, SpaceChildren,
};

/// Concurrent local space-child and summary reads; sequential was very slow with many spaces/rooms.
const GET_ROOMS_SPACE_CHILD_CONCURRENCY: usize = 16;
const GET_ROOMS_INFO_CONCURRENCY: usize = 24;

async fn read_joined_space_children(
    joined_rooms: &[matrix_sdk::Room],
) -> (SpaceChildren, HashSet<String>) {
    let mut children = SpaceChildren::new();
    let mut incomplete = HashSet::new();
    let spaces: Vec<_> = joined_rooms
        .iter()
        .filter(|room| room.is_space())
        .cloned()
        .collect();
    let reads = stream::iter(spaces)
        .map(|room| async move {
            let fully_synced = room.is_synced();
            let result = load_space_children(&room).await;
            (room.room_id().to_string(), fully_synced, result)
        })
        .buffer_unordered(GET_ROOMS_SPACE_CHILD_CONCURRENCY);
    futures_util::pin_mut!(reads);
    while let Some((space_id, fully_synced, result)) = reads.next().await {
        if !fully_synced || result.is_err() {
            incomplete.insert(space_id.clone());
        }
        match result {
            Ok(links) => {
                children.insert(space_id, links);
            }
            Err(error) => log::warn!("get_rooms: {error}"),
        }
    }
    (children, incomplete)
}

fn known_encryption(state: matrix_sdk::EncryptionState) -> Option<bool> {
    (!state.is_unknown()).then(|| state.is_encrypted())
}

async fn build_room_info(
    room: &matrix_sdk::Room,
    parents: &ParentSpaces,
    avatars: &Arc<crate::avatars::AvatarService>,
    presence: &PresenceCache,
    membership: &str,
    latest_event_ts: Option<u64>,
) -> RoomInfo {
    let room_id_str = room.room_id().to_string();

    let mut parent_space_ids: Vec<String> = Vec::new();
    let mut space_child_orders: HashMap<String, SpaceChildOrder> = HashMap::new();
    if let Some(spaces) = parents.get(&room_id_str) {
        for (space_id, meta) in spaces {
            parent_space_ids.push(space_id.clone());
            space_child_orders.insert(
                space_id.clone(),
                SpaceChildOrder {
                    order: meta.order.clone(),
                    origin_server_ts: meta.origin_server_ts,
                },
            );
        }
    }

    let room_type_str = room.room_type().map(|rt| rt.to_string());
    let rss_state = room
        .get_state_event(super::rss::RSS_FEED_EVENT.into(), "")
        .await
        .ok()
        .flatten()
        .and_then(|event| {
            use matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState;
            let value = match event {
                RawAnySyncOrStrippedState::Sync(raw) => raw.deserialize_as::<serde_json::Value>(),
                RawAnySyncOrStrippedState::Stripped(raw) => {
                    raw.deserialize_as::<serde_json::Value>()
                }
            };
            value.ok()
        });
    let rss_content = rss_state.as_ref().and_then(|event| event.get("content"));
    let rss_provider =
        rss_content.and_then(|content| super::rss::RssRoomProvider::from_state_content(content).ok());
    let is_rss = rss_provider.is_some();
    let topic = room.topic();

    let explicit_name = room.name();
    let has_explicit_name = explicit_name
        .as_ref()
        .is_some_and(|name| !name.trim().is_empty());
    let mut name = explicit_name.unwrap_or_else(|| "Unnamed".to_string());
    let mut avatar_url = avatars.cached(room.avatar_url().as_deref()).await;
    let mut dm_peer_user_id: Option<String> = None;
    let mut dm_peer_presence: Option<String> = None;
    let mut dm_peer_status_msg: Option<String> = None;

    let (is_direct, peer) = direct_chat_summary(room, avatars, presence).await;
    let direct_target_user_id = if is_direct {
        let targets = room.direct_targets();
        if targets.len() == 1 {
            targets.into_iter().next()
                .and_then(|target| target.into_user_id())
                .map(|user_id| user_id.to_string())
        } else {
            None
        }
    } else {
        None
    };
    if let Some((dname, dav, pid, pres, smsg)) = peer {
        name = dname;
        avatar_url = dav;
        dm_peer_user_id = Some(pid);
        dm_peer_presence = Some(pres);
        dm_peer_status_msg = smsg;
    } else if is_direct && !has_explicit_name {
        name = direct_chat_display_name(room).await.unwrap_or(name);
    }

    let join_rule = room.join_rule().and_then(|rule| {
        use matrix_sdk::ruma::events::room::join_rules::JoinRule;
        match rule {
            JoinRule::Public => Some("public".to_string()),
            JoinRule::Invite => Some("invite".to_string()),
            JoinRule::Knock => Some("knock".to_string()),
            JoinRule::Restricted(_) => Some("restricted".to_string()),
            JoinRule::KnockRestricted(_) => Some("knock_restricted".to_string()),
            JoinRule::Private => Some("private".to_string()),
            _ => None,
        }
    });

    RoomInfo {
        id: room_id_str,
        name,
        has_explicit_name,
        avatar_url,
        is_space: room.is_space(),
        is_encrypted: known_encryption(room.encryption_state()),
        join_rule,
        parent_space_ids,
        space_children_incomplete: false,
        space_child_orders,
        room_type: room_type_str,
        is_rss,
        rss_provider,
        topic,
        membership: membership.to_string(),
        replacement_room_id: None,
        history_room_ids: Vec::new(),
        upgrade_pending: !room.is_space() && room.is_tombstoned(),
        is_direct,
        direct_target_user_id,
        group_avatar_user_ids: if is_direct
            && dm_peer_user_id.is_none()
            && room.state() == matrix_sdk::RoomState::Joined
        {
            let mut ids: Vec<_> = room
                .members_no_sync(RoomMemberships::JOIN | RoomMemberships::INVITE)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|m| m.user_id() != room.own_user_id())
                .map(|m| m.user_id().to_string())
                .collect();
            ids.sort();
            ids.truncate(2);
            ids
        } else {
            Vec::new()
        },
        dm_peer_user_id,
        dm_peer_presence,
        dm_peer_status_msg,
        is_favorite: room.is_favourite(),
        latest_event_ts,
    }
}

type DmPeerSummary = (String, Option<String>, String, String, Option<String>);

pub(super) async fn direct_chat_summary(
    room: &matrix_sdk::Room,
    avatars: &Arc<crate::avatars::AvatarService>,
    presence: &PresenceCache,
) -> (bool, Option<DmPeerSummary>) {
    if super::direct_messages::is_group_dm(room) {
        return (true, None);
    }
    if room.is_space() || !room.is_direct().await.unwrap_or(false) {
        return (false, None);
    }
    (true, dm_one_to_one_peer_summary(room, avatars, presence).await)
}

pub(super) async fn direct_chat_display_name(room: &matrix_sdk::Room) -> Option<String> {
    let display = room.display_name().await.ok()?;
    (!matches!(display, RoomDisplayName::Empty))
        .then(|| display.to_string())
        .filter(|name| !name.trim().is_empty())
}

/// Peer-specific display for conversations with exactly one other person.
async fn dm_one_to_one_peer_summary(
    room: &matrix_sdk::Room,
    avatars: &Arc<crate::avatars::AvatarService>,
    presence: &PresenceCache,
) -> Option<DmPeerSummary> {
    if room.active_members_count() > 2 || room.direct_targets_length() > 1 {
        return None;
    }
    let client = room.client();
    let me = client.user_id()?;
    // Include invited members so 1:1 DMs still resolve the peer before they accept (we're joined, they're invited).
    let members = room
        .members_no_sync(RoomMemberships::JOIN | RoomMemberships::INVITE)
        .await
        .ok()?;
    let mut others = members.into_iter().filter(|m| m.user_id() != me);
    let m = others.next()?;
    if others.next().is_some()
        || room.direct_targets().iter().any(|target| {
            target.as_user_id().is_some_and(|target| target != m.user_id())
        })
    {
        return None;
    }
    let peer_id = m.user_id().to_string();
    let display = m
        .display_name()
        .map(|s| s.to_string())
        .unwrap_or_else(|| peer_id.clone());
    let avatar = avatars.cached(m.avatar_url()).await;
    let (presence, status_msg) = presence.display_presence(m.user_id(), me);
    Some((display, avatar, peer_id, presence, status_msg))
}

#[tauri::command]
pub async fn get_rooms(state: State<'_, Arc<AppState>>) -> Result<Vec<RoomInfo>, String> {
    let client = super::get_client(&state).await?;

    let joined_rooms = client.joined_rooms();
    let invited_rooms = client.invited_rooms();
    let ignored = state.ignored_users.users(&client).await;
    let avatars = state.avatars.clone();
    let presence = state.presence.clone();

    let (mut space_children, incomplete_spaces) = read_joined_space_children(&joined_rooms).await;

    // Do not call the federating hierarchy API from the passive room-list path.
    // `get_rooms` is used to keep the sidebars fresh; it should project the
    // local sync store only. Explicit space browsing (`get_space_info`) may
    // federate for discoverable, unjoined children, but an idle client must not
    // repeatedly ask the homeserver to resolve every remote space tree.

    // Flatten through non-joined intermediate sub-spaces.  Matrix allows
    // a space tree where the user has joined a top-level space and a
    // deeply-nested sub-space but NOT the intermediate levels.  The
    // sidebar groups rooms by *joined* parent, so we propagate each
    // joined space's children transitively through any non-joined
    // intermediate sub-spaces.  This ensures a room whose direct parent
    // is a non-joined intermediate still gets the joined ancestor in its
    // `parent_space_ids`.
    {
        let joined_space_ids: HashSet<String> = joined_rooms
            .iter()
            .filter(|r| r.is_space())
            .map(|r| r.room_id().to_string())
            .collect();

        let mut additions: Vec<(String, Vec<SpaceChildMeta>)> = Vec::new();

        for space_id in joined_space_ids.iter() {
            let mut extra: Vec<SpaceChildMeta> = Vec::new();
            let mut queue: Vec<String> = Vec::new();
            let mut visited = HashSet::new();
            visited.insert(space_id.clone());

            if let Some(direct) = space_children.get(space_id) {
                for child in direct {
                    if !joined_space_ids.contains(&child.child_id)
                        && space_children.contains_key(&child.child_id)
                    {
                        queue.push(child.child_id.clone());
                    }
                }
            }

            while let Some(non_joined) = queue.pop() {
                if !visited.insert(non_joined.clone()) {
                    continue;
                }
                if let Some(children) = space_children.get(&non_joined) {
                    for child in children {
                        extra.push(child.clone());
                        if !joined_space_ids.contains(&child.child_id)
                            && space_children.contains_key(&child.child_id)
                        {
                            queue.push(child.child_id.clone());
                        }
                    }
                }
            }

            if !extra.is_empty() {
                additions.push((space_id.clone(), extra));
            }
        }

        let mut flattened = 0usize;
        for (space_id, extra) in additions {
            let entry = space_children.entry(space_id).or_default();
            let existing: HashSet<String> = entry.iter().map(|c| c.child_id.clone()).collect();
            for child in extra {
                if !existing.contains(&child.child_id) {
                    entry.push(child);
                    flattened += 1;
                }
            }
        }
        if flattened > 0 {
            log::info!(
                "get_rooms: flattened {} children through non-joined intermediate spaces",
                flattened
            );
        }
    }

    let parent_spaces = Arc::new(index_parent_spaces(&space_children));

    let activity = super::room_recency::stored_times(&client).await.unwrap_or_else(|error| {
        log::warn!("Could not read room activity: {error}");
        Default::default()
    });

    // Joined rooms: project cached metadata, preserving sidebar order via index sort.
    let mut joined_parts: Vec<(usize, RoomInfo)> =
        stream::iter(joined_rooms.into_iter().enumerate().map(|(idx, room)| {
            let latest_event_ts = activity.get(room.room_id()).copied();
            let sc = parent_spaces.clone();
            let ac = avatars.clone();
            let presence = presence.clone();
            async move {
                let info = build_room_info(&room, &sc, &ac, &presence, "joined", latest_event_ts).await;
                (idx, info)
            }
        }))
        .buffer_unordered(GET_ROOMS_INFO_CONCURRENCY)
        .collect()
        .await;

    joined_parts.sort_by_key(|(i, _)| *i);
    let mut room_list: Vec<RoomInfo> = joined_parts.into_iter().map(|(_, r)| r).collect();

    // Invited rooms (same pattern).
    let mut invited_parts: Vec<(usize, RoomInfo)> =
        stream::iter(invited_rooms.into_iter().enumerate().map(|(idx, room)| {
            let ignored = ignored.clone();
            let latest_event_ts = activity.get(room.room_id()).copied();
            let sc = parent_spaces.clone();
            let ac = avatars.clone();
            let presence = presence.clone();
            async move {
                if !ignored.is_empty()
                    && room.get_member_no_sync(room.own_user_id()).await.ok().flatten()
                        .is_some_and(|invitee| ignored.contains(invitee.event().sender()))
                {
                    return None;
                }
                let info = build_room_info(&room, &sc, &ac, &presence, "invited", latest_event_ts).await;
                Some((idx, info))
            }
        }))
        .buffer_unordered(GET_ROOMS_INFO_CONCURRENCY)
        .filter_map(std::future::ready)
        .collect()
        .await;

    invited_parts.sort_by_key(|(i, _)| *i);
    room_list.extend(invited_parts.into_iter().map(|(_, r)| r));

    let (mut replacements, mut histories) = super::room_upgrades::joined_upgrade_links(&client).await;
    for room in &mut room_list {
        room.space_children_incomplete = incomplete_spaces.contains(&room.id);
        room.replacement_room_id = replacements.remove(&room.id);
        room.history_room_ids = histories.remove(&room.id).unwrap_or_default();
    }

    Ok(room_list)
}

#[tauri::command]
pub async fn current_homeserver(state: State<'_, Arc<AppState>>) -> Result<String, String> {
    let client = super::get_client(&state).await?;
    Ok(client.homeserver().to_string())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::commands::{
        auth::SavedSession,
        pax_auth::tests::{client, client_without_sync, Server, TestDir, USER},
    };
    use matrix_sdk::ruma::RoomId;
    use serde_json::{json, Value};

    #[test]
    fn unknown_room_encryption_does_not_authorize_external_previews() {
        use matrix_sdk::EncryptionState;
        assert_eq!(known_encryption(EncryptionState::Unknown), None);
        assert_eq!(known_encryption(EncryptionState::Encrypted), Some(true));
        assert_eq!(known_encryption(EncryptionState::NotEncrypted), Some(false));
    }

    pub(crate) fn joined_room(members: &[(&str, &str)]) -> Value {
        let mut state = vec![json!({
            "type": "m.room.create", "sender": USER, "state_key": "",
            "event_id": "$create", "origin_server_ts": 1,
            "content": {"creator": USER, "room_version": "10"}
        })];
        state.extend(members.iter().enumerate().map(|(index, (id, name))| json!({
            "type": "m.room.member", "sender": id, "state_key": id,
            "event_id": format!("$member{index}"), "origin_server_ts": index + 2,
            "content": {"membership": "join", "displayname": name}
        })));
        json!({
            "state": {"events": state},
            "summary": {"m.joined_member_count": members.len()}
        })
    }

    #[tokio::test]
    async fn sidebar_reads_follow_synced_child_removal_and_space_membership() {
        const SPACE: &str = "!projects:example.org";
        const CHILD: &str = "!design:example.org";
        let server = Server::start().await;
        let sync = |batch: &str, rooms: Value| {
            server.state.lock().unwrap().route_overrides.insert(
                ("GET".into(), "/_matrix/client/v3/sync".into()),
                (200, json!({ "next_batch": batch, "rooms": rooms })),
            );
        };
        let child_event = |id: &str, content: Value| {
            json!({
                "type": "m.space.child", "state_key": CHILD, "sender": USER,
                "event_id": id, "origin_server_ts": 3, "content": content,
            })
        };
        let mut space = joined_room(&[(USER, "Alice")]);
        let events = space["state"]["events"].as_array_mut().unwrap();
        events[0]["content"]["type"] = json!("m.space");
        events.push(child_event(
            "$link",
            json!({"via":["example.org"], "order":"a"}),
        ));
        sync(
            "s1",
            json!({"join": {SPACE: space, CHILD: joined_room(&[(USER, "Alice")])}}),
        );
        let dir = TestDir::new();
        let session = || SavedSession {
            user_id: USER.into(),
            device_id: "TEST".into(),
            access_token: "token".into(),
            refresh_token: None,
        };
        let sdk = client(&server.home, &dir.0, session()).await;
        let mut space_sync = crate::room_relationships::SpaceChildSync::default();
        let (links, incomplete) = read_joined_space_children(&sdk.joined_rooms()).await;
        assert!(incomplete.is_empty());
        assert_eq!(links[SPACE][0].child_id, CHILD);

        sync(
            "s2",
            json!({"join": {SPACE: {"timeline": {"events": [child_event("$unlink", json!({}))]}}}}),
        );
        let (_, removed) = space_sync
            .sync_once(&sdk, Default::default())
            .await
            .unwrap();
        assert!(removed.contains(CHILD));
        let (links, incomplete) = read_joined_space_children(&sdk.joined_rooms()).await;
        assert!(incomplete.is_empty() && links[SPACE].is_empty());

        sync(
            "s3",
            json!({"join": {SPACE: {"state":{"events":[child_event("$older-unlink", json!({}))]},
            "timeline": {"events": [child_event("$relink", json!({"via":["example.org"]}))]}}}}),
        );
        let (_, removed) = space_sync
            .sync_once(&sdk, Default::default())
            .await
            .unwrap();
        assert!(removed.is_empty());
        assert_eq!(
            read_joined_space_children(&sdk.joined_rooms()).await.0[SPACE][0].child_id,
            CHILD
        );
        sync(
            "sa",
            json!({"join": {SPACE: {"state_after":{"events":[]},
            "timeline": {"events":[child_event("$historical-unlink", json!({}))]}}}}),
        );
        let (_, removed) = space_sync
            .sync_once(&sdk, Default::default())
            .await
            .unwrap();
        assert!(removed.is_empty());
        assert_eq!(
            read_joined_space_children(&sdk.joined_rooms()).await.0[SPACE][0].child_id,
            CHILD
        );

        // An older Pax installation consumed this unlink and persisted its
        // sync token. The homeserver can now return the same token on reopen.
        sync(
            "old",
            json!({"join": {SPACE: {"state_after":{"events":[child_event("$missed", json!({"via":null}))]}}}}),
        );
        sdk.sync_once(Default::default()).await.unwrap();
        // 0.21 now saves the unlink. Recreate the stale 0.16 store explicitly,
        // while keeping the old sync cursor to exercise recovery on restart.
        let (links, incomplete) = read_joined_space_children(&sdk.joined_rooms()).await;
        assert!(incomplete.is_empty() && links[SPACE].is_empty());
        let previous: matrix_sdk::ruma::serde::Raw<matrix_sdk::ruma::events::AnySyncStateEvent> =
            serde_json::from_value(child_event("$relink", json!({"via":["example.org"]}))).unwrap();
        let mut stale = matrix_sdk::StateChanges::default();
        stale.add_state_event(
            &RoomId::parse(SPACE).unwrap(),
            previous.deserialize().unwrap(),
            previous,
        );
        sdk.state_store().save_changes(&stale).await.unwrap();
        assert_eq!(
            read_joined_space_children(&sdk.joined_rooms()).await.0[SPACE].len(),
            1
        );
        drop(sdk);
        let sdk = client_without_sync(&server.home, &dir.0, session()).await;
        let mut space_sync = crate::room_relationships::SpaceChildSync::default();
        let (_, removed) = space_sync
            .sync_once(&sdk, Default::default())
            .await
            .unwrap();
        assert!(removed.contains(CHILD));
        assert!(read_joined_space_children(&sdk.joined_rooms()).await.0[SPACE].is_empty());
        drop(sdk);
        let sdk = client_without_sync(&server.home, &dir.0, session()).await;
        assert!(read_joined_space_children(&sdk.joined_rooms()).await.0[SPACE].is_empty());
        let mut space_sync = crate::room_relationships::SpaceChildSync::default();
        let sync_requests = || {
            server
                .state
                .lock()
                .unwrap()
                .requests
                .iter()
                .filter(|(_, path, _)| path == "/_matrix/client/v3/sync")
                .count()
        };
        let before = sync_requests();
        sync(
            "s4",
            json!({"leave": {SPACE: {"timeline": {"events": [{
                "type":"m.room.member", "state_key":USER, "sender":USER, "event_id":"$left",
                "origin_server_ts":4, "content":{"membership":"leave"}
            }]}}}}),
        );
        space_sync
            .sync_once(&sdk, Default::default())
            .await
            .unwrap();
        assert_eq!(
            sync_requests() - before,
            1,
            "a warm restart only needs the regular sync"
        );
        let joined = sdk.joined_rooms();
        assert!(joined.iter().any(|room| room.room_id().as_str() == CHILD));
        let (links, incomplete) = read_joined_space_children(&joined).await;
        assert!(!links.contains_key(SPACE) && !incomplete.contains(SPACE));
    }

    #[tokio::test]
    async fn direct_chat_marker_controls_classification_independently_of_members() {
        let bob = "@bob:remote.example";
        let regular_room = "!regular:example.org";
        let pair_chat = "!pair:example.org";
        let group_chat = "!group:example.org";
        let pair = [(USER, "Alice"), (bob, "Bob")];
        let group = [(USER, "Alice"), (bob, "Bob"), ("@bot:example.org", "Bot")];
        let server = Server::start().await;
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), "/_matrix/client/v3/sync".into()),
            (200, json!({
                "next_batch": "s1",
                "rooms": {"join": {
                    regular_room: joined_room(&pair),
                    pair_chat: joined_room(&pair),
                    group_chat: joined_room(&group)
                }},
                "account_data": {"events": [{
                    "type": "m.direct", "content": {bob: [pair_chat, group_chat]}
                }]}
            })),
        );
        let dir = TestDir::new();
        let sdk = client(
            &server.home,
            &dir.0.join("matrix"),
            SavedSession {
                user_id: USER.into(),
                device_id: "TEST".into(),
                access_token: "token".into(),
                refresh_token: None,
            },
        ).await;
        let files = Arc::new(crate::file_cache::FileCache::new());
        let avatars = Arc::new(crate::avatars::AvatarService::new(files));
        let parents = ParentSpaces::default();
        let presence = PresenceCache::default();

        for (id, expected_direct, expected_peer) in [
            (regular_room, false, None),
            (pair_chat, true, Some(bob)),
            (group_chat, true, None),
        ] {
            let room = sdk.get_room(&RoomId::parse(id).unwrap()).unwrap();
            let info = build_room_info(&room, &parents, &avatars, &presence, "joined", None).await;
            assert_eq!(info.is_direct, expected_direct, "{id}");
            assert_eq!(info.dm_peer_user_id.as_deref(), expected_peer, "{id}");
            assert_eq!(info.dm_peer_presence.as_deref(), expected_peer.map(|_| "remote"), "{id}");
            assert_eq!(info.direct_target_user_id.as_deref(), expected_direct.then_some(bob), "{id}");
        }
    }
}
