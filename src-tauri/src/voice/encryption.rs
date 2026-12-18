//! Per-sender LiveKit media keys for MatrixRTC and legacy MSC3401 calls.
//! Only a fresh membership identifier and a public device key go into state.
//! The actual keys travel by Olm directly between participating Matrix devices.
use std::{collections::HashMap, time::Duration};

use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use chacha20poly1305::aead::rand_core::{OsRng, RngCore};
use livekit::{
    e2ee::{
        key_provider::{KeyProvider, KeyProviderOptions},
        E2eeOptions, EncryptionType,
    },
    id::ParticipantIdentity,
    RoomOptions,
};
use matrix_sdk::{
    deserialized_responses::{AlgorithmInfo, EncryptionInfo, VerificationLevel, VerificationState},
    encryption::identities::Device,
    event_handler::EventHandlerDropGuard,
    ruma::{
        events::{room::member::MembershipState, AnyToDeviceEvent},
        serde::Raw,
        UserId,
    },
    EncryptionState, Room, RoomState,
};
use matrix_sdk_crypto::CollectStrategy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::{
    sync::mpsc,
    task::JoinSet,
    time::{Instant, MissedTickBehavior},
};
use zeroize::Zeroizing;

use crate::{matrix_rtc, voice_presence};

// MSC3401 state is public. Require an Olm-authenticated confirmation bound to
// both fresh memberships before handing the peer any usable media key.
const CONFIRM_EVENT: &str = "org.pax.livekit.member";
const KEY_EVENT: &str = "m.rtc.encryption_key";
const MEMBER_EVENT: &str = "org.matrix.msc3401.call.member";
pub(crate) const MEMBER_FIELD: &str = "org.pax.livekit.encryption";
const ROTATE_AFTER: Duration = Duration::from_secs(600);
const SWITCH_DELAY: Duration = Duration::from_secs(5);
const KEY_TIMEOUT: Duration = Duration::from_secs(30);
const RING_SIZE: u64 = 16; // Native WebRTC DEFAULT_KEYRING_SIZE
const KEY_ERROR: &str = "Could not establish encrypted call media. Check device verification and update Pax on both devices.";
const ROOM_CHANGED: &str = "Room access or encryption changed. Rejoin the call.";

type Key = Zeroizing<Vec<u8>>;

fn generate_key() -> Result<Key, &'static str> {
    let mut key = Zeroizing::new(vec![0; 32]);
    OsRng.try_fill_bytes(&mut *key).map_err(|_| KEY_ERROR)?;
    Ok(key)
}

#[derive(Clone, Eq, PartialEq, Deserialize, Serialize)]
pub(crate) struct Member {
    member_id: String,
    curve25519: String,
}

struct Incoming {
    identity: ParticipantIdentity,
    member: Member,
    media: Option<MediaKey>,
}

struct MediaKey {
    generation: u64,
    key: Key,
}

#[cfg(test)]
fn incoming(
    raw: &Raw<AnyToDeviceEvent>,
    info: Option<EncryptionInfo>,
    room: &str,
    receiver: &str,
) -> Option<Incoming> {
    incoming_for(raw, info, room, Some(receiver))
}

fn incoming_for(
    raw: &Raw<AnyToDeviceEvent>,
    info: Option<EncryptionInfo>,
    room: &str,
    legacy: Option<&str>,
) -> Option<Incoming> {
    let info = info?;
    let AlgorithmInfo::OlmV1Curve25519AesSha2 {
        curve25519_public_key_base64,
    } = info.algorithm_info
    else {
        return None;
    };
    if !matches!(
        info.verification_state,
        VerificationState::Verified
            | VerificationState::Unverified(VerificationLevel::UnverifiedIdentity)
    ) {
        return None;
    }
    let device = info.sender_device?;
    let event: Value = raw.deserialize_as().ok()?;
    let content = &event["content"];
    if event["sender"] != info.sender.as_str()
        || content["room_id"] != room
        || legacy.is_some_and(|receiver| content["org.pax.recipient"] != receiver)
        || (legacy.is_some() && device.as_str().contains(':'))
    {
        return None;
    }
    let media = match event["type"].as_str()? {
        KEY_EVENT => Some(parse_media_key(content, legacy.is_some())?),
        CONFIRM_EVENT if legacy.is_some() => None,
        _ => return None,
    };
    Some(Incoming {
        identity: if legacy.is_some() {
            format!("{}:{device}", info.sender)
        } else {
            matrix_rtc::identity(info.sender.as_str(), content["member_id"].as_str()?)
        }
        .into(),
        member: Member {
            member_id: content["member_id"].as_str()?.to_owned(),
            curve25519: curve25519_public_key_base64,
        },
        media,
    })
}

fn parse_media_key(content: &Value, legacy: bool) -> Option<MediaKey> {
    let media = &content["media_key"];
    let index = media["index"].as_u64()?;
    let generation = if legacy {
        let generation = content["org.pax.generation"].as_u64()?;
        if index != generation % RING_SIZE {
            return None;
        }
        generation
    } else {
        if index > 255 {
            return None;
        }
        index
    };
    let key = Zeroizing::new(STANDARD_NO_PAD.decode(media["key"].as_str()?).ok()?);
    if key.len() < 32 || (legacy && key.len() != 32) {
        return None;
    }
    Some(MediaKey { generation, key })
}

async fn rtc_device(room: &Room, entry: &matrix_rtc::Entry) -> Option<Device> {
    let user = UserId::parse(&entry.sender).ok()?;
    let curve = entry.curve.as_ref()?;
    let devices = room
        .client()
        .encryption()
        .get_user_devices(&user)
        .await
        .ok()?;
    let mut matches = devices
        .devices()
        .filter(|device| check_device(device).as_ref() == Some(curve));
    let device = matches.next()?;
    matches.next().is_none().then_some(device)
}

fn check_device(device: &Device) -> Option<String> {
    if device.is_deleted() || device.is_blacklisted() || !device.is_cross_signed_by_owner() {
        return None;
    }
    Some(device.curve25519_key()?.to_base64())
}

fn member_from_state(event: &Value, user: &str, device: &str, now: u64) -> Option<Member> {
    let content = &event["content"];
    if event["sender"] != user
        || event["state_key"] != format!("_{user}_{device}_m.call")
        || content["device_id"] != device
        || content["application"] != "m.call"
        || content["call_id"] != ""
        || content["scope"] != "m.room"
        || content["focus_active"]["type"] != "livekit"
        || !matches!(voice_presence::active_membership(event, now), Some(Some(_)))
    {
        return None;
    }
    let member: Member = serde_json::from_value(content[MEMBER_FIELD].clone()).ok()?;
    uuid::Uuid::parse_str(&member.member_id).ok()?;
    Some(member)
}

async fn recipient(room: &Room, identity: &ParticipantIdentity) -> Option<(Member, Device)> {
    // The SFU identity is only a lookup hint. Never send to a whole user or
    // trust a device ID or public key supplied by the SFU alone.
    let (user, id) = identity.as_str().rsplit_once(':')?;
    let user = UserId::parse(user).ok()?;
    if id.is_empty()
        || *room.get_member_no_sync(&user).await.ok()??.membership() != MembershipState::Join
    {
        return None;
    }
    let event = room
        .get_state_event(MEMBER_EVENT.into(), &format!("_{user}_{id}_m.call"))
        .await
        .ok()??;
    let member = member_from_state(
        &serde_json::to_value(event).ok()?,
        user.as_str(),
        id,
        voice_presence::now_ms(),
    )?;
    let device = room
        .client()
        .encryption()
        .get_device(&user, id.into())
        .await
        .ok()??;
    (check_device(&device)? == member.curve25519).then_some((member, device))
}

struct Sender {
    key: Key,
    generation: u64,
    created: Instant,
}

impl Sender {
    fn new(generation: u64) -> Result<Self, &'static str> {
        Ok(Self {
            key: generate_key()?,
            generation,
            created: Instant::now(),
        })
    }

    fn content(&self, room: &str, member_id: &str, recipient_id: &str) -> Value {
        json!({
            "room_id": room, "member_id": member_id,
            "media_key": { "index": self.generation % RING_SIZE, "key": STANDARD_NO_PAD.encode(&*self.key) },
            "org.pax.generation": self.generation,
            "org.pax.recipient": recipient_id,
        })
    }
}

struct EncryptedCall {
    modern: bool,
    local: ParticipantIdentity,
    member: Member,
    provider: KeyProvider,
    sender: Sender,
    inbox: mpsc::Receiver<Incoming>,
    _handler: EventHandlerDropGuard,
}

pub(crate) struct CallSecurity {
    pub(super) rtc: Option<matrix_rtc::Session>,
    room: Room,
    encrypted: Option<EncryptedCall>,
}

impl CallSecurity {
    #[cfg(test)]
    pub async fn prepare(room: Room) -> Result<Self, String> {
        Self::for_session(room, None).await
    }

    pub async fn for_session(room: Room, rtc: Option<matrix_rtc::Session>) -> Result<Self, String> {
        let modern = rtc.is_some();
        let state = room
            .latest_encryption_state()
            .await
            .map_err(|_| ROOM_CHANGED)?;
        if state.is_unknown()
            || rtc
                .as_ref()
                .is_some_and(|r| r.encrypted != state.is_encrypted())
        {
            return Err(ROOM_CHANGED.into());
        }
        if matches!(state, EncryptionState::NotEncrypted) {
            return Ok(Self {
                room,
                rtc,
                encrypted: None,
            });
        }
        let client = room.client();
        room.sync_members()
            .await
            .map_err(|_| "Unable to confirm encrypted call membership.")?;
        let own = client
            .encryption()
            .get_own_device()
            .await
            .ok()
            .flatten()
            .ok_or(KEY_ERROR)?;
        if !own.is_verified_with_cross_signing() {
            return Err("Verify this device before joining an encrypted call.".into());
        }
        if !modern && own.device_id().as_str().contains(':') {
            return Err(KEY_ERROR.into());
        }
        let local = rtc
            .as_ref()
            .map(matrix_rtc::Session::identity)
            .unwrap_or_else(|| format!("{}:{}", own.user_id(), own.device_id()))
            .into();
        let member = Member {
            member_id: rtc
                .as_ref()
                .map(|r| r.id.clone())
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            curve25519: check_device(&own)
                .ok_or("Verify this device before joining an encrypted call.")?,
        };
        let sender = Sender::new(0)?;
        let provider = KeyProvider::new(KeyProviderOptions {
            // Every rotation uses independent, randomly generated key material.
            hkdf: modern,
            ratchet_window_size: 0,
            ..Default::default()
        });
        if !provider.set_key(&local, 0, sender.key.to_vec()) {
            return Err(KEY_ERROR.into());
        }

        // Listen before advertising membership. Key delivery may beat either
        // the Matrix membership sync or the initial LiveKit participant list.
        let (tx, inbox) = mpsc::channel(256);
        let room_id = room.room_id().to_owned();
        let receiver = member.member_id.clone();
        let handler = client.add_event_handler(
            move |raw: Raw<AnyToDeviceEvent>, info: Option<EncryptionInfo>| {
                if let Some(key) = incoming_for(
                    &raw,
                    info,
                    room_id.as_str(),
                    (!modern).then_some(receiver.as_str()),
                ) {
                    let _ = tx.try_send(key);
                }
                std::future::ready(())
            },
        );
        let encrypted = EncryptedCall {
            modern,
            local,
            member,
            sender,
            provider,
            inbox,
            _handler: client.event_handler_drop_guard(handler),
        };
        Ok(Self {
            room,
            rtc,
            encrypted: Some(encrypted),
        })
    }

    pub fn member(&self) -> Option<&Member> {
        self.encrypted.as_ref().map(|call| &call.member)
    }

    pub fn options(&self) -> RoomOptions {
        let mut options = RoomOptions::default();
        options.encryption = self.encrypted.as_ref().map(|call| E2eeOptions {
            encryption_type: EncryptionType::Gcm,
            key_provider: call.provider.clone(),
        });
        options
    }

    fn room_valid(&self) -> bool {
        let state = self.room.encryption_state();
        self.room.state() == RoomState::Joined
            && !self.room.is_tombstoned()
            && !state.is_unknown()
            && state.is_encrypted() == self.encrypted.is_some()
    }

    pub fn validate(&self, live: &livekit::Room) -> Result<(), &'static str> {
        if !self.room_valid()
            || self.rtc.as_ref().is_some_and(|session| {
                live.local_participant().identity().as_str() != session.identity()
            })
        {
            return Err(ROOM_CHANGED);
        }
        if let Some(call) = &self.encrypted {
            if live.local_participant().identity() != call.local
                || !live.e2ee_manager().enabled()
                || live.e2ee_manager().encryption_type() != EncryptionType::Gcm
            {
                return Err(KEY_ERROR);
            }
        }
        Ok(())
    }

    pub async fn monitor(
        mut self,
        live: &livekit::Room,
        changed: &tokio::sync::Notify,
    ) -> &'static str {
        let mut updates = self.room.subscribe_to_updates();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut exchange = Exchange::default();
        loop {
            tokio::select! {
                update = updates.recv() => {
                    // Stop clear media as soon as Matrix reports encryption,
                    // without waiting for the next key maintenance tick.
                    if matches!(update, Err(tokio::sync::broadcast::error::RecvError::Closed))
                        || !self.room_valid()
                    {
                        return ROOM_CHANGED;
                    }
                    if self.rtc.is_none() { continue; }
                }
                _ = tick.tick() => {}
                _ = changed.notified() => {}
            }
            if let Err(reason) = self.validate(live) {
                return reason;
            }
            let rtc = if let Some(session) = &self.rtc {
                if !session.valid().await {
                    return ROOM_CHANGED;
                }
                let Ok(entries) = matrix_rtc::members(&self.room).await else {
                    return ROOM_CHANGED;
                };
                let mut current = Vec::new();
                let mut names = HashMap::new();
                for entry in entries {
                    if entry.id == session.id && entry.sender == self.room.own_user_id().as_str() {
                        continue;
                    }
                    if entry
                        .focus
                        .as_ref()
                        .is_some_and(|focus| focus != &session.focus)
                    {
                        return "This call requires more than one LiveKit server.";
                    }
                    let device = if session.encrypted {
                        rtc_device(&self.room, &entry).await
                    } else {
                        None
                    };
                    let device_id = if session.encrypted {
                        device.as_ref().map(|d| d.device_id().as_str())
                    } else {
                        entry.device.as_deref()
                    };
                    let name = device_id
                        .map(|d| format!("{}:{d}", entry.sender))
                        .unwrap_or_else(|| entry.sender.clone());
                    names.insert(entry.identity(), name);
                    if let Some(device) = device {
                        current.push((
                            ParticipantIdentity::from(entry.identity()),
                            Member {
                                member_id: entry.id,
                                curve25519: entry.curve.unwrap_or_default(),
                            },
                            device,
                        ));
                    }
                }
                *session.names.write() = names;
                Some(current)
            } else {
                None
            };
            if let Some(call) = &mut self.encrypted {
                if let Err(reason) = exchange.update(&self.room, live, call, rtc).await {
                    return reason;
                }
            }
        }
    }
}

struct Peer {
    ring: u64,
    member: Member,
    confirmed: bool,
    received: Option<u64>,
    retiring: Vec<(u64, Instant)>,
    requested: Option<Instant>,
    in_flight: bool,
    sent: bool,
}

impl Peer {
    fn new(member: Member) -> Self {
        Self {
            member,
            ring: RING_SIZE,
            confirmed: false,
            received: None,
            retiring: Vec::new(),
            requested: None,
            in_flight: false,
            sent: false,
        }
    }

    fn install(
        &mut self,
        provider: &KeyProvider,
        id: &ParticipantIdentity,
        mut media: MediaKey,
    ) -> Result<(), &'static str> {
        if self.ring == 256 {
            if let Some(previous) = self.received {
                let advance = (media.generation + 256 - previous % 256) % 256;
                if advance == 0 || advance >= 128 {
                    return Ok(());
                }
                media.generation = previous + advance;
            }
        }
        if self.received.is_some_and(|last| last >= media.generation) {
            return Ok(());
        }
        let slot = media.generation % self.ring;
        if !provider.set_remote_key(id, slot as i32, media.key.to_vec()) {
            return Err(KEY_ERROR);
        }
        // Leave the previous slot readable while the sender distributes its next key.
        // Never erase a newer key if its native slot has since been reused.
        if let Some(previous) = self.received.replace(media.generation) {
            self.retiring
                .push((previous, Instant::now() + SWITCH_DELAY * 2));
        }
        self.retiring
            .retain(|(generation, _)| generation % self.ring != slot);
        Ok(())
    }

    fn retire(
        &mut self,
        provider: &KeyProvider,
        id: &ParticipantIdentity,
        left: bool,
    ) -> Result<(), &'static str> {
        if left {
            if let Some(generation) = self.received.take() {
                invalidate(provider, id, generation % self.ring)?;
            }
        }
        let now = Instant::now();
        while self
            .retiring
            .first()
            .is_some_and(|(_, expiry)| left || *expiry <= now)
        {
            let (generation, _) = self.retiring.remove(0);
            invalidate(provider, id, generation % self.ring)?;
        }
        Ok(())
    }

    fn outgoing(&mut self, room: &str, call: &EncryptedCall) -> Option<(&'static str, Value)> {
        if self.in_flight || self.sent {
            return None;
        }
        let member = &call.member.member_id;
        let recipient = &self.member.member_id;
        if call.modern {
            return Some((
                KEY_EVENT,
                json!({
                    "room_id": room, "member_id": member,
                    "media_key": { "index": call.sender.generation % 256, "key": STANDARD_NO_PAD.encode(&*call.sender.key) }
                }),
            ));
        }
        if self.confirmed {
            return Some((KEY_EVENT, call.sender.content(room, member, recipient)));
        }
        if self.requested.is_some_and(|t| t.elapsed() < SWITCH_DELAY) {
            return None;
        }
        self.requested = Some(Instant::now());
        Some((
            CONFIRM_EVENT,
            json!({
                "room_id": room, "member_id": member, "org.pax.recipient": recipient,
            }),
        ))
    }
}

#[derive(Default)]
struct Exchange {
    peers: HashMap<ParticipantIdentity, Peer>,
    pending: Vec<(Instant, Incoming)>,
    missing_since: HashMap<ParticipantIdentity, Instant>,
    deliveries: JoinSet<(ParticipantIdentity, bool)>,
    activate_at: Option<Instant>,
}

impl Exchange {
    // Changing the membership nonce or device key counts as a departure.
    // Delay ordinary rotations for Olm delivery, but never keep using a
    // key shared with a departed participant while waiting for remaining peers.
    fn reconcile(
        &mut self,
        members: HashMap<ParticipantIdentity, Member>,
        call: &mut EncryptedCall,
    ) -> Result<(), &'static str> {
        let first = self.peers.is_empty();
        let mut departed = false;
        for (id, peer) in &mut self.peers {
            let left = members.get(id) != Some(&peer.member);
            departed |= left;
            peer.retire(&call.provider, id, left)?;
        }
        if !departed
            && members.len() == self.peers.len()
            && call.sender.created.elapsed() < ROTATE_AFTER
        {
            return Ok(());
        }

        self.peers
            .retain(|id, peer| members.get(id) == Some(&peer.member));
        self.deliveries = JoinSet::new();
        for (id, member) in members {
            let peer = self.peers.entry(id).or_insert_with(|| Peer::new(member));
            if call.modern {
                peer.ring = 256;
            }
            peer.in_flight = false;
            peer.sent = false;
            peer.requested = None;
        }
        // The initial random key has never been shared. Distribute it as
        // soon as the first peer joins instead of silencing both microphones
        // for the normal rotation grace period.
        if call.modern && first && call.sender.created.elapsed() < ROTATE_AFTER {
            self.activate_at = None;
            return Ok(());
        }
        call.sender = Sender::new(call.sender.generation + 1)?;
        let delay = if (first && !call.modern) || departed {
            Duration::ZERO
        } else {
            SWITCH_DELAY
        };
        self.activate_at = Some(call.sender.created + delay);
        Ok(())
    }

    async fn update(
        &mut self,
        room: &Room,
        live: &livekit::Room,
        call: &mut EncryptedCall,
        rtc: Option<Vec<(ParticipantIdentity, Member, Device)>>,
    ) -> Result<(), &'static str> {
        let participants = live.remote_participants();
        let mut members = HashMap::new();
        let mut devices = Vec::new();
        if let Some(current) = rtc {
            // Share with the device which established the Megolm session,
            // independent of whether the SFU participant has arrived yet.
            for (identity, member, device) in current {
                members.insert(identity.clone(), member);
                devices.push((identity, device));
            }
        } else {
            for identity in participants.keys().filter(|id| **id != call.local) {
                if let Some((member, device)) = recipient(room, identity).await {
                    members.insert(identity.clone(), member);
                    devices.push((identity.clone(), device));
                }
            }
        }
        self.reconcile(members, call)?;
        if self.activate_at.is_some_and(|when| when <= Instant::now()) {
            if !live.e2ee_manager().set_sender_key(
                &call.local,
                (call.sender.generation % if call.modern { 256 } else { RING_SIZE }) as i32,
                call.sender.key.to_vec(),
            ) {
                return Err(KEY_ERROR);
            }
            self.activate_at = None;
        }

        while let Some(result) = self.deliveries.try_join_next() {
            let (id, delivered_key) = result.map_err(|_| KEY_ERROR)?;
            if let Some(peer) = self.peers.get_mut(&id) {
                peer.in_flight = false;
                peer.sent = delivered_key;
            }
        }
        self.receive(call)?;
        for (id, device) in devices {
            let peer = self.peers.get_mut(&id).ok_or(KEY_ERROR)?;
            let Some((event, content)) = peer.outgoing(room.room_id().as_str(), call) else {
                continue;
            };
            let client = room.client();
            peer.in_flight = true;
            self.deliveries.spawn(async move {
                let delivered = send(&client, &device, event, content).await;
                (id, event == KEY_EVENT && delivered)
            });
        }
        self.missing_since
            .retain(|id, _| participants.contains_key(id));
        for id in participants.keys() {
            if self
                .peers
                .get(id)
                .is_some_and(|peer| peer.received.is_some() && peer.sent)
            {
                self.missing_since.remove(id);
            } else if self
                .missing_since
                .entry(id.clone())
                .or_insert_with(Instant::now)
                .elapsed()
                >= KEY_TIMEOUT
            {
                return Err(KEY_ERROR);
            }
        }
        Ok(())
    }

    fn receive(&mut self, call: &mut EncryptedCall) -> Result<(), &'static str> {
        self.pending.retain(|(at, _)| at.elapsed() < KEY_TIMEOUT);
        while self.pending.len() < 256 {
            let Ok(key) = call.inbox.try_recv() else {
                break;
            };
            self.pending.push((Instant::now(), key));
        }
        let mut waiting = Vec::new();
        for (at, key) in self.pending.drain(..) {
            let Some(peer) = self
                .peers
                .get_mut(&key.identity)
                .filter(|peer| peer.member == key.member)
            else {
                waiting.push((at, key));
                continue;
            };
            peer.confirmed = true;
            if let Some(media) = key.media {
                peer.install(&call.provider, &key.identity, media)?;
            } else {
                // The other end may have missed a key during a reconnect.
                peer.sent = false;
            }
        }
        self.pending = waiting;
        Ok(())
    }
}

async fn send(client: &matrix_sdk::Client, device: &Device, event: &str, content: Value) -> bool {
    let Ok(raw) = Raw::from_json_string(content.to_string()) else {
        return false;
    };
    client
        .encryption()
        .encrypt_and_send_raw_to_device(
            vec![device],
            event,
            raw,
            CollectStrategy::IdentityBasedStrategy,
        )
        .await
        .is_ok_and(|failed| failed.is_empty())
}

// The native provider has no delete operation. Overwrite a retired receive
// slot with unrelated random material so removed senders cannot keep using it.
fn invalidate(
    provider: &KeyProvider,
    id: &ParticipantIdentity,
    generation: u64,
) -> Result<(), &'static str> {
    provider
        .set_remote_key(id, generation as i32, generate_key()?.to_vec())
        .then_some(())
        .ok_or(KEY_ERROR)
}

#[cfg(test)]
mod tests;
