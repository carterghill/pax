//! Matrix v1.20 RTC membership for the room-wide call application.
//! The framework defines slots and sticky membership. The application and
//! single-SFU transport used here follow MSC4196 and MSC4195 respectively.
use std::{
    collections::{BTreeSet, HashMap},
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use matrix_sdk::{
    config::RequestConfig,
    deserialized_responses::AlgorithmInfo,
    ruma::{
        api::client::{
            discovery::get_supported_versions, message::send_message_event,
            sync::sync_events::v3::StickyBatch,
        },
        events::room::member::MembershipState,
        rtc,
        serde::Raw,
        OwnedEventId, RoomId, TransactionId, UserId,
    },
    sync::SyncResponse,
    Client, Room, RoomState,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{
    types::VoiceJoinResult,
    voice_presence::{active_membership, now_ms},
};

pub const SLOT: &str = "m.call#room";
pub const SLOT_EVENT: &str = "m.rtc.slot";
pub const MEMBER: &str = "m.rtc.member";
const TRANSPORT: &str = "m.livekit";
// Use five minutes even without delayed sends to tolerate clock skew.
pub const LEASE_MS: u64 = 300_000;
const MAX_MS: u64 = 3_600_000;
const CLOSED: &str = "The MatrixRTC call slot is closed or has incompatible encryption.";
const UNSUPPORTED: &str = "The active MatrixRTC call requires a compatible LiveKit transport.";

pub fn identity(sender: &str, id: &str) -> String {
    let canonical = json!([sender, id]).to_string();
    STANDARD_NO_PAD.encode(Sha256::digest(canonical))
}

fn open(content: &Value, encrypted: bool) -> bool {
    content["status"] == "open"
        && content["application"]["type"] == "m.call"
        && if encrypted {
            content["encryption"]["type"] == "m.per_member"
        } else {
            content.get("encryption").is_none()
        }
}

async fn slot(room: &Room) -> Result<Option<bool>, String> {
    let encryption = room
        .latest_encryption_state()
        .await
        .map_err(|e| e.to_string())?;
    if encryption.is_unknown() {
        return Err(CLOSED.into());
    }
    let Some(event) = room
        .get_state_event(SLOT_EVENT.into(), SLOT)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let event = serde_json::to_value(event).map_err(|e| e.to_string())?;
    Ok(Some(
        event["state_key"] == SLOT
            && event["type"] == SLOT_EVENT
            && open(&event["content"], encryption.is_encrypted()),
    ))
}

pub async fn is_open(room: &Room) -> bool {
    matches!(slot(room).await, Ok(Some(true)))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Focus {
    pub url: String,
    pub server: String,
}

fn transport(v: &Value, default: &str) -> Option<Focus> {
    if v["type"] != TRANSPORT {
        return None;
    }
    let url = v["url"].as_str()?;
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.scheme() != "wss"
        || parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
        || parsed.query().is_some()
    {
        return None;
    }
    let server = match v.get("server_name") {
        None => default,
        Some(name) => name.as_str()?,
    };
    <&matrix_sdk::ruma::ServerName>::try_from(server).ok()?;
    Some(Focus {
        url: url.into(),
        server: server.into(),
    })
}

// Matrix's Common Namespaced Identifier Grammar recommends reverse DNS for
// extensions. Enforce the required syntax even for types we don't recognize.
fn valid_transport_type(name: &str) -> bool {
    name.len() <= 255
        && name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.'))
}

// A valid join may publish no transport we support. Validate the entire
// advertisement before using even the first LiveKit focus.
fn parse_join(content: &Value, id: &str, server: &str) -> Result<Option<Focus>, ()> {
    if content["slot_id"] != SLOT
        || content["member"]["membership"] != "join"
        || content["member"]["id"] != id
        || content["application"]["type"] != "m.call"
        || content.get("leave_reason").is_some()
    {
        return Err(());
    }
    let Some(transports) = content.get("transports") else {
        return Ok(None);
    };
    let transports = transports.as_object().ok_or(())?;
    if let Some(subscribe) = transports.get("can_subscribe") {
        for name in subscribe.as_array().ok_or(())? {
            if !valid_transport_type(name.as_str().ok_or(())?) {
                return Err(());
            }
        }
    }
    let mut focus = None;
    if let Some(published) = transports.get("published") {
        for item in published.as_array().ok_or(())? {
            let name = item["type"].as_str().ok_or(())?;
            if !valid_transport_type(name) {
                return Err(());
            }
            if name == TRANSPORT {
                let candidate = transport(item, server).ok_or(())?;
                focus.get_or_insert(candidate);
            }
        }
    }
    Ok(focus)
}

// Store the resolved membership metadata alongside this account's sync cursor.
// No JWTs, Olm plaintexts, or media keys are persisted. An invalid replacement
// still wins the map collision and prevents an older join from resurfacing.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub sender: String,
    pub id: String,
    pub event_id: String,
    pub timestamp: u64,
    intended_end: u64,
    pub expires: u64,
    pub curve: Option<String>,
    pub device: Option<String>,
    pub focus: Option<Focus>,
    // Old entries lack the transport list needed for revalidation. Keep their
    // collision ordering, but require a fresh event before counting them.
    #[serde(default, rename = "validated_join")]
    joined: bool,
}
impl Entry {
    fn parse(wire: &Value, content: &Value, curve: Option<String>, received: u64) -> Option<Self> {
        let sender = UserId::parse(wire["sender"].as_str()?).ok()?;
        let event_id = matrix_sdk::ruma::EventId::parse(wire["event_id"].as_str()?).ok()?;
        let id = content["sticky_key"].as_str()?;
        let timestamp = wire["origin_server_ts"].as_u64()?;
        let duration = wire["sticky"]["duration_ms"].as_u64()?;
        let remaining = wire["unsigned"]["sticky_duration_remaining_ms"]
            .as_u64()?
            .min(MAX_MS);
        if duration == 0 || remaining == 0 || wire.get("state_key").is_some() {
            return None;
        }
        let join = parse_join(content, id, sender.server_name().as_str());
        Some(Self {
            sender: sender.to_string(),
            id: id.into(),
            event_id: event_id.to_string(),
            timestamp,
            intended_end: timestamp.saturating_add(duration),
            expires: received.saturating_add(remaining),
            curve,
            joined: join.is_ok(),
            focus: join.ok().flatten(),
            device: content["org.pax.device_id"].as_str().map(str::to_owned),
        })
    }

    pub fn identity(&self) -> String {
        identity(&self.sender, &self.id)
    }

    pub async fn own_device(&self, client: &Client) -> bool {
        if client.user_id().is_none_or(|id| id.as_str() != self.sender) {
            return false;
        }
        if let Some(curve) = &self.curve {
            return client
                .encryption()
                .get_own_device()
                .await
                .ok()
                .flatten()
                .and_then(|d| d.curve25519_key())
                .is_some_and(|k| k.to_base64() == *curve);
        }
        self.device
            .as_deref()
            .is_some_and(|d| client.device_id().is_some_and(|id| id.as_str() == d))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Map {
    entries: Vec<Entry>,
    redacted: HashMap<String, u64>,
}

fn store_key(room: &RoomId) -> Vec<u8> {
    format!("pax.rtc.members.v1/{room}").into_bytes()
}

impl Map {
    async fn load(client: &Client, room: &RoomId) -> Result<Self, String> {
        let bytes = client
            .state_store()
            .get_custom_value(&store_key(room))
            .await
            .map_err(|e| e.to_string())?;
        let mut map: Self = match bytes {
            Some(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string())?,
            None => Self::default(),
        };
        let now = now_ms();
        map.entries.retain(|e| e.expires > now);
        map.redacted.retain(|_, until| *until > now);
        Ok(map)
    }

    fn insert(&mut self, mut entry: Entry) {
        entry.joined &= !self.redacted.contains_key(&entry.event_id);
        if let Some(old) = self
            .entries
            .iter_mut()
            .find(|old| old.sender == entry.sender && old.id == entry.id)
        {
            if old.event_id == entry.event_id {
                // Revalidate replayed events without extending their lifetime.
                entry.expires = old.expires.min(entry.expires);
                *old = entry;
            } else if (entry.intended_end, &entry.event_id) > (old.intended_end, &old.event_id) {
                *old = entry;
            }
        } else {
            self.entries.push(entry);
        }
    }

    fn redact(&mut self, id: &str) {
        for e in &mut self.entries {
            if e.event_id == id {
                e.joined = false;
            }
        }
        self.redacted.insert(id.to_owned(), now_ms() + MAX_MS);
    }
}

/// Re-evaluate state on every read, including during the media key exchange.
pub async fn members(room: &Room) -> Result<Vec<Entry>, String> {
    let map = Map::load(&room.client(), room.room_id()).await?;
    if map.entries.is_empty() || room.state() != RoomState::Joined || !is_open(room).await {
        return Ok(Vec::new());
    }
    let encrypted = room.encryption_state().is_encrypted();
    let mut joined = Vec::new();
    for e in map.entries {
        if !e.joined || e.curve.is_some() != encrypted {
            continue;
        }
        let user = UserId::parse(&e.sender).map_err(|e| e.to_string())?;
        if room
            .get_member_no_sync(&user)
            .await
            .map_err(|e| e.to_string())?
            .is_some_and(|m| *m.membership() == MembershipState::Join)
        {
            joined.push(e);
        }
    }
    Ok(joined)
}

#[derive(Default)]
pub struct Updates {
    pub changed: BTreeSet<String>,
    pending: HashMap<String, Vec<(u64, Value)>>,
}

impl Updates {
    async fn resolve(&mut self, room: &Room, map: &mut Map, events: Vec<(u64, Value)>) {
        let mut seen = BTreeSet::new();
        for (at, wire) in events {
            let Some(event) = wire["event_id"].as_str() else {
                continue;
            };
            if !seen.insert(event.to_owned()) {
                continue;
            }
            if wire["type"] == "m.room.redaction" {
                if let Some(target) = wire["content"]["redacts"]
                    .as_str()
                    .or(wire["redacts"].as_str())
                {
                    map.redact(target);
                }
                continue;
            }
            let Some(left) = wire["unsigned"]["sticky_duration_remaining_ms"].as_u64() else {
                continue;
            };
            if at.saturating_add(left.min(MAX_MS)) <= now_ms() {
                continue;
            }
            let entry = if wire["type"] == MEMBER {
                Entry::parse(&wire, &wire["content"], None, at)
            } else if wire["type"] == "m.room.encrypted" {
                let Ok(raw) = Raw::from_json_string(wire.to_string()) else {
                    continue;
                };
                let decrypted = room.decrypt_event(&raw, None).await.ok();
                let Some((clear, info)) = decrypted
                    .as_ref()
                    .and_then(|d| Some((d.raw(), d.encryption_info()?)))
                else {
                    // Room keys can arrive in a later sync. Keep the original expiry.
                    let pending = self.pending.entry(room.room_id().to_string()).or_default();
                    if pending.len() < 128 {
                        pending.push((at, wire));
                    }
                    continue;
                };
                let AlgorithmInfo::MegolmV1AesSha2 { curve25519_key, .. } = &info.algorithm_info
                else {
                    continue;
                };
                let Ok(value) = clear.deserialize_as::<Value>() else {
                    continue;
                };
                if value["type"] != MEMBER
                    || wire["sender"] != info.sender.as_str()
                    || value["sender"] != wire["sender"]
                {
                    continue;
                }
                Entry::parse(&wire, &value["content"], Some(curve25519_key.clone()), at)
            } else {
                continue;
            };
            if let Some(entry) = entry {
                map.insert(entry);
            }
        }
    }

    pub async fn apply(
        &mut self,
        client: &Client,
        sync: &SyncResponse,
        batch: StickyBatch,
        received: u64,
    ) {
        self.changed.clear();
        let mut rooms = std::mem::take(&mut self.pending);
        for (room, events) in batch {
            rooms
                .entry(room)
                .or_default()
                .extend(events.into_iter().map(|v| (received, v)));
        }
        for (id, update) in &sync.rooms.joined {
            for ev in &update.timeline.events {
                if ev.raw().get_field::<&str>("type").ok().flatten() == Some("m.room.redaction") {
                    if let Ok(v) = ev.raw().deserialize_as::<Value>() {
                        rooms.entry(id.to_string()).or_default().push((received, v));
                    }
                }
            }
        }
        for id in sync.rooms.left.keys() {
            rooms.remove(id.as_str());
            let _ = client
                .state_store()
                .remove_custom_value(&store_key(id))
                .await;
        }
        for (id, events) in rooms {
            let Ok(room_id) = RoomId::parse(&id) else {
                continue;
            };
            let Some(room) = client.get_room(&room_id) else {
                continue;
            };
            let Ok(mut map) = Map::load(client, &room_id).await else {
                continue;
            };
            self.resolve(&room, &mut map, events).await;
            if let Ok(bytes) = serde_json::to_vec(&map) {
                if client
                    .state_store()
                    .set_custom_value_no_read(&store_key(&room_id), bytes)
                    .await
                    .is_ok()
                {
                    self.changed.insert(id);
                }
            }
        }
    }
}

/// An Android wakeup can precede the normal sync. Read a current, scoped
/// snapshot without advancing the sync cursor or touching the active map.
#[cfg(any(target_os = "android", test))]
pub async fn pushed_membership(room: &Room, sender: &UserId, event_id: &str) -> bool {
    use matrix_sdk::ruma::{
        api::client::{
            filter::{FilterDefinition, RoomEventFilter},
            sync::sync_events::v3,
        },
        presence::PresenceState,
    };
    use std::future::IntoFuture;
    let mut filter = FilterDefinition::ignore_all();
    filter.room.account_data = RoomEventFilter::ignore_all();
    filter.room.ephemeral = RoomEventFilter::ignore_all();
    filter.room.rooms = Some(vec![room.room_id().to_owned()]);
    filter.room.state.types = Some(vec![
        SLOT_EVENT.into(),
        "m.room.encryption".into(),
        "m.room.member".into(),
    ]);
    filter.room.timeline = RoomEventFilter::default();
    filter.room.timeline.limit = Some(0u32.into());
    filter.room.timeline.types = Some(vec![
        MEMBER.into(),
        "m.room.encrypted".into(),
        "m.room.redaction".into(),
    ]);
    let mut request = v3::Request::new();
    request.filter = Some(filter.into());
    request.use_state_after = true;
    request.set_presence = PresenceState::Offline;
    let client = room.client();
    let (Ok(sync), mut batch) = v3::with_sticky(
        client
            .send(request)
            .with_request_config(config())
            .into_future(),
    )
    .await
    else {
        return false;
    };
    let Some(joined) = sync.rooms.join.get(room.room_id()) else {
        return false;
    };
    let state = match &joined.state {
        v3::State::Before(s) | v3::State::After(s) => &s.events,
        _ => return false,
    };
    let mut encrypted = room.encryption_state().is_encrypted();
    let mut current_slot = None;
    let mut in_room = false;
    for raw in state {
        let Ok(event) = raw.deserialize_as::<Value>() else {
            continue;
        };
        match event["type"].as_str() {
            Some(SLOT_EVENT) if event["state_key"] == SLOT => current_slot = Some(event),
            Some("m.room.encryption") => encrypted = true,
            Some("m.room.member") if event["state_key"] == sender.as_str() => {
                in_room = event["content"]["membership"] == "join"
            }
            _ => {}
        }
    }
    if !in_room || !current_slot.is_some_and(|s| open(&s["content"], encrypted)) {
        return false;
    }
    let Some(events) = batch.remove(room.room_id().as_str()) else {
        return false;
    };
    let mut map = Map::default();
    let now = now_ms();
    Updates::default()
        .resolve(
            room,
            &mut map,
            events.into_iter().map(|e| (now, e)).collect(),
        )
        .await;
    map.entries.iter().any(|e| {
        e.sender == sender.as_str()
            && e.event_id == event_id
            && e.joined
            && e.expires > now_ms()
            && e.curve.is_some() == encrypted
    })
}

fn supports_rtc(versions: &[String]) -> bool {
    versions.iter().any(|v| {
        v.strip_prefix('v')
            .and_then(|v| v.split_once('.'))
            .and_then(|(a, b)| Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?)))
            .is_some_and(|version| version >= (1, 20))
    })
}

fn config() -> RequestConfig {
    RequestConfig::new()
        .disable_retry()
        .timeout(Duration::from_secs(5))
}

async fn discover(client: &Client) -> Result<Option<Vec<Focus>>, String> {
    let versions = client
        .send(get_supported_versions::Request::new())
        .with_request_config(config())
        .await
        .map_err(|e| format!("Matrix version discovery failed: {e}"))?;
    if !supports_rtc(&versions.versions) {
        return Ok(None);
    }
    let response = match client
        .send(rtc::transports::Request::default())
        .with_request_config(config())
        .await
    {
        Ok(r) => r,
        Err(e)
            if e.as_client_api_error().is_some_and(|e| {
                e.status_code.as_u16() == 404
                    || matches!(
                        e.error_kind(),
                        Some(matrix_sdk::ruma::api::error::ErrorKind::Unrecognized)
                    )
            }) =>
        {
            return Ok(None)
        }
        Err(e) => return Err(format!("MatrixRTC transport discovery failed: {e}")),
    };
    let server = client
        .user_id()
        .ok_or("No Matrix user")?
        .server_name()
        .as_str();
    Ok(Some(
        response
            .transports
            .iter()
            .filter_map(|v| transport(v, server))
            .collect(),
    ))
}

pub async fn can_receive(room: &Room) -> bool {
    // A caller on another homeserver can supply the SFU and open the slot.
    // The answering device only needs the RTC API and message permissions.
    let Ok(levels) = room.power_levels().await else {
        return false;
    };
    levels.user_can_send_message(room.own_user_id(), MEMBER.into())
        && matches!(slot(room).await, Ok(None | Some(true)))
        && matches!(discover(&room.client()).await, Ok(Some(_)))
}

pub async fn available(room: &Room) -> bool {
    let Ok(slot) = slot(room).await else {
        return false;
    };
    if slot == Some(false) {
        return false;
    }
    if slot.is_none()
        && !room
            .power_levels()
            .await
            .is_ok_and(|p| p.user_can_send_state(room.own_user_id(), SLOT_EVENT.into()))
    {
        return false;
    }
    matches!(discover(&room.client()).await, Ok(Some(foci)) if !foci.is_empty())
}

async fn legacy_active(room: &Room) -> Result<bool, String> {
    for ty in ["org.matrix.msc3401.call.member", "m.call.member"] {
        for event in room
            .get_state_events(ty.into())
            .await
            .map_err(|e| e.to_string())?
        {
            let event = serde_json::to_value(event).map_err(|e| e.to_string())?;
            let content = &event["content"];
            if content
                .get("application")
                .is_some_and(|app| app != "m.call")
                || active_membership(&event, now_ms()).is_none()
            {
                continue;
            }
            let Some(sender) = event["sender"].as_str().and_then(|s| UserId::parse(s).ok()) else {
                continue;
            };
            if room
                .get_member_no_sync(&sender)
                .await
                .map_err(|e| e.to_string())?
                .is_some_and(|m| *m.membership() == MembershipState::Join)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[derive(Clone)]
pub struct Session {
    pub room: Room,
    pub id: String,
    pub focus: Focus,
    pub encrypted: bool,
    delay_id: std::sync::Arc<parking_lot::Mutex<Option<String>>>,
    pub names: std::sync::Arc<parking_lot::RwLock<HashMap<String, String>>>,
}

fn choose(
    pinned: Option<bool>,
    peer: Option<bool>,
    modern: bool,
    legacy: bool,
) -> Result<bool, String> {
    // A reconnect, or the selected answering device, cannot migrate an
    // established conversation to another protocol.
    if let Some(protocol) = pinned {
        return Ok(protocol);
    }
    if modern && legacy && peer.is_none() {
        return Err(
            "Two different call sessions are active in this room. Wait for one to end.".into(),
        );
    }
    if modern && peer == Some(false) && !legacy {
        return Err(UNSUPPORTED.into());
    }
    if legacy && !modern {
        return Ok(false);
    }
    Ok(peer != Some(false))
}

impl Session {
    pub async fn select(
        room: &Room,
        pinned: Option<bool>,
        peer: Option<bool>,
    ) -> Result<Option<Self>, String> {
        let active = members(room).await?;
        let legacy = legacy_active(room).await?;
        if !choose(pinned, peer, !active.is_empty(), legacy)? {
            return Ok(None);
        }
        let existing = slot(room).await?;
        if existing == Some(false) {
            return Err(CLOSED.into());
        }
        let required = !active.is_empty() || pinned == Some(true);
        let levels = room.power_levels().await.map_err(|e| e.to_string())?;
        let user = room.own_user_id();
        if existing.is_none() && !levels.user_can_send_state(user, SLOT_EVENT.into()) {
            return if required {
                Err(CLOSED.into())
            } else {
                Ok(None)
            };
        }
        let client = room.client();
        let Some(local) = discover(&client).await? else {
            return if required {
                Err(UNSUPPORTED.into())
            } else {
                Ok(None)
            };
        };
        // This client has one LiveKit connection. Prefer an existing call's
        // SFU, using our own homeserver to authorize remote access as well.
        let mut published = active.iter().filter_map(|e| e.focus.as_ref());
        let focus = if let Some(first) = published.next() {
            if published.any(|f| f != first) {
                return Err("This call spans multiple LiveKit servers.".into());
            }
            first.clone()
        } else if let Some(first) = local.first() {
            first.clone()
        } else if required {
            return Err(UNSUPPORTED.into());
        } else {
            return Ok(None);
        };
        let encrypted = room.encryption_state().is_encrypted();
        if !levels.user_can_send_message(user, MEMBER.into())
            || (encrypted && !levels.user_can_send_message(user, "m.room.encrypted".into()))
        {
            return Err("Your role cannot join the MatrixRTC call.".into());
        }
        if existing.is_none() {
            let mut content = json!({"status":"open","application":{"type":"m.call"}});
            if encrypted {
                content["encryption"] = json!({"type":"m.per_member"});
            }
            room.send_state_event_raw(SLOT_EVENT, SLOT, content)
                .await
                .map_err(|e| e.to_string())?;
            // Wait for authoritative state, including any concurrently applied
            // close or encryption change, before advertising or starting media.
            tokio::time::timeout(Duration::from_secs(8), async {
                while slot(room).await?.is_none() {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Ok::<_, String>(())
            })
            .await
            .map_err(|_| "Waiting for MatrixRTC slot confirmation timed out.")??;
            if !is_open(room).await {
                return Err(CLOSED.into());
            }
        }
        Ok(Some(Self {
            room: room.clone(),
            id: uuid::Uuid::new_v4().to_string(),
            focus,
            encrypted,
            names: Default::default(),
            delay_id: Default::default(),
        }))
    }

    pub fn identity(&self) -> String {
        identity(self.room.own_user_id().as_str(), &self.id)
    }

    pub async fn valid(&self) -> bool {
        self.room.state() == RoomState::Joined
            && !self.room.is_tombstoned()
            && self.room.encryption_state().is_encrypted() == self.encrypted
            && is_open(&self.room).await
    }

    pub async fn joined(&self) -> bool {
        let Ok(entries) = members(&self.room).await else {
            return false;
        };
        for entry in entries {
            if entry.id == self.id
                && entry.focus.as_ref() == Some(&self.focus)
                && entry.own_device(&self.room.client()).await
            {
                return true;
            }
        }
        false
    }

    pub async fn token(&self) -> Result<VoiceJoinResult, String> {
        let mut request = rtc::token::Request::default();
        request.body = json!({
            "server_name": self.focus.server, "url": self.focus.url,
            "room_id": self.room.room_id(), "slot_id": SLOT, "member_id": self.id,
        });
        let response = self
            .room
            .client()
            .send(request)
            .with_request_config(config())
            .await
            .map_err(|e| format!("MatrixRTC authorization failed: {e}"))?;
        if response.jwt.is_empty() {
            return Err(UNSUPPORTED.into());
        }
        Ok(VoiceJoinResult {
            livekit_url: self.focus.url.clone(),
            jwt: response.jwt,
        })
    }

    fn content(&self, leave: Option<&str>) -> Value {
        let mut content = json!({
            "slot_id": SLOT, "sticky_key": self.id,
            "member": {"id":self.id, "membership": if leave.is_some() {"leave"} else {"join"}},
        });
        if let Some(reason) = leave {
            content["leave_reason"] = json!({"code":reason});
        } else {
            content["application"] = json!({"type":"m.call"});
            content["org.pax.device_id"] = json!(self.room.client().device_id());
            let mut focus = json!({"type":TRANSPORT, "url":self.focus.url});
            if self.focus.server != self.room.own_user_id().server_name().as_str() {
                focus["server_name"] = json!(self.focus.server);
            }
            content["transports"] = json!({"can_subscribe":[TRANSPORT], "published":[focus]});
        }
        content
    }

    pub async fn send(&self, leave: Option<&str>) -> Result<OwnedEventId, String> {
        if leave.is_none() && !self.valid().await {
            return Err(CLOSED.into());
        }
        let encryption = self
            .room
            .latest_encryption_state()
            .await
            .map_err(|e| e.to_string())?;
        if encryption.is_unknown() || (self.encrypted && !encryption.is_encrypted()) {
            return Err(CLOSED.into());
        }
        let txn = TransactionId::new();
        let send = self
            .room
            .send_raw(MEMBER, self.content(leave))
            .with_transaction_id(&txn)
            .with_request_config(config());
        send_message_event::v3::sticky(txn, LEASE_MS, send)
            .await
            .map(|sent| sent.response.event_id)
            .map_err(|e| format!("MatrixRTC membership failed: {e}"))
    }

    // Scheduling is optional. If the capability is missing, disabled, or the
    // quota is full, the sticky event still has a bounded lifetime.
    pub async fn schedule_leave(&self) -> Option<Duration> {
        use matrix_sdk::ruma::api::client::discovery::get_capabilities;
        let caps = self
            .room
            .client()
            .send(get_capabilities::v3::Request::new())
            .with_request_config(config())
            .await
            .ok()?
            .capabilities;
        let limits = caps.get("m.delayed_events")?;
        if limits["max_scheduled"].as_u64()? == 0 {
            return None;
        }
        let delay = limits["max_delay_ms"].as_u64()?.min(30_000);
        if delay < 15_000 || !self.valid().await {
            return None;
        }
        let txn = TransactionId::new();
        let send = self
            .room
            .send_raw(MEMBER, self.content(Some("delayed_leave")))
            .with_transaction_id(&txn)
            .with_request_config(config());
        let id = send_message_event::v3::delayed(txn, delay, LEASE_MS, async {
            send.await.map(|sent| sent.response)
        })
        .await
        .ok()??;
        if id.is_empty() {
            return None;
        }
        *self.delay_id.lock() = Some(id);
        Some(Duration::from_millis(delay))
    }

    pub async fn manage_delay(&self, action: &str) -> bool {
        let Some(id) = self.delay_id.lock().clone() else {
            return false;
        };
        let mut request = rtc::manage::Request::default();
        request.delay_id = id;
        request.action = action.into();
        self.room
            .client()
            .send(request)
            .with_request_config(config())
            .await
            .is_ok()
    }

    pub async fn leave(&self) -> Result<(), String> {
        let reason = if self.valid().await {
            "leave"
        } else {
            "slot_closed"
        };
        // Never cancel the safety timer until our explicit leave was accepted.
        self.send(Some(reason)).await?;
        self.manage_delay("cancel").await;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
