//! Keep peer trust in the Matrix crypto store. A pinned identity is familiar,
//! but only a signature from our user-signing key makes it verified.
use std::{sync::Arc, time::Duration};

use futures_util::{stream, StreamExt};
use matrix_sdk::{
    encryption::identities::UserIdentity,
    ruma::{OwnedUserId, UserId},
    Client, Room, RoomMemberships,
};
use matrix_sdk_crypto::{IdentityState, RoomIdentityProvider};
use serde::Serialize;
use tauri::{Emitter, State};
use tokio::time::timeout;

use super::identity::master_key;
use crate::{
    commands::{fmt_error_chain, get_client, resolve_room},
    AppState,
};

#[derive(Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum Trust {
    Unverified,
    Verified,
    Changed,
    VerificationLost,
}

impl From<IdentityState> for Trust {
    fn from(state: IdentityState) -> Self {
        match state {
            IdentityState::Pinned => Self::Unverified,
            IdentityState::Verified => Self::Verified,
            IdentityState::PinViolation => Self::Changed,
            IdentityState::VerificationViolation => Self::VerificationLost,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerIdentity {
    fingerprint: String,
    trust: Trust,
}

fn peer_id(client: &Client, account_id: &str, user_id: &str) -> Result<OwnedUserId, String> {
    if client.user_id().map(UserId::as_str) != Some(account_id) {
        return Err("Your account changed. Open the profile again.".into());
    }
    let peer = UserId::parse(user_id).map_err(|_| "Invalid Matrix user ID.")?;
    if peer.as_str() == account_id {
        return Err("Verify your own devices in Encryption settings.".into());
    }
    Ok(peer)
}

async fn refresh(client: &Client, user: &UserId) -> Result<Option<UserIdentity>, String> {
    timeout(
        Duration::from_secs(10),
        client.encryption().request_user_identity(user),
    )
    .await
    .map_err(|_| "Identity check timed out. Try again.")?
    .map_err(|_| "Could not refresh the encryption identity. Check your connection.".into())
}

async fn read_peer(room: &Room, user: &UserId) -> Option<PeerIdentity> {
    let identity = room.user_identity(user).await?;
    let trust = room.state_of(&identity).into();
    let fingerprint = identity.other()?.master_key().get_first_key()?.to_base64();
    Some(PeerIdentity { fingerprint, trust })
}

#[tauri::command]
pub async fn get_peer_identity(
    state: State<'_, Arc<AppState>>,
    account_id: String,
    room_id: String,
    user_id: String,
    refresh_keys: bool,
) -> Result<Option<PeerIdentity>, String> {
    let client = get_client(&state).await?;
    let peer = peer_id(&client, &account_id, &user_id)?;
    let room = resolve_room(&client, &room_id)?;
    if refresh_keys {
        refresh(&client, &peer).await?;
    }
    Ok(read_peer(&room, &peer).await)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityWarning {
    user_id: String,
    trust: Trust,
}

async fn warnings(room: &Room) -> Result<Vec<IdentityWarning>, String> {
    // Use the synced crypto store, never a network key query for each member.
    room.sync_members().await.map_err(|e| fmt_error_chain(&e))?;
    let members = room
        .client()
        .state_store()
        .get_user_ids(room.room_id(), RoomMemberships::ACTIVE)
        .await
        .map_err(|e| fmt_error_chain(&e))?;
    let mut result: Vec<_> = stream::iter(members)
        .filter(|id| std::future::ready(id.as_str() != room.own_user_id().as_str()))
        .map(|id| async move {
            let identity = room.user_identity(&id).await?;
            let trust = room.state_of(&identity).into();
            matches!(trust, Trust::Changed | Trust::VerificationLost).then(|| IdentityWarning {
                user_id: id.to_string(),
                trust,
            })
        })
        .buffer_unordered(8)
        .filter_map(std::future::ready)
        .collect()
        .await;
    result.sort_by(|a, b| {
        (a.trust != Trust::VerificationLost, &a.user_id)
            .cmp(&(b.trust != Trust::VerificationLost, &b.user_id))
    });
    Ok(result)
}

#[tauri::command]
pub async fn get_room_identity_warnings(
    state: State<'_, Arc<AppState>>,
    room_id: String,
) -> Result<Vec<IdentityWarning>, String> {
    let client = get_client(&state).await?;
    warnings(&resolve_room(&client, &room_id)?).await
}

const CHANGED: &str =
    "The encryption identity changed. Compare the new fingerprint before verifying.";

async fn verify(client: &Client, peer: &UserId, expected: &str) -> Result<(), String> {
    let own = client.user_id().ok_or("Not signed in")?;
    if own == peer {
        return Err("Use device verification for your own account.".into());
    }
    if !refresh(client, own).await?.is_some_and(|i| i.is_verified())
        || !client
            .encryption()
            .cross_signing_status()
            .await
            .is_some_and(|s| s.has_user_signing)
    {
        return Err("Unlock recovery or verify this device in Encryption settings first.".into());
    }

    // Sign the very object we compared. Never look up a replacement key and
    // apply a confirmation intended for the old key to it.
    let identity = refresh(client, peer).await?.ok_or(CHANGED)?;
    if identity.user_id() != peer || master_key(&identity).as_deref() != Some(expected) {
        return Err(CHANGED.into());
    }
    if !identity.is_verified() {
        identity
            .verify()
            .await
            .map_err(|_| "Could not upload your verification. Try again.")?;
    }

    // An HTTP success can still contain signature upload failures. Trust the
    // SDK's assessment of the signed key returned by the server.
    let current = refresh(client, peer).await?.ok_or(CHANGED)?;
    if master_key(&current).as_deref() != Some(expected) {
        return Err(CHANGED.into());
    }
    if !current.is_verified() {
        return Err("Verification was not confirmed by the server. Try again.".into());
    }
    Ok(())
}

#[tauri::command]
pub async fn verify_peer_identity(
    state: State<'_, Arc<AppState>>,
    app: tauri::AppHandle,
    account_id: String,
    user_id: String,
    fingerprint: String,
) -> Result<(), String> {
    let _operation = state.encryption.operation.lock().await;
    let client = get_client(&state).await?;
    let peer = peer_id(&client, &account_id, &user_id)?;
    let result = timeout(
        Duration::from_secs(30),
        verify(&client, &peer, &fingerprint),
    )
    .await
    .map_err(|_| "Verification timed out. Refresh the identity and try again.")?;
    let _ = app.emit("peer-identities-changed", [peer]);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        auth::SavedSession,
        pax_auth::{
            self,
            tests::{client, client_without_sync, Server, TestDir, USER},
        },
    };
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use matrix_sdk_crypto::OlmMachine;
    use serde_json::json;

    const ROOM: &str = "!test:example.org";
    const BOB: &str = "@bob:example.org";

    fn session() -> SavedSession {
        SavedSession {
            user_id: USER.into(),
            device_id: "ALICE".into(),
            access_token: "token".into(),
            refresh_token: None,
        }
    }

    async fn rotate(server: &Server, bob: &OlmMachine, alice: &Client) -> String {
        let keys = bob
            .bootstrap_cross_signing(true)
            .await
            .unwrap()
            .upload_signing_keys_req;
        server.state.lock().unwrap().peer_keys = Some(json!({
            "master_key": keys.master_key,
            "self_signing_key": keys.self_signing_key,
        }));
        let identity = refresh(alice, bob.user_id()).await.unwrap().unwrap();
        master_key(&identity).unwrap()
    }

    #[tokio::test]
    async fn detects_resets_rejects_stale_comparisons_and_reverifies_after_restart() {
        let server = Server::start().await;
        let dir = TestDir::new();
        {
            let mut state = server.state.lock().unwrap();
            state.credential = Some("password".into());
            state.joined_test_room = true;
            let chunk: Vec<_> = [USER, BOB].into_iter().enumerate().map(|(i, id)| json!({
                "type":"m.room.member", "room_id":ROOM, "state_key":id, "sender":id,
                "event_id":format!("$member{i}"), "origin_server_ts":3, "content":{"membership":"join"}
            })).collect();
            state.route_overrides.insert(
                (
                    "GET".into(),
                    format!("/_matrix/client/v3/rooms/{ROOM}/members"),
                ),
                (200, json!({"chunk":chunk})),
            );
        }
        let alice = client(&server.home, &dir.0, session()).await;
        assert!(peer_id(&alice, USER, USER).is_err());
        assert!(peer_id(&alice, BOB, USER).is_err());
        let peer = peer_id(&alice, USER, BOB).unwrap();
        let bob = OlmMachine::new(&peer, "BOB".into()).await;
        let room = resolve_room(&alice, ROOM).unwrap();
        assert!(read_peer(&room, &peer).await.is_none());
        let first = rotate(&server, &bob, &alice).await;
        assert!(verify(&alice, &peer, &first).await.is_err());
        pax_auth::bootstrap_identity(&alice, "password")
            .await
            .unwrap();
        assert_eq!(
            read_peer(&room, &peer).await.unwrap().trust,
            Trust::Unverified
        );
        assert!(warnings(&room).await.unwrap().is_empty());

        let second = rotate(&server, &bob, &alice).await;
        assert_ne!(first, second);
        assert_eq!(warnings(&room).await.unwrap()[0].trust, Trust::Changed);
        assert_eq!(verify(&alice, &peer, &first).await.unwrap_err(), CHANGED);
        assert!(!server
            .state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|(_, path, body)| path.ends_with("/keys/signatures/upload")
                && body.get(BOB).is_some()));

        // A successful HTTP response alone is insufficient to establish trust.
        let upload = (
            "POST".into(),
            "/_matrix/client/v3/keys/signatures/upload".into(),
        );
        server
            .state
            .lock()
            .unwrap()
            .route_overrides
            .insert(upload.clone(), (200, json!({"failures":{}})));
        assert!(verify(&alice, &peer, &second).await.is_err());
        assert_eq!(warnings(&room).await.unwrap()[0].trust, Trust::Changed);
        server.state.lock().unwrap().route_overrides.remove(&upload);

        verify(&alice, &peer, &second).await.unwrap();
        assert_eq!(
            read_peer(&room, &peer).await.unwrap().trust,
            Trust::Verified
        );
        assert!(warnings(&room).await.unwrap().is_empty());
        let third = rotate(&server, &bob, &alice).await;
        assert_eq!(
            read_peer(&room, &peer).await.unwrap().trust,
            Trust::VerificationLost
        );
        drop(room);
        drop(alice);

        let alice = client_without_sync(&server.home, &dir.0, session()).await;
        let room = resolve_room(&alice, ROOM).unwrap();
        let alerts = warnings(&room).await.unwrap();
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].user_id, BOB);
        assert_eq!(alerts[0].trust, Trust::VerificationLost);
        let error = room
            .send(RoomMessageEventContent::text_plain("blocked after reset"))
            .await
            .unwrap_err();
        assert!(fmt_error_chain(&error).contains("verify their new fingerprint"), "{error:?}");
        assert!(!server.state.lock().unwrap().requests.iter().any(|(_, path, _)| {
            path.contains("/send/m.room.encrypted/") || path.contains("/sendToDevice/m.room.encrypted/")
        }));
        verify(&alice, &peer, &third).await.unwrap();
        assert!(warnings(&room).await.unwrap().is_empty());
        server.state.lock().unwrap().route_overrides.insert(
            ("PUT".into(), format!("/_matrix/client/v3/rooms/{ROOM}/send/m.room.encrypted/resumed")),
            (200, json!({"event_id":"$resumed"})),
        );
        room.send(RoomMessageEventContent::text_plain("after verification"))
            .with_transaction_id("resumed".into())
            .await
            .unwrap();
    }
}
