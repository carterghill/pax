//! A direct-chat mapping is a search hint. Only the active roster tells us who
//! would receive a message, and it can change while the composer is open.

use std::{collections::HashSet, sync::Arc, time::Duration};

use matrix_sdk::{
    config::RequestConfig,
    ruma::{
        api::client::{membership::get_member_events, room::create_room::v3 as create_room},
        events::room::member::{MembershipState, SyncRoomMemberEvent},
        OwnedUserId, UserId,
    },
    Client, Room, RoomMemberships, RoomState,
};
use tauri::State;

use super::{fmt_error_chain, get_client};
use crate::AppState;

const UNVERIFIED: &str =
    "Couldn't verify who's in this conversation. Nothing was sent. Please try again.";

// Keep group identity even when only the creator and one other user remain.
pub(super) const GROUP_DM_TYPE: &str = "chat.pax.group_dm";

pub(super) fn is_group_dm(room: &Room) -> bool {
    room.room_type().is_some_and(|t| t.as_str() == GROUP_DM_TYPE)
}

#[tauri::command]
pub async fn create_group_dm(
    state: State<'_, Arc<AppState>>,
    recipients: Vec<OwnedUserId>,
    name: Option<String>,
) -> Result<String, String> {
    let client = get_client(&state).await?;
    let me = client.user_id().ok_or("Not logged in")?;
    let request = group_request(me, recipients, name)?;
    client
        .create_room(request)
        .await
        .map(|room| room.room_id().to_string())
        .map_err(|e| format!("Failed to create group chat: {}", fmt_error_chain(&e)))
}

fn group_request(
    me: &UserId,
    recipients: Vec<OwnedUserId>,
    name: Option<String>,
) -> Result<create_room::Request, String> {
    use matrix_sdk::ruma::{
        events::{room::encryption::RoomEncryptionEventContent, InitialStateEvent},
        serde::Raw,
    };

    if recipients.len() < 2
        || recipients.iter().any(|id| id == me)
        || recipients.iter().collect::<HashSet<_>>().len() != recipients.len()
    {
        return Err("Select at least two different people besides yourself.".into());
    }

    let mut content = create_room::CreationContent::new();
    content.room_type = Some(GROUP_DM_TYPE.into());
    let mut request = create_room::Request::new();
    request.creation_content = Some(Raw::new(&content).map_err(|e| e.to_string())?);
    request.name = name.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    request.is_direct = true;
    request.invite = recipients;
    request.preset = Some(create_room::RoomPreset::PrivateChat);
    request.initial_state = vec![InitialStateEvent::with_empty_state_key(
        RoomEncryptionEventContent::with_recommended_defaults(),
    )
    .to_raw_any()];
    Ok(request)
}

fn eligible_room(room: &Room) -> bool {
    room.state() == RoomState::Joined
        && !room.is_space()
        && !is_group_dm(room)
        && !room.is_tombstoned()
        && !room
            .room_type()
            .is_some_and(|t| t.as_str() == crate::voice_presence::VOICE_ROOM_TYPE)
        && room.active_members_count() <= 2
}

async fn matches_recipient(room: &Room, peer: &UserId) -> Result<bool, String> {
    let me = room.own_user_id();
    if me == peer || !eligible_room(room) {
        return Ok(false);
    }

    // sync_members() can return immediately from the cache. Ask for current
    // state, including invitations, even if the SDK considers it fully synced.
    let mut request = get_member_events::v3::Request::new(room.room_id().to_owned());
    request.not_membership = Some(MembershipState::Leave);
    let response = room
        .client()
        .send(request)
        .with_request_config(
            RequestConfig::new()
                .timeout(Duration::from_secs(8))
                .disable_retry(),
        )
        .await
        .map_err(|_| UNVERIFIED)?;
    let mut seen = HashSet::new();
    let (mut joined, mut found_peer) = (false, false);
    for raw in response.chunk {
        let event = raw
            .deserialize_as::<SyncRoomMemberEvent>()
            .map_err(|_| UNVERIFIED)?;
        let user = event.state_key();
        if !seen.insert(user.to_owned()) {
            return Err(UNVERIFIED.into());
        }
        match event.membership() {
            MembershipState::Join if user == me => joined = true,
            MembershipState::Join | MembershipState::Invite if user == peer => found_peer = true,
            MembershipState::Join | MembershipState::Invite => return Ok(false),
            MembershipState::Leave | MembershipState::Ban | MembershipState::Knock => {}
            _ => return Err(UNVERIFIED.into()),
        }
    }
    if !joined {
        return Err(UNVERIFIED.into());
    }
    if !found_peer {
        return Ok(false);
    }

    // Sync may have learned of another member during the request. An incomplete
    // cache (e.g. immediately after create_dm) is fine, a conflicting one isn't.
    let active = room
        .members_no_sync(RoomMemberships::JOIN | RoomMemberships::INVITE)
        .await
        .map_err(|_| UNVERIFIED)?;
    Ok(eligible_room(room)
        && active
            .iter()
            .all(|m| m.user_id() == me || m.user_id() == peer))
}

async fn find_existing(client: &Client, peer: &UserId) -> Result<Option<Room>, String> {
    let mut unverified = false;
    for room in client.joined_rooms() {
        let targets = room.direct_targets();
        if targets.len() != 1 || targets.iter().next().and_then(|t| t.as_user_id()) != Some(peer) {
            continue;
        }
        match matches_recipient(&room, peer).await {
            Ok(true) => return Ok(Some(room)),
            Ok(false) => {}
            Err(_) => unverified = true,
        }
    }
    if unverified {
        return Err(UNVERIFIED.into());
    }
    Ok(None)
}

#[tauri::command]
pub async fn find_direct_message_room(
    state: State<'_, Arc<AppState>>,
    peer_user_id: OwnedUserId,
) -> Result<Option<String>, String> {
    let client = get_client(&state).await?;
    Ok(find_existing(&client, &peer_user_id)
        .await?
        .map(|r| r.room_id().to_string()))
}

pub(super) async fn first_message_room(client: &Client, peer: &UserId) -> Result<Room, String> {
    if client.user_id().ok_or("Not logged in")? == peer {
        return Err("You cannot message yourself.".into());
    }
    if let Some(room) = find_existing(client, peer).await? {
        return Ok(room);
    }
    let room = client
        .create_dm(peer)
        .await
        .map_err(|e| format!("Failed to create direct message: {}", fmt_error_chain(&e)))?;
    // The m.direct update can lag creation. Check that the invite actually succeeded.
    ensure_recipient(&room, Some(peer)).await?;
    Ok(room)
}

pub(super) async fn ensure_recipient(room: &Room, expected: Option<&UserId>) -> Result<(), String> {
    if let Some(peer) = expected {
        if !matches_recipient(room, peer).await? {
            return Err(format!(
                "This room is no longer a one-to-one chat with {peer}. Nothing was sent. Start a new message from their profile."
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        auth::SavedSession,
        pax_auth::tests::{client, Server, TestDir, USER},
        room_listing::tests::joined_room,
    };
    use serde_json::{json, Value};

    const BOB: &str = "@bob:example.org";
    const EVE: &str = "@eve:example.org";
    const OLD: &str = "!old:example.org";
    const PAIR: &str = "!pair:example.org";

    async fn setup(server: &Server, dir: &TestDir, rooms: Value) -> Client {
        let mapped = rooms.as_object().unwrap().keys().collect::<Vec<_>>();
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), "/_matrix/client/v3/sync".into()),
            (
                200,
                json!({
                    "next_batch": "s1",
                    "rooms": {"join": rooms},
                    "account_data": {"events": [{"type": "m.direct", "content": {BOB: mapped}}]}
                }),
            ),
        );
        client(
            &server.home,
            &dir.0.join("matrix"),
            SavedSession {
                user_id: USER.into(),
                device_id: "TEST".into(),
                access_token: "token".into(),
                refresh_token: None,
            },
        )
        .await
    }

    fn roster(server: &Server, room: &str, members: &[(&str, &str)]) {
        let events: Vec<_> = members
            .iter()
            .enumerate()
            .map(|(i, (id, membership))| {
                json!({
                    "type": "m.room.member", "room_id": room, "sender": USER, "state_key": id,
                    "event_id": format!("$event{i}"), "origin_server_ts": i + 1,
                    "content": {"membership": membership}
                })
            })
            .collect();
        server.state.lock().unwrap().route_overrides.insert(
            (
                "GET".into(),
                format!("/_matrix/client/v3/rooms/{room}/members"),
            ),
            (200, json!({"chunk": events})),
        );
    }

    #[test]
    fn group_requests_require_distinct_peers_and_enable_encryption() {
        let me = UserId::parse(USER).unwrap();
        let bob = UserId::parse(BOB).unwrap();
        let eve = UserId::parse(EVE).unwrap();
        for invalid in [
            vec![bob.clone()],
            vec![bob.clone(), bob.clone()],
            vec![bob.clone(), me.clone()],
        ] {
            assert!(group_request(&me, invalid, None).is_err());
        }
        let peers = vec![bob, eve];
        let request = group_request(&me, peers.clone(), Some(" Friends ".into())).unwrap();
        assert!(request.is_direct);
        assert_eq!(request.invite, peers);
        assert_eq!(request.name.as_deref(), Some("Friends"));
        assert_eq!(request.preset, Some(create_room::RoomPreset::PrivateChat));
        let encryption: Value = request.initial_state[0].deserialize_as().unwrap();
        assert_eq!(encryption["type"], "m.room.encryption");
        assert_eq!(encryption["content"]["algorithm"], "m.megolm.v1.aes-sha2");
        let creation: Value = request.creation_content.unwrap().deserialize_as().unwrap();
        assert_eq!(creation["type"], GROUP_DM_TYPE);
    }

    #[tokio::test]
    async fn group_with_only_two_remaining_members_is_never_reused_as_a_pair() {
        let server = Server::start().await;
        let dir = TestDir::new();
        let mut group = joined_room(&[(USER, "Alice"), (BOB, "Bob")]);
        group["state"]["events"][0]["content"]["type"] = json!(GROUP_DM_TYPE);
        let sdk = setup(&server, &dir, json!({ OLD: group })).await;
        roster(&server, OLD, &[(USER, "join"), (BOB, "join")]);
        let bob = UserId::parse(BOB).unwrap();
        assert!(is_group_dm(&sdk.joined_rooms()[0]));
        assert!(find_existing(&sdk, &bob).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn prefers_an_exact_pair_over_a_group_with_one_direct_target() {
        let server = Server::start().await;
        let dir = TestDir::new();
        let sdk = setup(
            &server,
            &dir,
            json!({
                OLD: joined_room(&[(USER, "Alice"), (BOB, "Bob"), (EVE, "Eve")]),
                PAIR: joined_room(&[(USER, "Alice"), (BOB, "Bob")]),
            }),
        )
        .await;
        let bob = UserId::parse(BOB).unwrap();
        roster(
            &server,
            PAIR,
            &[(USER, "join"), (BOB, "join"), (EVE, "leave")],
        );
        assert_eq!(
            first_message_room(&sdk, &bob)
                .await
                .unwrap()
                .room_id()
                .as_str(),
            PAIR
        );
        let other = UserId::parse("@Bob:example.org").unwrap();
        assert!(find_existing(&sdk, &other).await.unwrap().is_none());
        roster(&server, PAIR, &[(USER, "join"), (EVE, "join")]);
        assert!(find_existing(&sdk, &bob).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn rechecks_stale_roster_before_sending_without_redirecting_the_draft() {
        let server = Server::start().await;
        let dir = TestDir::new();
        let sdk = setup(
            &server,
            &dir,
            json!({
                OLD: joined_room(&[(USER, "Alice"), (BOB, "Bob")]),
            }),
        )
        .await;
        let bob = UserId::parse(BOB).unwrap();
        roster(&server, OLD, &[(USER, "join"), (BOB, "invite")]);
        let selected = find_existing(&sdk, &bob).await.unwrap().unwrap();

        for change in ["invite", "join"] {
            roster(
                &server,
                OLD,
                &[(USER, "join"), (BOB, "join"), (EVE, change)],
            );
            assert!(ensure_recipient(&selected, Some(&bob)).await.is_err());
            assert!(find_existing(&sdk, &bob).await.unwrap().is_none());
            // A user opening the group directly can still post to it.
            ensure_recipient(&selected, None).await.unwrap();
        }
        roster(
            &server,
            OLD,
            &[(USER, "join"), ("@Bob:example.org", "join")],
        );
        assert!(ensure_recipient(&selected, Some(&bob)).await.is_err());
        roster(
            &server,
            OLD,
            &[(USER, "join"), (BOB, "join"), (BOB, "leave")],
        );
        assert!(ensure_recipient(&selected, Some(&bob)).await.is_err());
        roster(&server, OLD, &[(USER, "leave"), (BOB, "join")]);
        assert!(ensure_recipient(&selected, Some(&bob)).await.is_err());
        roster(
            &server,
            OLD,
            &[(USER, "join"), (BOB, "join"), (EVE, "unknown")],
        );
        assert!(ensure_recipient(&selected, Some(&bob)).await.is_err());
        server.state.lock().unwrap().route_overrides.insert(
            (
                "GET".into(),
                format!("/_matrix/client/v3/rooms/{OLD}/members"),
            ),
            (503, json!({"errcode": "M_UNKNOWN", "error": "unavailable"})),
        );
        assert!(ensure_recipient(&selected, Some(&bob)).await.is_err());
        assert!(first_message_room(&sdk, &bob).await.is_err());
        assert!(!server
            .state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|(_, path, _)| path.ends_with("/createRoom")));
    }

    #[tokio::test]
    async fn only_group_match_creates_a_new_dm_and_checks_its_invite() {
        let server = Server::start().await;
        let dir = TestDir::new();
        let sdk = setup(
            &server,
            &dir,
            json!({
                OLD: joined_room(&[(USER, "Alice"), (BOB, "Bob")]),
            }),
        )
        .await;
        let bob = UserId::parse(BOB).unwrap();
        roster(
            &server,
            OLD,
            &[(USER, "join"), (BOB, "join"), (EVE, "invite")],
        );
        server.state.lock().unwrap().route_overrides.insert(
            ("POST".into(), "/_matrix/client/v3/createRoom".into()),
            (200, json!({"room_id": PAIR})),
        );
        roster(&server, PAIR, &[(USER, "join"), (BOB, "invite")]);
        let created = first_message_room(&sdk, &bob).await.unwrap();
        assert_eq!(created.room_id().as_str(), PAIR);
        let state = server.state.lock().unwrap();
        let (_, _, request) = state
            .requests
            .iter()
            .find(|(_, path, _)| path.ends_with("/createRoom"))
            .unwrap();
        assert_eq!(request["invite"], json!([BOB]));
        assert_eq!(request["is_direct"], true);
        assert!(state
            .requests
            .iter()
            .any(|(_, path, _)| path.ends_with(&format!("/{PAIR}/members"))));
    }
}
