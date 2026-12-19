use super::*;
use crate::commands::{
    auth::SavedSession,
    pax_auth::{
        self,
        tests::{client, Server, TestDir, USER},
    },
};
use matrix_sdk::ruma::room_id;

const ROOM: &str = "!test:example.org";
const SENDER_ID: &str = "d10283bb-bc3e-4e2a-82d0-b53240df0492";

fn info() -> EncryptionInfo {
    EncryptionInfo {
        sender: UserId::parse(USER).unwrap(),
        sender_device: Some("A".into()),
        forwarder: None,
        algorithm_info: AlgorithmInfo::OlmV1Curve25519AesSha2 {
            curve25519_public_key_base64: "alice-key".into(),
        },
        verification_state: VerificationState::Verified,
    }
}

fn message(content: &Value) -> Raw<AnyToDeviceEvent> {
    Raw::from_json_string(
        json!({
            "type": KEY_EVENT, "sender": USER, "content":content,
        })
        .to_string(),
    )
    .unwrap()
}

#[test]
fn keys_require_authenticated_olm_and_matching_call() {
    let sender = Sender::new(19).unwrap();
    let content = sender.content(ROOM, SENDER_ID, "receiver");
    let raw = message(&content);
    let accepted = incoming(&raw, Some(info()), ROOM, "receiver").unwrap();
    assert_eq!(accepted.identity.as_str(), "@alice:example.org:A");
    assert_eq!(accepted.member.curve25519, "alice-key");
    assert_eq!(accepted.member.member_id, SENDER_ID);
    assert!(accepted.media.unwrap().key == sender.key);
    assert!(incoming(&raw, None, ROOM, "receiver").is_none());
    assert!(incoming(&raw, Some(info()), "!elsewhere:test", "receiver").is_none());
    assert!(incoming(&raw, Some(info()), ROOM, "previous-call").is_none());
    let mut wrong = info();
    wrong.sender = UserId::parse("@bob:example.org").unwrap();
    assert!(incoming(&raw, Some(wrong), ROOM, "receiver").is_none());
    let mut unsigned = info();
    unsigned.verification_state = VerificationState::Unverified(VerificationLevel::UnsignedDevice);
    assert!(incoming(&raw, Some(unsigned), ROOM, "receiver").is_none());
    let mut malformed = content.clone();
    malformed["media_key"]["key"] = json!("AQID");
    assert!(incoming(&message(&malformed), Some(info()), ROOM, "receiver").is_none());
    malformed = content;
    malformed["media_key"]["index"] = json!(17);
    assert!(incoming(&message(&malformed), Some(info()), ROOM, "receiver").is_none());
}

fn membership(device: &str, member: &Member) -> Value {
    json!({
        "type": MEMBER_EVENT, "sender":USER, "event_id":"$membership",
        "state_key": format!("_{USER}_{device}_m.call"), "origin_server_ts": voice_presence::now_ms(),
        "content": {"application":"m.call", "device_id":device, "scope":"m.room", "call_id":"",
            "focus_active":{"type":"livekit"}, "expires":60000, MEMBER_FIELD:member}
    })
}

#[test]
fn only_active_matching_device_memberships_qualify() {
    let member = Member {
        member_id: SENDER_ID.into(),
        curve25519: "alice-key".into(),
    };
    let mut state = membership("A", &member);
    let now = voice_presence::now_ms();
    assert!(member_from_state(&state, USER, "A", now) == Some(member));
    assert!(member_from_state(&state, USER, "B", now).is_none());
    assert!(member_from_state(&state, USER, "A", now + 60000).is_none());
    state["sender"] = json!("@bob:example.org");
    assert!(member_from_state(&state, USER, "A", now).is_none());
    state["sender"] = json!(USER);
    state["content"] = json!({});
    assert!(member_from_state(&state, USER, "A", now).is_none());
}

#[test]
fn native_receiver_rotation_rejects_replays_and_preserves_local_sender_index() {
    let provider = KeyProvider::new(Default::default());
    let local = ParticipantIdentity("local".into());
    let peer = ParticipantIdentity("remote".into());
    let mut receiver = Peer::new(Member {
        member_id: SENDER_ID.into(),
        curve25519: "public".into(),
    });
    let local_key = generate_key().unwrap();
    assert!(provider.set_key(&local, 5, local_key.to_vec()));
    let first = generate_key().unwrap();
    let second = generate_key().unwrap();
    assert!(first != second);
    for (generation, key) in [
        (15, first.clone()),
        (16, second.clone()),
        (15, first.clone()),
        (16, first.clone()),
    ] {
        receiver
            .install(&provider, &peer, MediaKey { generation, key })
            .unwrap();
    }
    assert_eq!(provider.get_latest_key_index(), 5);
    assert!(provider.get_key(&local, 5).unwrap() == *local_key);
    assert!(provider.get_key(&peer, 0).unwrap() == *second);
    assert!(provider.get_key(&peer, 15).unwrap() == *first);
    receiver.retiring[0].1 = Instant::now();
    receiver.retire(&provider, &peer, false).unwrap();
    assert!(provider.get_key(&peer, 15).unwrap() != *first);
    receiver.retire(&provider, &peer, true).unwrap();
    assert!(provider.get_key(&peer, 0).unwrap() != *second);
}

#[tokio::test]
async fn two_devices_exchange_a_key_through_olm_and_install_it_only_after_membership_sync() {
    let server = Server::start().await;
    let dir = TestDir::new();
    let http = reqwest::Client::new();
    let keys = pax_auth::derive(USER, "test recovery password")
        .await
        .unwrap();
    {
        let mut mock = server.state.lock().unwrap();
        mock.credential = Some(keys.credential.to_string());
        mock.joined_test_room = true;
        mock.route_overrides.insert(
            (
                "GET".into(),
                format!("/_matrix/client/v3/rooms/{ROOM}/members"),
            ),
            (
                200,
                json!({"chunk":[{"type":"m.room.member", "sender":USER,
                "state_key":USER, "origin_server_ts":2, "event_id":"$me",
                "content":{"membership":"join"}}]}),
            ),
        );
    }
    let session = |id: &str| SavedSession {
        user_id: USER.into(),
        device_id: id.into(),
        access_token: id.into(),
        refresh_token: None,
    };
    let a = client(&server.home, &dir.0.join("A"), session("A")).await;
    pax_auth::complete_enrollment(&http, &a, &keys, true)
        .await
        .unwrap();
    let b = client(&server.home, &dir.0.join("B"), session("B")).await;
    pax_auth::complete_enrollment(&http, &b, &keys, false)
        .await
        .unwrap();
    let user = UserId::parse(USER).unwrap();
    for c in [&a, &b] {
        c.encryption().request_user_identity(&user).await.unwrap();
    }

    let room_id = room_id!("!test:example.org");
    let sender = CallSecurity::prepare(a.get_room(room_id).unwrap())
        .await
        .unwrap();
    let mut receiver = CallSecurity::prepare(b.get_room(room_id).unwrap())
        .await
        .unwrap();
    assert_eq!(
        receiver.options().encryption.unwrap().encryption_type,
        EncryptionType::Gcm
    );
    let sender = sender.encrypted.unwrap();
    let receiver = receiver.encrypted.as_mut().unwrap();
    let device = a
        .encryption()
        .get_device(&user, "B".into())
        .await
        .unwrap()
        .unwrap();
    assert!(check_device(&device).is_some());
    {
        let mut mock = server.state.lock().unwrap();
        // Return one of B's real SDK-generated signed one-time keys.
        let (name, key) = mock
            .requests
            .iter()
            .rev()
            .filter(|(_, path, _)| path.ends_with("/keys/upload"))
            .find_map(|(_, _, body)| body["one_time_keys"].as_object()?.iter().next())
            .map(|(k, v)| (k.clone(), v.clone()))
            .expect("device B uploaded a one-time key");
        mock.route_overrides.insert(
            ("POST".into(), "/_matrix/client/v3/keys/claim".into()),
            (
                200,
                json!({"one_time_keys":{USER:{"B":{name:key}}},"failures":{}}),
            ),
        );
    }
    let content = sender
        .sender
        .content(ROOM, &sender.member.member_id, &receiver.member.member_id);
    assert!(send(&a, &device, KEY_EVENT, content.clone()).await);
    {
        let mut mock = server.state.lock().unwrap();
        let body = mock
            .requests
            .iter()
            .rev()
            .find(|(_, path, _)| path.contains("/sendToDevice/m.room.encrypted/"))
            .unwrap()
            .2
            .clone();
        assert!(!body
            .to_string()
            .contains(content["media_key"]["key"].as_str().unwrap()));
        assert_eq!(body["messages"][USER].as_object().unwrap().len(), 1);
        let ciphertext = &body["messages"][USER]["B"];
        assert_eq!(ciphertext["algorithm"], "m.olm.v1.curve25519-aes-sha2");
        mock.route_overrides.insert(("GET".into(),"/_matrix/client/v3/sync".into()), (200,json!({
            "next_batch":"keys","to_device":{"events":[{"type":"m.room.encrypted","sender":USER,"content":ciphertext}]}
        })));
    }
    b.sync_once(Default::default()).await.unwrap();
    let mut exchange = Exchange::default();
    exchange.receive(receiver).unwrap();
    assert_eq!(exchange.pending.len(), 1);
    assert!(exchange.peers.is_empty());
    let mut spoof = sender.member.clone();
    spoof.curve25519 = "mismatched".into();
    exchange
        .peers
        .insert(sender.local.clone(), Peer::new(spoof));
    exchange.receive(receiver).unwrap();
    assert!(!exchange.peers[&sender.local].confirmed);
    server.state.lock().unwrap().route_overrides.insert(("GET".into(),"/_matrix/client/v3/sync".into()), (200,json!({
        "next_batch":"membership","rooms":{"join":{ROOM:{"timeline":{"events":[membership("A",&sender.member)]}}}}
    })));
    b.sync_once(Default::default()).await.unwrap();
    let (member, _) = recipient(&b.get_room(room_id).unwrap(), &sender.local)
        .await
        .unwrap();
    let mut members = HashMap::from([(sender.local.clone(), member)]);
    exchange.reconcile(members.clone(), receiver).unwrap();
    let peer = exchange.peers.get_mut(&sender.local).unwrap();
    let (event, proof) = peer.outgoing(ROOM, receiver).unwrap();
    assert_eq!(event, CONFIRM_EVENT);
    assert!(proof.get("media_key").is_none());
    exchange.receive(receiver).unwrap();
    let peer = exchange.peers.get_mut(&sender.local).unwrap();
    assert!(peer.confirmed);
    assert_eq!(peer.outgoing(ROOM, receiver).unwrap().0, KEY_EVENT);
    assert!(receiver.provider.get_key(&sender.local, 0).unwrap() == *sender.sender.key);

    let original = receiver.sender.key.clone();
    exchange.reconcile(members.clone(), receiver).unwrap();
    assert!(receiver.sender.key == original);
    receiver.sender.created -= ROTATE_AFTER;
    exchange.reconcile(members.clone(), receiver).unwrap();
    assert!(receiver.sender.key != original);
    assert!(exchange.activate_at.unwrap() > Instant::now());

    // A new join allows a grace period. Removal supersedes it immediately.
    members.insert(
        ParticipantIdentity("another".into()),
        receiver.member.clone(),
    );
    exchange.reconcile(members.clone(), receiver).unwrap();
    assert!(exchange.activate_at.unwrap() > Instant::now());
    let previous = receiver.sender.key.clone();
    members.remove(&sender.local);
    exchange.reconcile(members, receiver).unwrap();
    assert!(receiver.sender.key != previous);
    assert!(exchange.activate_at.unwrap() <= Instant::now());
    assert!(receiver.provider.get_key(&sender.local, 0).unwrap() != *sender.sender.key);
}

#[tokio::test]
async fn enabling_encryption_invalidates_a_plain_call_and_blocks_unsigned_device_rejoin() {
    let server = Server::start().await;
    let dir = TestDir::new();
    let sync = ("GET".to_string(), "/_matrix/client/v3/sync".to_string());
    let room_id = room_id!("!test:example.org");
    server.state.lock().unwrap().route_overrides.insert(
        sync.clone(),
        (
            200,
            json!({
                "next_batch":"plain","rooms":{"join":{ROOM:{"state":{"events":[
                    {"type":"m.room.create","sender":USER,"state_key":"","event_id":"$create",
                        "origin_server_ts":1,"content":{"room_version":"10","creator":USER}},
                    {"type":"m.room.member","sender":USER,"state_key":USER,"event_id":"$self",
                        "origin_server_ts":2,"content":{"membership":"join"}}
                ]}}}}
            }),
        ),
    );
    let sdk = client(
        &server.home,
        &dir.0,
        SavedSession {
            user_id: USER.into(),
            device_id: "TEST".into(),
            access_token: "token".into(),
            refresh_token: None,
        },
    )
    .await;
    let call = CallSecurity::prepare(sdk.get_room(room_id).unwrap())
        .await
        .unwrap();
    assert!(call.room_valid());
    assert!(call.options().encryption.is_none());
    assert!(call.member().is_none());
    {
        let mut mock = server.state.lock().unwrap();
        mock.route_overrides.insert(
            sync,
            (
                200,
                json!({
                    "next_batch":"encrypted","rooms":{"join":{ROOM:{"timeline":{"events":[
                        {"type":"m.room.encryption","sender":USER,"state_key":"","event_id":"$e2e",
                            "origin_server_ts":3,"content":{"algorithm":"m.megolm.v1.aes-sha2"}}
                    ]}}}}
                }),
            ),
        );
        mock.route_overrides.insert(
            (
                "GET".into(),
                format!("/_matrix/client/v3/rooms/{ROOM}/members"),
            ),
            (200, json!({"chunk":[]})),
        );
    }
    sdk.sync_once(Default::default()).await.unwrap();
    assert!(!call.room_valid());
    let result = CallSecurity::prepare(sdk.get_room(room_id).unwrap()).await;
    assert!(matches!(result, Err(message) if message.contains("Verify this device")));
}

#[test]
fn standard_olm_keys_use_the_authenticated_sender_and_support_wraparound() {
    let mut content = json!({"room_id":ROOM, "member_id":SENDER_ID,
        "media_key":{"index":255, "key":STANDARD_NO_PAD.encode([42; 32])}});
    let raw = message(&content);
    assert!(incoming_for(&raw, None, ROOM, None).is_none());
    assert!(incoming_for(&raw, Some(info()), ROOM, Some("legacy")).is_none());
    let first = incoming_for(&raw, Some(info()), ROOM, None).unwrap();
    assert_eq!(
        first.identity.as_str(),
        matrix_rtc::identity(USER, SENDER_ID)
    );
    let mut peer = Peer::new(first.member);
    peer.ring = 256;
    let provider = KeyProvider::new(KeyProviderOptions {
        hkdf: true,
        ratchet_window_size: 0,
        ..Default::default()
    });
    peer.install(&provider, &first.identity, first.media.unwrap())
        .unwrap();
    content["media_key"]["index"] = json!(256);
    assert!(incoming_for(&message(&content), Some(info()), ROOM, None).is_none());
    content["media_key"]["index"] = json!(0);
    let next = incoming_for(&message(&content), Some(info()), ROOM, None).unwrap();
    peer.install(&provider, &first.identity, next.media.unwrap())
        .unwrap();
    assert_eq!(peer.received, Some(256));
    let replay = incoming_for(&raw, Some(info()), ROOM, None).unwrap();
    peer.install(&provider, &first.identity, replay.media.unwrap())
        .unwrap();
    assert_eq!(peer.received, Some(256));
    peer.retire(&provider, &first.identity, true).unwrap();
}
