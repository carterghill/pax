//! Other people's public read positions, independent of our unread counters.
use std::sync::Arc;

use futures_util::{stream, StreamExt, TryStreamExt};
use matrix_sdk::{
    ruma::{
        events::receipt::{ReceiptThread, ReceiptType, SyncReceiptEvent},
        EventId, OwnedEventId, OwnedUserId, UserId,
    },
    Room,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use super::{fmt_error_chain, get_client, resolve_room};
use crate::AppState;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicReceipt {
    event_id: OwnedEventId,
    reader_id: OwnedUserId,
    thread_id: Option<String>,
}

fn position(
    room: &Room,
    event: &EventId,
    reader: &UserId,
    thread: &ReceiptThread,
) -> Option<PublicReceipt> {
    if reader == room.own_user_id()
        || !matches!(thread, ReceiptThread::Unthreaded | ReceiptThread::Main | ReceiptThread::Thread(_))
    {
        return None;
    }
    Some(PublicReceipt {
        event_id: event.to_owned(),
        reader_id: reader.to_owned(),
        thread_id: thread.as_str().map(str::to_owned),
    })
}

fn updates(room: &Room, event: &SyncReceiptEvent) -> Vec<PublicReceipt> {
    let mut changes = Vec::new();
    for (event_id, types) in &event.content.0 {
        if let Some(readers) = types.get(&ReceiptType::Read) {
            for (reader, receipt) in readers {
                changes.extend(position(room, event_id, reader, &receipt.thread));
            }
        }
    }
    changes
}

pub(super) fn emit(app: &AppHandle, room: &Room, event: &SyncReceiptEvent) {
    let changes = updates(room, event);
    if !changes.is_empty() {
        let _ = app.emit("room-public-receipts", serde_json::json!({
            "roomId": room.room_id(), "accountId": room.own_user_id(), "receipts": changes,
        }));
    }
}

// Read only the SDK's local store. A legacy unthreaded marker can target
// either a main message or a reply, so query it alongside the exact scope.
async fn snapshot(
    room: &Room,
    account: &str,
    root_id: Option<String>,
    event_ids: Vec<String>,
) -> Result<Vec<PublicReceipt>, String> {
    if room.own_user_id().as_str() != account || event_ids.len() > 96 {
        return Err("Invalid read receipt request".into());
    }
    let scope = match root_id {
        Some(root) => ReceiptThread::Thread(EventId::parse(root).map_err(|_| "Invalid thread ID")?),
        None => ReceiptThread::Main,
    };
    let pages: Vec<Vec<PublicReceipt>> = stream::iter(event_ids)
        .map(|id| {
            let scope = scope.clone();
            async move {
                let id = EventId::parse(id).map_err(|_| "Invalid event ID")?;
                let mut readers = Vec::new();
                for thread in [ReceiptThread::Unthreaded, scope] {
                    let entries = room
                        .load_event_receipts(ReceiptType::Read, &thread, &id)
                        .await
                        .map_err(|e| fmt_error_chain(&e))?;
                    for (reader, _) in entries {
                        readers.extend(position(room, &id, &reader, &thread));
                    }
                }
                Ok::<_, String>(readers)
            }
        })
        .buffer_unordered(6)
        .try_collect()
        .await?;
    Ok(pages.into_iter().flatten().collect())
}

#[tauri::command]
pub async fn get_public_read_receipts(
    state: State<'_, Arc<AppState>>,
    room_id: String,
    expected_user_id: String,
    root_id: Option<String>,
    event_ids: Vec<String>,
) -> Result<Vec<PublicReceipt>, String> {
    let client = get_client(&state).await?;
    let room = resolve_room(&client, &room_id)?;
    snapshot(&room, &expected_user_id, root_id, event_ids).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        auth::SavedSession,
        pax_auth::tests::{client, Server, TestDir, USER},
        room_listing::tests::joined_room,
    };
    use matrix_sdk::ruma::room_id;
    use serde_json::json;

    #[tokio::test]
    async fn sync_and_saved_receipts_only_show_others_public_positions_in_scope() {
        const BOB: &str = "@bob:example.org";
        let id = room_id!("!test:example.org");
        let dir = TestDir::new();
        let server = Server::start().await;
        let mut data = joined_room(&[(USER, "Me"), (BOB, "Bob")]);
        let receipt = json!({"type":"m.receipt","content":{
            "$legacy":{"m.read":{BOB:{"ts":1}}},
            "$main":{"m.read":{BOB:{"thread_id":"main","ts":2}, USER:{"ts":3}}},
            "$reply":{"m.read":{BOB:{"thread_id":"$root","ts":4}}},
            "$private":{"m.read.private":{BOB:{"ts":5}}},
        }});
        data["ephemeral"] = json!({"events":[receipt]});
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), "/_matrix/client/v3/sync".into()),
            (200, json!({"next_batch":"one","rooms":{"join":{id.as_str():data}}})),
        );
        let sdk = client(&server.home, &dir.0, SavedSession {
            user_id: USER.into(), device_id: "READ".into(), access_token: "token".into(),
            refresh_token: None,
        }).await;
        let room = sdk.get_room(id).unwrap();
        let live = updates(&room, &serde_json::from_value(receipt).unwrap());
        assert_eq!(live.len(), 3);
        assert!(live.iter().all(|r| r.reader_id.as_str() == BOB && r.event_id.as_str() != "$private"));
        let ids = || ["$legacy","$main","$private","$reply"].map(str::to_owned).to_vec();
        for root in [None, Some("$root"), Some("$other")] {
            let saved = snapshot(&room, USER, root.map(str::to_owned), ids()).await.unwrap();
            let matching = live.iter().filter(|r| r.thread_id.is_none()
                || r.thread_id.as_deref() == Some(root.unwrap_or("main")));
            assert_eq!(saved.len(), if root == Some("$other") { 1 } else { 2 });
            assert!(matching.into_iter().all(|r| saved.contains(r)));
        }
        assert!(snapshot(&room, BOB, None, ids()).await.is_err());
        assert!(snapshot(&room, USER, None, vec!["$a".into(); 97]).await.is_err());
    }
}
