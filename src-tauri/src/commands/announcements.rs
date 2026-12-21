//! Server notices depend on private room tags. Room announcements are ordinary
//! messages with a Pax hint. Only historical room state can authorize the badge.
use std::{sync::Arc, time::Duration};

use matrix_sdk::{
    config::RequestConfig,
    room::RoomMemberRole,
    ruma::{
        api::client::state::get_state_event_for_key::v3::Request,
        events::{
            room::{
                message::{Relation, RoomMessageEventContent},
                power_levels::{RoomPowerLevels, RoomPowerLevelsEventContent},
            },
            tag::TagName,
            MessageLikeEventType, StateEventType,
        },
        EventId, UserId,
    },
    Room, RoomState,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::State;

use super::{fmt_error_chain, get_client, resolve_room};
use crate::{types::PinnedMessagePreview, AppState};

pub(crate) const SERVER: &str = "m.server_notice";
const MARKER: &str = "com.carter.pax.announcement";

pub(crate) async fn server_room(room: &Room) -> bool {
    room.tags()
        .await
        .ok()
        .flatten()
        .is_some_and(|tags| tags.contains_key(&TagName::ServerNotice))
}

// Replacements must never manufacture a notice or lend its styling to new text.
pub(super) fn notice_edit(content: &RoomMessageEventContent) -> bool {
    matches!(&content.relates_to, Some(Relation::Replacement(edit))
        if content.msgtype() == SERVER || edit.new_content.msgtype.msgtype() == SERVER)
}

pub(super) async fn visible(room: &Room, content: &RoomMessageEventContent) -> bool {
    !notice_edit(content) && (content.msgtype() != SERVER || server_room(room).await)
}

// Notification previews may use raw JSON even for events that fail typed parsing.
pub(crate) fn server_content(content: &Value) -> bool {
    content["msgtype"] == SERVER || content["m.new_content"]["msgtype"] == SERVER
}

pub(crate) async fn hidden_preview(
    room: &Room,
    event: &matrix_sdk::deserialized_responses::TimelineEvent,
) -> bool {
    let raw = event.raw();
    if raw.get_field::<&str>("type").ok().flatten() != Some("m.room.message") {
        return false;
    }
    let Some(content) = raw.get_field::<Value>("content").ok().flatten() else {
        return false;
    };
    server_content(&content) && (content["m.relates_to"]["rel_type"] == "m.replace"
        || content["msgtype"] != SERVER || !server_room(room).await)
}

#[derive(Clone, Copy, Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Notice {
    Server,
    AnnouncementCandidate,
}

#[derive(Deserialize)]
struct Envelope {
    content: Marker,
}

#[derive(Deserialize)]
struct Marker {
    #[serde(rename = "com.carter.pax.announcement")]
    announcement: bool,
}

pub(super) fn classify(content: &RoomMessageEventContent, raw: &str) -> Option<Notice> {
    if content.msgtype() == SERVER {
        return Some(Notice::Server);
    }
    if content.msgtype() == "m.text" && content.relates_to.is_none()
        && raw.contains(MARKER)
        && serde_json::from_str::<Envelope>(raw).is_ok_and(|e| e.content.announcement)
    {
        return Some(Notice::AnnouncementCandidate);
    }
    None
}

fn role(levels: &RoomPowerLevels, user: &UserId) -> Option<&'static str> {
    if !levels.user_can_send_message(user, MessageLikeEventType::RoomMessage) {
        return None;
    }
    match RoomMemberRole::suggested_role_for_power_level(levels.for_user(user)) {
        RoomMemberRole::Creator => Some("creator"),
        RoomMemberRole::Administrator => Some("administrator"),
        RoomMemberRole::Moderator => Some("moderator"),
        RoomMemberRole::User => None,
    }
}

fn powers(room: &Room, content: RoomPowerLevelsEventContent) -> Option<RoomPowerLevels> {
    Some(RoomPowerLevels::new(
        content.into(),
        &room.version()?.rules()?.authorization,
        room.creators()?,
    ))
}

// /context returns the state at the last event. Request zero surrounding
// events and reject later events, ambiguous state and mismatched responses.
// A temporary failure just leaves an ordinary m.text message.
async fn historical_role(room: &Room, id: &EventId, sender: &UserId) -> Option<&'static str> {
    let config = RequestConfig::new().disable_retry().timeout(Duration::from_secs(5));
    let context = room
        .event_with_context(id, true, 0u32.into(), Some(config))
        .await
        .ok()?;
    let event = context.event?;
    let raw = event.raw();
    if !context.events_after.is_empty()
        || event.event_id()? != id
        || raw.get_field::<&str>("sender").ok()?? != sender.as_str()
        || raw.get_field::<&str>("type").ok()?? != "m.room.message"
        || raw.get_field::<&str>("room_id").ok()?.is_some_and(|r| r != room.room_id().as_str())
    {
        return None;
    }
    let content = raw.get_field::<Value>("content").ok()??;
    if content["msgtype"] != "m.text" || content[MARKER] != true
        || content.get("m.relates_to").is_some()
    {
        return None;
    }
    let mut events = context.state.iter().filter(|ev| {
        ev.get_field::<&str>("type").ok().flatten() == Some("m.room.power_levels")
            && ev.get_field::<&str>("state_key").ok().flatten() == Some("")
    });
    let power = events.next()?;
    if events.next().is_some()
        || power.get_field::<&str>("room_id").ok()?? != room.room_id().as_str()
    {
        return None;
    }
    let levels = powers(room, power.get_field("content").ok()??)?;
    role(&levels, sender)
}

#[tauri::command]
pub async fn room_announcement_role(
    state: State<'_, Arc<AppState>>,
    room_id: String,
    event_id: String,
    sender: String,
) -> Result<Option<&'static str>, String> {
    let client = get_client(&state).await?;
    let room = resolve_room(&client, &room_id)?;
    let id = EventId::parse(event_id).map_err(|e| e.to_string())?;
    let sender = UserId::parse(sender).map_err(|e| e.to_string())?;
    Ok(historical_role(&room, &id, &sender).await)
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnouncementSettings {
    role: Option<&'static str>,
    can_pin: bool,
    can_notify: bool,
    server_notices: Vec<PinnedMessagePreview>,
}

fn permissions(room: &Room, levels: &RoomPowerLevels) -> AnnouncementSettings {
    let me = room.own_user_id();
    let eligible = room.state() == RoomState::Joined && !room.is_space() && !room.is_tombstoned();
    AnnouncementSettings {
        role: role(levels, me).filter(|_| eligible),
        can_pin: levels.user_can_send_state(me, StateEventType::RoomPinnedEvents),
        can_notify: levels.user_can_trigger_room_notification(me),
        ..Default::default()
    }
}

#[tauri::command]
pub async fn get_room_announcements(
    state: State<'_, Arc<AppState>>,
    room_id: String,
) -> Result<AnnouncementSettings, String> {
    let client = get_client(&state).await?;
    let room = resolve_room(&client, &room_id)?;
    if server_room(&room).await {
        let ignored = state.ignored_users.users(&client).await;
        return Ok(AnnouncementSettings {
            server_notices: super::messages::pinned_previews(&room, &ignored, true).await?,
            ..Default::default()
        });
    }
    Ok(room.power_levels().await.ok().map(|p| permissions(&room, &p)).unwrap_or_default())
}

fn announcement_content(body: &str, notify: bool) -> Result<Value, String> {
    let body = body.trim();
    if body.is_empty() || body.chars().count() > 4000 {
        return Err("Enter an announcement of up to 4,000 characters.".into());
    }
    Ok(json!({
        "msgtype": "m.text",
        "body": if notify { format!("@room {body}") } else { body.to_owned() },
        "m.mentions": if notify { json!({"room": true}) } else { json!({}) },
        (MARKER): true,
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnouncementSent {
    event_id: String,
    pin_failed: bool,
}

async fn post(room: &Room, body: &str, notify: bool, pin: bool) -> Result<AnnouncementSent, String> {
    let content = announcement_content(body, notify)?;
    if server_room(room).await {
        return Err("Use a regular room for room announcements.".into());
    }
    // Refresh before posting even when the composer was opened before a demotion.
    let request = Request::new(
        room.room_id().to_owned(), StateEventType::RoomPowerLevels, String::new(),
    );
    let response = room.client().send(request).await
        .map_err(|_| "Could not verify room permissions.")?;
    let levels = response.into_content()
        .deserialize_as_unchecked::<RoomPowerLevelsEventContent>()
        .ok()
        .and_then(|c| powers(room, c))
        .ok_or("Room permissions are unavailable.")?;
    let access = permissions(room, &levels);
    if access.role.is_none() {
        return Err("Only room moderators and administrators who can send messages can post announcements.".into());
    }
    if notify && !access.can_notify {
        return Err("You don’t have permission to notify everyone in this room.".into());
    }
    if pin && !access.can_pin {
        return Err("You don’t have permission to pin messages in this room.".into());
    }
    super::room_encryption::checked_encryption(room).await?;
    let sent = room.send_raw("m.room.message", content).await.map_err(|e| fmt_error_chain(&e))?;
    let id = sent.response.event_id;
    // A pin is a separate Matrix operation. Do not suggest resending after a partial success.
    let pin_failed = pin && pin_announcement(room, &id).await.is_err();
    Ok(AnnouncementSent { event_id: id.to_string(), pin_failed })
}

async fn pin_announcement(room: &Room, id: &EventId) -> matrix_sdk::Result<()> {
    use matrix_sdk::ruma::events::room::pinned_events::RoomPinnedEventsEventContent;

    // Pinning replaces the whole list. Never overwrite it from a stale cache
    // if we cannot fetch the current list.
    let mut ids = room.load_pinned_events().await?.unwrap_or_default();
    if !ids.iter().any(|other| other.as_str() == id.as_str()) {
        ids.push(id.to_owned());
        room.send_state_event(RoomPinnedEventsEventContent::new(ids)).await?;
    }
    Ok(())
}

#[tauri::command]
pub async fn send_room_announcement(
    state: State<'_, Arc<AppState>>,
    room_id: String,
    body: String,
    notify: bool,
    pin: bool,
) -> Result<AnnouncementSent, String> {
    let client = get_client(&state).await?;
    let room = resolve_room(&client, &room_id)?;
    post(&room, &body, notify, pin).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        auth::SavedSession,
        messages::{build_message_infos_from_timeline_events, pinned_previews},
        pax_auth::tests::{client, Server, TestDir, USER},
        room_listing::tests::joined_room,
    };
    use matrix_sdk::{deserialized_responses::TimelineEvent, ruma::{serde::Raw, RoomId}};

    const ROOM: &str = "!notices:example.org";
    const BOB: &str = "@bob:example.org";

    fn route(server: &Server, path: &str, response: Value) {
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), format!("/_matrix/client/v3/rooms/{ROOM}/{path}")),
            (200, response),
        );
    }

    fn tag_sync(server: &Server, token: &str, tags: Value) {
        let mut room = joined_room(&[(USER, "Alice"), (BOB, "Bob")]);
        room["state"]["events"].as_array_mut().unwrap().push(power(100));
        room["account_data"] = json!({"events":[{"type":"m.tag","content":{"tags":tags}}]});
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), "/_matrix/client/v3/sync".into()),
            (200, json!({"next_batch":token, "rooms":{"join":{ROOM:room}}})),
        );
    }

    async fn setup(server: &Server, dir: &TestDir) -> Room {
        tag_sync(server, "initial", json!({"m.favourite":{}}));
        let sdk = client(&server.home, &dir.0, SavedSession {
            user_id: USER.into(), device_id: "ONE".into(), access_token: "one".into(),
            refresh_token: None,
        }).await;
        sdk.get_room(&RoomId::parse(ROOM).unwrap()).unwrap()
    }

    fn power(level: i64) -> Value {
        json!({"type":"m.room.power_levels","state_key":"","sender":USER,"room_id":ROOM,
            "event_id":"$power","origin_server_ts":4,
            "content":{"users":{USER:level, BOB:level}}})
    }

    fn message(id: &str, content: Value) -> Value {
        json!({"type":"m.room.message","sender":BOB,"room_id":ROOM,
            "event_id":id,"origin_server_ts":8,"content":content})
    }

    fn event(value: Value) -> TimelineEvent {
        TimelineEvent::from_plaintext(Raw::from_json_string(value.to_string()).unwrap())
    }

    fn notice() -> Value {
        json!({"msgtype":SERVER,"body":"Usage limit reached",
            "server_notice_type":"m.server_notice.usage_limit_reached",
            "limit_type":"monthly_active_user","admin_contact":"mailto:admin@example.org"})
    }

    #[tokio::test]
    async fn tag_controls_history_previews_and_active_notices_but_not_bots() {
        let server = Server::start().await;
        let dir = TestDir::new();
        let room = setup(&server, &dir).await;
        let official = message("$official", notice());
        let bot = message("$bot", json!({"msgtype":"m.notice","body":"Queue empty"}));
        let mut edit = message("$edit", json!({"msgtype":"m.text","body":"* Usage limit",
            "m.relates_to":{"rel_type":"m.replace","event_id":"$bot"}, "m.new_content":notice()}));
        let mut bundled = bot.clone();
        bundled["unsigned"] = json!({"m.relations":{"m.replace":edit.clone()}});
        edit["content"]["msgtype"] = json!(SERVER);
        edit["content"]["server_notice_type"] = json!("m.server_notice.usage_limit_reached");
        edit["content"]["m.new_content"] = json!({"msgtype":"m.text","body":"altered"});
        route(&server, "state/m.room.pinned_events/", json!({"pinned":["$official","$bot"]}));
        route(&server, "event/$official", official.clone());
        route(&server, "event/$bot", bot.clone());
        let avatars = Arc::new(crate::avatars::AvatarService::new(Arc::new(
            crate::file_cache::FileCache::new(),
        )));
        let ignored = Default::default();
        for (token, tagged) in [("initial", false), ("add", true), ("remove", false)] {
            if token != "initial" {
                tag_sync(&server, token, if tagged { json!({SERVER:{}}) } else { json!({}) });
                room.client().sync_once(Default::default()).await.unwrap();
            }
            assert_eq!(server_room(&room).await, tagged);
            assert_eq!(hidden_preview(&room, &event(official.clone())).await, !tagged);
            assert!(!hidden_preview(&room, &event(bot.clone())).await);
            let mut standalone = bundled["unsigned"]["m.relations"]["m.replace"].clone();
            standalone["event_id"] = json!("$standalone");
            let batch = build_message_infos_from_timeline_events(&room, vec![
                event(official.clone()), event(bundled.clone()), event(standalone), event(edit.clone())
            ], &avatars, &ignored).await.unwrap();
            assert!(batch.edits.is_empty());
            assert_eq!(batch.messages.len(), 1 + usize::from(tagged));
            assert!(batch.messages.iter().any(|m| m.body == "Queue empty" && m.notice.is_none()));
            assert_eq!(batch.messages.iter().any(|m| m.notice == Some(Notice::Server)), tagged);
            let normal = pinned_previews(&room, &ignored, false).await.unwrap();
            assert_eq!(normal.len(), 1);
            assert_eq!(normal[0].event_id, "$bot");
            let active = pinned_previews(&room, &ignored, true).await.unwrap();
            assert_eq!(active.len(), usize::from(tagged));
            if tagged { assert_eq!(active[0].preview, "Usage limit reached"); }
        }
    }

    #[tokio::test]
    async fn only_the_original_senders_historical_role_can_authorize_styling() {
        let server = Server::start().await;
        let dir = TestDir::new();
        let room = setup(&server, &dir).await;
        let id = EventId::parse("$post").unwrap();
        let bob = UserId::parse(BOB).unwrap();
        let mut text = announcement_content("Rehearsal moved", false).unwrap();
        assert_eq!(text["msgtype"], "m.text");
        assert_eq!(text["m.mentions"], json!({}));
        text["role"] = json!("administrator");
        let post = message("$post", text.clone());
        assert_eq!(classify(&serde_json::from_value(text).unwrap(), &post.to_string()),
            Some(Notice::AnnouncementCandidate));
        // Bob is an admin today. Yesterday's permissions are what matter.
        for (level, expected) in [(0, None), (50, Some("moderator")), (100, Some("administrator"))] {
            route(&server, "context/$post", json!({"event":post,"state":[power(level)]}));
            assert_eq!(historical_role(&room, &id, &bob).await, expected);
        }
        for invalid in [
            json!({"event":post,"state":[]}),
            json!({"event":post,"state":[power(100)],"events_after":[post]}),
            json!({"event":message("$post", json!({"body":"ordinary","msgtype":"m.text"})), "state":[power(100)]}),
            json!({"event":message("$wrong", post["content"].clone()), "state":[power(100)]}),
        ] {
            route(&server, "context/$post", invalid);
            assert_eq!(historical_role(&room, &id, &bob).await, None);
        }
    }

    #[tokio::test]
    async fn pinning_preserves_existing_pins() {
        let server = Server::start().await;
        let dir = TestDir::new();
        let room = setup(&server, &dir).await;
        route(&server, "state/m.room.power_levels/", power(50)["content"].clone());
        route(&server, "state/m.room.pinned_events/", json!({"pinned":["$existing"]}));
        let path = format!("/_matrix/client/v3/rooms/{ROOM}/state/m.room.pinned_events/");
        server.state.lock().unwrap().route_overrides.insert(
            ("PUT".into(), path.clone()), (200, json!({"event_id":"$pinned"})),
        );
        let result = post(&room, "Change of plan", false, true).await.unwrap();
        assert!(!result.pin_failed);
        let state = server.state.lock().unwrap();
        assert!(state.requests.iter().any(|(method, url, body)| {
            method == "PUT" && url == &path && body["pinned"] == json!(["$existing","$announcement"])
        }));
    }

    #[tokio::test]
    async fn sending_rechecks_role_pin_and_notification_permissions() {
        let server = Server::start().await;
        let dir = TestDir::new();
        let room = setup(&server, &dir).await;
        assert!(announcement_content("  ", false).is_err());
        assert!(announcement_content(&"a".repeat(4001), false).is_err());
        route(&server, "state/m.room.power_levels/", power(0)["content"].clone());
        assert!(post(&room, "denied", false, false).await.is_err());
        let restricted = json!({"users":{USER:50}, "notifications":{"room":100},
            "events":{"m.room.pinned_events":100}});
        route(&server, "state/m.room.power_levels/", restricted);
        assert!(post(&room, "denied", false, true).await.is_err());
        assert!(post(&room, "denied", true, false).await.is_err());
        assert!(!server.state.lock().unwrap().requests.iter().any(|(_, path, _)| path.contains("/send/")));
        route(&server, "state/m.room.power_levels/", power(100)["content"].clone());
        let result = post(&room, "Rehearsal moved", true, true).await.unwrap();
        assert_eq!(result.event_id, "$announcement");
        assert!(result.pin_failed, "mock rejects the separate pin");
        let state = server.state.lock().unwrap();
        let sent: Vec<_> = state.requests.iter().filter(|(_, path, _)| path.contains("/send/")).collect();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].2["m.mentions"]["room"], true);
        assert_eq!(sent[0].2["body"], "@room Rehearsal moved");
        assert_eq!(sent[0].2[MARKER], true);
    }
}
