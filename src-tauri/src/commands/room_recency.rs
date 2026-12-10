//! Home sorts by the most recent timeline activity, including events whose
//! content cannot be decrypted. The login sync and the ongoing sync both
//! update the same client's state store.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use futures_util::stream::{self, BoxStream, StreamExt};
use matrix_sdk::{
    config::RequestConfig,
    ruma::{
        api::client::message::get_message_events, MilliSecondsSinceUnixEpoch, OwnedRoomId, RoomId,
    },
    store::StateStoreDataKey,
    sync::SyncResponse,
    Client, RoomState,
};
use tauri::Emitter;

pub(super) type Timestamps = HashMap<OwnedRoomId, u64>;
const TIMES: &[u8] = b"pax.room_recency.v1";
const CURSOR: &[u8] = b"pax.room_recency.sync_token.v1";

/// One writer per sync loop. Backfill results are applied by that same loop.
pub(super) struct RoomRecency {
    client: Client,
    times: Timestamps,
    saved_cursor: Option<Vec<u8>>,
    dirty: bool,
}

async fn read_times(client: &Client) -> matrix_sdk::Result<Timestamps> {
    match client.state_store().get_custom_value(TIMES).await? {
        Some(bytes) => Ok(serde_json::from_slice(&bytes)?),
        None => Ok(Timestamps::new()),
    }
}

pub(super) async fn stored_times(client: &Client) -> matrix_sdk::Result<Timestamps> {
    // Old snapshots were shared in memory across sign-ins and had no cursor.
    if client
        .state_store()
        .get_custom_value(CURSOR)
        .await?
        .is_none()
    {
        return Ok(Timestamps::new());
    }
    read_times(client).await
}

impl RoomRecency {
    /// Compare cursors before starting the first poll. A process may have
    /// stopped after the SDK advanced /sync but before we saved its activity.
    pub(super) async fn open(client: &Client) -> Self {
        let mut recency = Self {
            client: client.clone(),
            times: Timestamps::new(),
            saved_cursor: None,
            dirty: true,
        };
        if let Err(error) = recency.restore().await {
            log::warn!("Could not restore room activity: {error}");
        }
        recency
    }

    async fn restore(&mut self) -> matrix_sdk::Result<()> {
        let store = self.client.state_store();
        let Some(cursor) = store.get_custom_value(CURSOR).await? else {
            return Ok(());
        };
        let token = store
            .get_kv_data(StateStoreDataKey::SyncToken)
            .await?
            .and_then(|value| value.into_sync_token());
        if token.as_deref().map(str::as_bytes) == Some(cursor.as_slice()) {
            self.times = read_times(&self.client).await?;
            self.saved_cursor = Some(cursor);
            self.dirty = false;
        }
        Ok(())
    }

    fn advance(&mut self, updates: &mut Timestamps) {
        updates.retain(|id, ts| {
            if self.times.get(id).is_some_and(|old| old >= ts) {
                return false;
            }
            self.times.insert(id.clone(), *ts);
            true
        });
        self.dirty |= !updates.is_empty();
    }

    async fn persist(&mut self, cursor: Option<&str>) -> matrix_sdk::Result<()> {
        let store = self.client.state_store();
        if self.dirty {
            store
                .set_custom_value_no_read(TIMES, serde_json::to_vec(&self.times)?)
                .await?;
            self.dirty = false;
        }
        // Commit the cursor last. A failed write is retried on the next poll.
        if let Some(cursor) = cursor {
            if self.saved_cursor.as_deref() != Some(cursor.as_bytes()) {
                store
                    .set_custom_value_no_read(CURSOR, cursor.as_bytes().to_vec())
                    .await?;
                self.saved_cursor = Some(cursor.as_bytes().to_vec());
            }
        }
        Ok(())
    }

    pub(super) async fn record_sync(&mut self, response: &SyncResponse) -> Timestamps {
        for id in response.rooms.left.keys() {
            self.dirty |= self.times.remove(id).is_some();
        }
        let mut updates = response
            .rooms
            .joined
            .iter()
            .filter_map(|(id, room)| {
                let ts = room
                    .timeline
                    .events
                    .iter()
                    .filter_map(|event| event.timestamp())
                    .max()?;
                Some((id.clone(), ts.0.into()))
            })
            .collect();
        self.advance(&mut updates);
        if let Err(error) = self.persist(Some(&response.next_batch)).await {
            log::warn!("Could not persist room activity: {error}");
        }
        updates
    }

    pub(super) fn publish(&self, app: &tauri::AppHandle, timestamps: Timestamps) {
        if !timestamps.is_empty() {
            let _ = app.emit(
                "rooms-recency-changed",
                serde_json::json!({
                    "userId": self.client.user_id(),
                    "timestamps": timestamps,
                }),
            );
        }
    }

    pub(super) fn missing_history(&self) -> BoxStream<'static, Timestamps> {
        let missing: Vec<_> = self
            .client
            .joined_rooms()
            .into_iter()
            .filter(|room| !room.is_space() && !self.times.contains_key(room.room_id()))
            .map(|room| room.room_id().to_owned())
            .collect();
        let client = self.client.clone();
        stream::iter(missing)
            .map(move |id| {
                let client = client.clone();
                async move {
                    let ts = fetch_latest(&client, &id).await;
                    ts.map(|ts| (id, ts))
                }
            })
            .buffer_unordered(4)
            .filter_map(std::future::ready)
            .chunks(25)
            .map(|batch| batch.into_iter().collect())
            .boxed()
    }

    pub(super) async fn record_history(&mut self, mut updates: Timestamps) -> Timestamps {
        updates.retain(|id, _| {
            self.client
                .get_room(id)
                .is_some_and(|room| room.state() == RoomState::Joined)
        });
        self.advance(&mut updates);
        if let Err(error) = self.persist(None).await {
            log::warn!("Could not persist room history activity: {error}");
        }
        updates
    }
}

/// Zero denotes a confirmed end of visible history. Failed requests and
/// non-advancing pagination tokens leave the room eligible for a later retry.
async fn fetch_latest(client: &Client, id: &RoomId) -> Option<u64> {
    let mut from = None;
    let mut seen = HashSet::new();
    loop {
        let mut request = get_message_events::v3::Request::backward(id.to_owned()).from(from);
        request.limit = 1u32.into();
        let page = match client
            .send(request)
            .with_request_config(
                RequestConfig::new()
                    .timeout(Duration::from_secs(15))
                    .disable_retry(),
            )
            .await
        {
            Ok(page) => page,
            Err(error) => {
                log::debug!("Could not backfill room activity for {id}: {error}");
                return None;
            }
        };
        if let Some(event) = page.chunk.first() {
            let ts = event
                .get_field::<MilliSecondsSinceUnixEpoch>("origin_server_ts")
                .ok()??;
            return Some(ts.min(MilliSecondsSinceUnixEpoch::now()).0.into());
        }
        let Some(end) = page.end else { return Some(0) };
        if !seen.insert(end.clone()) {
            return None;
        }
        from = Some(end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        auth::{initial_sync, SavedSession},
        pax_auth::tests::{client_without_sync, Server, TestDir, USER},
    };
    use matrix_sdk::ruma::room_id;
    use serde_json::{json, Value};

    async fn client(server: &Server, dir: &TestDir, user: &str) -> Client {
        client_without_sync(
            &server.home,
            &dir.0,
            SavedSession {
                user_id: user.to_owned(),
                device_id: "TEST".into(),
                access_token: "token".into(),
                refresh_token: None,
            },
        )
        .await
    }

    fn encrypted(ts: u64) -> Value {
        json!({"type": "m.room.encrypted", "event_id": format!("$event{ts}"), "origin_server_ts": ts,
            "sender": "@sender:example.org", "content": {"algorithm": "m.megolm.v1.aes-sha2",
            "ciphertext": "AwgA", "session_id": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "sender_key": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", "device_id": "SENDER"}})
    }

    fn next_sync(server: &Server, id: &RoomId, ts: u64) {
        server.state.lock().unwrap().route_overrides.insert(
            ("GET".into(), "/_matrix/client/v3/sync".into()),
            (
                200,
                json!({"next_batch": format!("s{ts}"), "rooms":{"join":{
                    id.as_str(): {"timeline":{"events":[encrypted(ts)]}}
                }}}),
            ),
        );
    }

    #[tokio::test]
    async fn login_and_adjacent_syncs_keep_the_final_encrypted_event_after_restart() {
        let server = Server::start().await;
        let dir = TestDir::new();
        let sdk = client(&server, &dir, USER).await;
        let id = room_id!("!test:example.org");
        next_sync(&server, id, 10);
        initial_sync(&sdk).await.unwrap();
        let mut recency = RoomRecency::open(&sdk).await;
        assert_eq!(recency.times[id], 10);
        assert!(recency.missing_history().next().await.is_none());

        for ts in [20, 30] {
            next_sync(&server, id, ts);
            let poll = sdk.sync_once(Default::default()).await.unwrap();
            assert_eq!(recency.record_sync(&poll).await[id], ts);
        }
        let older_history = [(id.to_owned(), 15)].into();
        assert!(recency.record_history(older_history).await.is_empty());
        drop(recency);
        drop(sdk);
        let reopened = client(&server, &dir, USER).await;
        assert_eq!(RoomRecency::open(&reopened).await.times[id], 30);
        assert_eq!(stored_times(&reopened).await.unwrap()[id], 30);

        // A crash between the SDK commit and the activity write must allow
        // backfill even for a room with a previously persisted timestamp.
        next_sync(&server, id, 40);
        reopened.sync_once(Default::default()).await.unwrap();
        assert!(!RoomRecency::open(&reopened).await.times.contains_key(id));
    }

    #[tokio::test]
    async fn late_history_from_the_previous_account_cannot_update_the_new_store() {
        let server = Server::start().await;
        let (dir_a, dir_b) = (TestDir::new(), TestDir::new());
        let a = client(&server, &dir_a, USER).await;
        let shared = room_id!("!shared:example.org");
        next_sync(&server, shared, 50);
        initial_sync(&a).await.unwrap();
        let mut old = RoomRecency::open(&a).await;

        let b = client(&server, &dir_b, "@bob:example.org").await;
        assert!(stored_times(&b).await.unwrap().is_empty());
        next_sync(&server, shared, 20);
        initial_sync(&b).await.unwrap();
        old.record_history([(shared.to_owned(), 90)].into()).await;
        assert_eq!(stored_times(&a).await.unwrap()[shared], 90);
        assert_eq!(stored_times(&b).await.unwrap()[shared], 20);
    }

    #[tokio::test]
    async fn backfill_follows_empty_pages_and_caps_future_events() {
        let server = Server::start().await;
        let dir = TestDir::new();
        let sdk = client(&server, &dir, USER).await;
        let id = room_id!("!test:example.org");
        let path = format!("/_matrix/client/v3/rooms/{id}/messages");
        let page = |url: String, body: Value| {
            server
                .state
                .lock()
                .unwrap()
                .route_overrides
                .insert(("GET".into(), url), (200, body));
        };
        page(
            format!("{path}?dir=b&limit=1"),
            json!({"start":"now","end":"older","chunk":[]}),
        );
        page(
            format!("{path}?from=older&dir=b&limit=1"),
            json!({"start":"older","chunk":[encrypted(42)]}),
        );
        assert_eq!(fetch_latest(&sdk, id).await, Some(42));

        page(
            format!("{path}?from=older&dir=b&limit=1"),
            json!({"start":"older","end":"older","chunk":[]}),
        );
        assert_eq!(fetch_latest(&sdk, id).await, None);
        page(
            format!("{path}?from=older&dir=b&limit=1"),
            json!({"start":"older","chunk":[]}),
        );
        assert_eq!(fetch_latest(&sdk, id).await, Some(0));

        let now = u64::from(MilliSecondsSinceUnixEpoch::now().0);
        let future = now + 86_400_000;
        page(
            format!("{path}?dir=b&limit=1"),
            json!({"start":"now","chunk":[encrypted(future)]}),
        );
        let backfilled = fetch_latest(&sdk, id).await.unwrap();
        assert!((now..future).contains(&backfilled));
        next_sync(&server, id, future);
        initial_sync(&sdk).await.unwrap();
        assert!((now..future).contains(&stored_times(&sdk).await.unwrap()[id]));
    }
}
