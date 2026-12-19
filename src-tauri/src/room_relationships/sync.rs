use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

use matrix_sdk::{
    config::{RequestConfig, SyncSettings},
    ruma::{
        api::client::{
            filter::{FilterDefinition, RoomEventFilter},
            sync::sync_events::v3,
        },
        events::{AnySyncStateEvent, StateEventType},
        presence::PresenceState,
        serde::Raw,
        OwnedRoomId, RoomId,
    },
    store::StateStoreDataKey,
    sync::{State, SyncResponse},
    Client, EncryptionState, StateChanges,
};

const CHECKPOINT: &[u8] = b"pax.space_children.sync_token.v1";

/// Ruma requires `via` on original child events. The SDK therefore skips the
/// empty content used to unlink children, leaving the previous event in SQLite.
/// Restore the original wire event only if it is the final state for that key.
fn collect_unlinks<'a>(
    changes: &mut StateChanges,
    space: &RoomId,
    events: impl Iterator<Item = &'a Raw<AnySyncStateEvent>>,
) {
    let mut unlinks = BTreeMap::new();
    for raw in events {
        if raw.get_field::<&str>("type").ok().flatten() != Some("m.space.child") {
            continue;
        }
        let Ok(Some(child)) = raw.get_field::<OwnedRoomId>("state_key") else {
            continue;
        };
        let Ok(Some(content)) =
            raw.get_field::<serde_json::Map<String, serde_json::Value>>("content")
        else {
            continue;
        };
        if content.get("via").is_some_and(serde_json::Value::is_array) {
            // The SDK stores both active links and explicit empty via arrays.
            unlinks.remove(child.as_str());
        } else {
            unlinks.insert(child.to_string(), raw.clone());
        }
    }
    if !unlinks.is_empty() {
        changes
            .state
            .entry(space.to_owned())
            .or_default()
            .insert(StateEventType::SpaceChild, unlinks);
    }
}

/// An older installation, or a process stopped between the SDK commit and
/// ours, can have missed unlinks. Read only current child state. This request
/// has no since token and never advances the application's sync stream.
async fn recover_unlinks(client: &Client) -> matrix_sdk::Result<StateChanges> {
    let mut filter = FilterDefinition::ignore_all();
    filter.room.rooms = None;
    filter.room.state.types = Some(vec!["m.space.child".into()]);
    filter.room.timeline = RoomEventFilter::ignore_all();
    filter.room.ephemeral = RoomEventFilter::ignore_all();
    filter.room.account_data = RoomEventFilter::ignore_all();
    let mut request = v3::Request::new();
    request.filter = Some(filter.into());
    request.use_state_after = true;
    request.set_presence = PresenceState::Offline;
    let response = client
        .send(request)
        .with_request_config(
            RequestConfig::new()
                .disable_retry()
                .timeout(Duration::from_secs(8)),
        )
        .await?;
    let mut changes = StateChanges::default();
    for (space, update) in &response.rooms.join {
        if !client.get_room(space).is_some_and(|room| room.is_space()) {
            continue;
        }
        // Timeline events were excluded by the filter.
        match &update.state {
            v3::State::Before(state) | v3::State::After(state) => {
                collect_unlinks(&mut changes, space, state.events.iter());
            }
            _ => {}
        }
    }
    Ok(changes)
}

#[derive(Default)]
pub(crate) struct SpaceChildSync {
    pub rtc: crate::matrix_rtc::Updates,
    checkpoint: Option<String>,
    retry_after: Option<Instant>,
}

impl SpaceChildSync {
    /// Compare against the cursor before the SDK advances it for this poll.
    async fn needs_recovery(&self, client: &Client) -> matrix_sdk::Result<bool> {
        if self.checkpoint.is_some() || !client.joined_rooms().iter().any(|room| room.is_space()) {
            return Ok(false);
        }
        let store = client.state_store();
        let token = store
            .get_kv_data(StateStoreDataKey::SyncToken)
            .await?
            .and_then(|value| value.into_sync_token());
        let Some(token) = token else { return Ok(false) };
        Ok(store.get_custom_value(CHECKPOINT).await?.as_deref() != Some(token.as_bytes()))
    }

    pub(crate) async fn sync_once(
        &mut self,
        client: &Client,
        settings: SyncSettings,
    ) -> matrix_sdk::Result<(SyncResponse, BTreeSet<String>)> {
        let retry_due = self.retry_after.is_none_or(|time| time <= Instant::now());
        let recovery = if retry_due {
            self.needs_recovery(client).await
        } else {
            Ok(false)
        };
        let previous_token = self.checkpoint.take();
        let prior_sync_token = client
            .state_store()
            .get_kv_data(StateStoreDataKey::SyncToken)
            .await
            .ok()
            .flatten()
            .and_then(|value| value.into_sync_token());
        let (response, sticky) = v3::with_sticky(client.sync_once(settings)).await;
        let response = response?;
        retire_outbound_keys(client, &response, prior_sync_token.as_deref()).await;
        self.rtc
            .apply(client, &response, sticky, crate::voice_presence::now_ms())
            .await;
        let mut changes = StateChanges::default();
        for (space, update) in &response.rooms.joined {
            if !client.get_room(space).is_some_and(|room| room.is_space()) {
                continue;
            }
            match &update.state {
                State::After(events) => collect_unlinks(&mut changes, space, events.iter()),
                State::Before(events) => {
                    let timeline = update
                        .timeline
                        .events
                        .iter()
                        .map(|ev| ev.raw().cast_ref_unchecked());
                    collect_unlinks(&mut changes, space, events.iter().chain(timeline));
                }
            }
        }
        // Once the SDK has committed the batch, an error repairing the graph
        // must still allow messages, receipts and calls in that batch to run.
        let mut children = BTreeSet::new();
        let result: matrix_sdk::Result<()> = async {
            children.extend(save_unlinks(client, changes).await?);
            if !retry_due {
                return Ok(());
            }
            if recovery? {
                children.extend(save_unlinks(client, recover_unlinks(client).await?).await?);
            }
            if previous_token.as_ref() != Some(&response.next_batch) {
                client
                    .state_store()
                    .set_custom_value_no_read(CHECKPOINT, response.next_batch.as_bytes().to_vec())
                    .await?;
            }
            self.checkpoint = Some(response.next_batch.clone());
            self.retry_after = None;
            Ok(())
        }
        .await;
        if let Err(error) = result {
            log::warn!("Could not reconcile space-child state: {error}");
            self.retry_after = Some(Instant::now() + Duration::from_secs(60));
        }
        Ok((response, children))
    }
}

async fn save_unlinks(
    client: &Client,
    changes: StateChanges,
) -> matrix_sdk::Result<BTreeSet<String>> {
    let mut children = BTreeSet::new();
    if !changes.state.is_empty() {
        client.state_store().save_changes(&changes).await?;
        for types in changes.state.into_values() {
            for entries in types.into_values() {
                children.extend(entries.into_keys());
            }
        }
    }
    Ok(children)
}

/// Discard outbound Megolm sessions for encrypted rooms after an initial/reset
/// sync (no prior sync token), a limited sync, or leaving a room, so keys are
/// retired on disk immediately without forking the SDK.
async fn retire_outbound_keys(
    client: &Client,
    response: &SyncResponse,
    prior_token: Option<&str>,
) {
    if prior_token == Some(response.next_batch.as_str()) {
        return;
    }
    let full_reset = prior_token.is_none();
    let rooms = response
        .rooms
        .joined
        .iter()
        .filter(|(_, update)| full_reset || update.timeline.limited)
        .map(|(room_id, _)| room_id)
        .chain(response.rooms.left.keys());
    for room_id in rooms {
        let Some(room) = client.get_room(room_id) else {
            continue;
        };
        if matches!(room.encryption_state(), EncryptionState::NotEncrypted) {
            continue;
        }
        if let Err(error) = room.discard_room_key().await {
            log::warn!("Could not discard outbound room key for {room_id}: {error}");
        }
    }
}
