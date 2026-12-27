//! Read-state surface for the UI.
//!
//! Matrix tracks read state through three separate primitives: public read receipts
//! (`m.read`), private read receipts (`m.read.private`), and the user-marked unread
//! flag (MSC2867, stored in room account data).  matrix-sdk's `BaseRoom` already
//! exposes client-side-computed counts derived from all three, which are more accurate
//! than the server-reported `unread_notifications` for encrypted rooms — those are the
//! numbers we surface.
//!
//! This module provides:
//! 1. `get_room_unread_state` — a bulk snapshot read used on mount (per room).
//! 2. `send_room_read_receipt` — acknowledges a specific event, picking `Read` vs
//!    `ReadPrivate` based on the caller's `public` flag (driven by a settings toggle).
//! 3. `acknowledge_viewed_calls` — clears visible call notifications independently
//!    of the room receipt.
//!
//! Live diffs are emitted from the sync loop via `emit_unread_snapshot_if_changed`
//! (called from `commands::messages::start_sync` after each `sync_once`).  The
//! `RoomInfoNotableUpdate` broadcast is not used here because in matrix-sdk 0.16 the
//! `READ_RECEIPT` reason is only flagged on the sliding-sync code path; legacy
//! `sync_once` (which Pax uses) does not mark it, so the broadcast wouldn't fire on
//! incoming messages. Each sync covers updated rooms and local read signals.
//! Initial, membership-removal and periodic full passes also reconcile omissions.
//!
//! ### Push-rule-independent unread tracking
//!
//! The SDK's `num_unread_*` helpers and the server's `notification_count` are both
//! push-rule filtered — so a room muted via a `room`-kind `dont_notify` rule (what
//! Pass 2's notification levels install for anything below "All") reports zero
//! unread even when messages are actively arriving.  To keep the sidebar indicator
//! accurate for muted rooms, we augment both with `raw_unread_messages` — a counter
//! fed by the sync loop's `OriginalSyncRoomMessageEvent` handler, cleared by read
//! receipts (local sends and remote syncs from other devices).  The final
//! `messages` value is the max of all three sources, so nothing ever gets counted
//! less than reality.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use futures_util::{stream, StreamExt};
use matrix_sdk::ruma::api::client::receipt::create_receipt::v3::ReceiptType;
use matrix_sdk::ruma::events::receipt::{
    ReceiptThread, ReceiptType as SyncedReceiptType, SyncReceiptEvent,
};
use matrix_sdk::ruma::{EventId, OwnedEventId, OwnedRoomId};
use matrix_sdk::Client;
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};
use tokio::sync::Mutex;

use crate::AppState;

use super::unread_projection::UnreadProjectionCache;
use super::{fmt_error_chain, get_client, resolve_room};

// ---------- Serialised payloads ----------

/// Counts surfaced to the UI for one room.
///
/// * `messages` — client-side-computed count of unread message events since the
///   user's last read receipt.  Used for the sidebar "primary-colour when unread"
///   treatment.  Combines three sources: the SDK's `num_unread_messages`, the
///   server's `notification_count`, and Pax's own event-handler-fed counter
///   (`raw_unread_messages` on AppState).  The last one is the fallback for
///   muted rooms where the first two are zeroed by push rules — see the module
///   doc for the full rationale.
/// * `notifications` — subset of `messages` that would push-notify per the user's
///   push rules.  Same value as `messages` with default rules; differs only if the
///   user has muted the room.  The UI can use this instead of `messages` if it
///   wants muted rooms to stay grey.
/// * `mentions` — subset of `notifications` that are highlights (explicit
///   mentions, `@room`, keywords).  Drives the red pill badge.
/// * `marked_unread` — the MSC2867 user-marked-unread flag stored in room account
///   data.  OR'd with `messages > 0` to get the final "is unread" predicate.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomUnreadState {
    pub messages: u64,
    pub notifications: u64,
    pub mentions: u64,
    pub marked_unread: bool,
}

impl RoomUnreadState {
    /// Build a snapshot, taking the `raw_unread_messages` counter into account.
    /// `raw_count` is this room's current counter value (0 if absent).
    pub(super) fn from_room_with_raw(room: &matrix_sdk::Room, raw_count: u64) -> Self {
        let server = room.unread_notification_counts();
        let server_notifications = u64::from(server.notification_count);
        let server_mentions = u64::from(server.highlight_count);

        let client_messages = room.num_unread_messages();
        let client_notifications = room.num_unread_notifications();
        let client_mentions = room.num_unread_mentions();

        // For `messages`: take the max across the SDK, server, and our raw
        // counter.  The raw counter is the only source that correctly tracks
        // activity in push-rule-muted rooms.
        let messages = client_messages.max(server_notifications).max(raw_count);
        let notifications = client_notifications.max(server_notifications);
        let mentions = client_mentions.max(server_mentions);

        Self {
            messages,
            notifications,
            mentions,
            marked_unread: room.is_marked_unread(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomUnreadChangedPayload {
    pub room_id: String,
    #[serde(flatten)]
    pub state: RoomUnreadState,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomsNotificationsDismissedPayload {
    pub room_ids: Vec<String>,
    pub as_of_ms: u64,
}

#[derive(Default)]
pub struct UnreadSyncDiff {
    pub badge_increases: HashMap<OwnedRoomId, u64>,
    pub cleared_rooms: Vec<OwnedRoomId>,
    pub initial_read_rooms: Vec<OwnedRoomId>,
}
/// Per-room last-emitted state, so we only fire `room-unread-changed` when a value
/// actually differs.  Owned by `AppState` (see `lib.rs`) because it must outlive
/// any single sync iteration and is read/written from the sync task.
pub type UnreadStateCache = Arc<Mutex<HashMap<OwnedRoomId, RoomUnreadState>>>;

/// The receipt for a notification can be partway through a room's timeline.
/// Keep the cumulative message count at recent sync events, including events
/// like reactions that can be receipt targets without adding to the count.
#[derive(Default)]
pub struct RawUnreadMessages {
    received: u64,
    read: u64,
    positions: VecDeque<(OwnedEventId, u64)>,
}

impl RawUnreadMessages {
    pub(super) fn count(&self) -> u64 {
        self.received - self.read
    }

    pub(super) fn record_message(&mut self) {
        self.received += 1;
    }

    pub(super) fn record_position(&mut self, id: OwnedEventId) {
        if self.count() == 0 {
            return;
        }
        if self.positions.len() == 512 {
            self.positions.pop_front();
        }
        self.positions.push_back((id, self.received));
    }

    pub(super) fn position(&self, id: &EventId) -> Option<u64> {
        self.positions
            .iter()
            .rev()
            .find(|(event, _)| event == id)
            .map(|(_, count)| *count)
    }

    pub(super) fn received(&self) -> u64 {
        self.received
    }

    pub(super) fn acknowledge(&mut self, position: u64) {
        self.read = self.read.max(position.min(self.received));
        if self.read == self.received {
            self.positions.clear();
        }
    }
}

pub type RawUnreadMessageCounts = Arc<Mutex<HashMap<OwnedRoomId, RawUnreadMessages>>>;

// Only our own unthreaded receipts (explicit read-all) and receipts for a
// particular root advance the thread inbox. A main receipt never does.
pub(super) fn emit_thread_receipts(
    app: &AppHandle,
    room: &matrix_sdk::Room,
    event: &SyncReceiptEvent,
) {
    for (id, by_type) in &event.content.0 {
        for (kind, users) in by_type {
            if !matches!(
                kind,
                SyncedReceiptType::Read | SyncedReceiptType::ReadPrivate
            ) {
                continue;
            }
            let Some(receipt) = users.get(room.own_user_id()) else {
                continue;
            };
            let root = match &receipt.thread {
                ReceiptThread::Thread(root) => Some(root),
                ReceiptThread::Unthreaded => None,
                _ => continue,
            };
            let _ = app.emit(
                "room-thread-receipt",
                serde_json::json!({
                    "userId": room.own_user_id(), "roomId": room.room_id(),
                    "eventId": id, "rootId": root,
                }),
            );
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPosition {
    root_id: Option<OwnedEventId>,
    event_id: OwnedEventId,
    timestamp: Option<u64>,
}

/// Seed collapsed threads from saved Matrix receipts. Use the target event's
/// time, never the later time at which a user opened an older notification.
#[tauri::command]
pub async fn get_thread_read_positions(
    state: State<'_, Arc<AppState>>,
    room_id: String,
    expected_user_id: String,
    root_ids: Vec<String>,
) -> Result<Vec<ThreadPosition>, String> {
    let client = get_client(&state).await?;
    let room = resolve_room(&client, &room_id)?;
    if room.own_user_id().as_str() != expected_user_id || root_ids.len() > 128 {
        return Err("Invalid thread read request".into());
    }
    let mut targets = Vec::new();
    let mut scopes = vec![(None, ReceiptThread::Unthreaded)];
    for id in root_ids {
        let root = EventId::parse(id).map_err(|_| "Invalid thread ID")?;
        scopes.push((Some(root.clone()), ReceiptThread::Thread(root)));
    }
    for (root, scope) in scopes {
        for kind in [SyncedReceiptType::Read, SyncedReceiptType::ReadPrivate] {
            if let Some((event_id, _)) = room
                .load_user_receipt(kind, &scope, room.own_user_id())
                .await
                .map_err(|e| fmt_error_chain(&e))?
            {
                targets.push((root.clone(), event_id));
            }
        }
    }
    Ok(stream::iter(targets)
        .map(|(root_id, event_id)| {
            let room = room.clone();
            async move {
                let config = matrix_sdk::config::RequestConfig::new()
                    .disable_retry()
                    .timeout(std::time::Duration::from_secs(3));
                let timestamp = room
                    .load_or_fetch_event(&event_id, Some(config))
                    .await
                    .ok()
                    .and_then(|event| {
                        event
                            .raw()
                            .get_field::<u64>("origin_server_ts")
                            .ok()
                            .flatten()
                    });
                ThreadPosition {
                    root_id,
                    event_id,
                    timestamp,
                }
            }
        })
        .buffer_unordered(6)
        .collect()
        .await)
}

pub(super) async fn apply_synced_receipts(
    room: &matrix_sdk::Room,
    event: &SyncReceiptEvent,
    counts: &RawUnreadMessageCounts,
    pending: &super::unavailable_messages::PendingUnavailableReads,
) -> bool {
    let mine: Vec<_> = event
        .content
        .0
        .iter()
        .filter_map(|(id, by_type)| {
            by_type
                .iter()
                .any(|(kind, users)| {
                    matches!(
                        kind,
                        SyncedReceiptType::Read | SyncedReceiptType::ReadPrivate
                    ) && users.get(room.own_user_id()).is_some_and(|receipt| {
                        matches!(
                            receipt.thread,
                            ReceiptThread::Unthreaded | ReceiptThread::Main
                        )
                    })
                })
                .then(|| id.clone())
        })
        .collect();
    if mine.is_empty() {
        return false;
    }
    super::unavailable_messages::note_receipt_echo(pending, room, &mine).await;
    if let Some(raw) = counts.lock().await.get_mut(room.room_id()) {
        if let Some(position) = mine.iter().filter_map(|id| raw.position(id)).max() {
            raw.acknowledge(position);
        }
    }
    true
}

// ---------- Commands ----------

/// Snapshot read for one room.  The frontend calls this on mount to seed its map
/// (so the sidebar paints correctly before the first live update arrives), and the
/// `room-unread-changed` event keeps it in sync afterwards.
#[tauri::command]
pub async fn get_room_unread_state(
    state: State<'_, Arc<AppState>>,
    room_id: String,
) -> Result<RoomUnreadState, String> {
    let client = get_client(&state).await?;
    let room = resolve_room(&client, &room_id)?;
    Ok(room_unread_snapshot(&state, &room).await)
}

async fn room_unread_snapshot(state: &AppState, room: &matrix_sdk::Room) -> RoomUnreadState {
    let raw = state
        .raw_unread_messages
        .lock()
        .await
        .get(room.room_id())
        .map(RawUnreadMessages::count)
        .unwrap_or(0);
    let snapshot = state.unread_projection.snapshot(room, raw).await;
    let pending = state
        .pending_unavailable_reads
        .lock()
        .await
        .get(room.room_id())
        .cloned();
    super::unavailable_messages::apply_pending(snapshot, pending.as_ref())
}

pub(super) async fn acknowledge_calls(
    state: &Arc<AppState>,
    app: &AppHandle,
    room: &matrix_sdk::Room,
    call_ids: &[String],
) {
    state
        .unread_projection
        .acknowledge_calls(room, call_ids)
        .await;
    let (state, app, room) = (state.clone(), app.clone(), room.clone());
    // Refresh in parallel so a slow timeline read cannot delay the decline signal.
    tauri::async_runtime::spawn(async move {
        let snapshot = room_unread_snapshot(&state, &room).await;
        let room_client = room.client();
        let client = state.client.lock().await;
        if !client.as_ref().is_some_and(|current| {
            current.user_id() == room_client.user_id()
                && current.device_id() == room_client.device_id()
                && current.homeserver() == room_client.homeserver()
        }) {
            return;
        }
        let mut cache = state.unread_cache.lock().await;
        if cache.get(room.room_id()) != Some(&snapshot) {
            cache.insert(room.room_id().to_owned(), snapshot.clone());
            let _ = app.emit(
                "room-unread-changed",
                RoomUnreadChangedPayload {
                    room_id: room.room_id().to_string(),
                    state: snapshot,
                },
            );
        }
    });
}

#[tauri::command]
pub async fn acknowledge_viewed_calls(
    state: State<'_, Arc<AppState>>,
    app: AppHandle,
    room_id: String,
    user_id: String,
    call_ids: Vec<String>,
) -> Result<(), String> {
    let client = get_client(&state).await?;
    if !client.user_id().is_some_and(|id| id.as_str() == user_id) {
        return Err("The signed-in account changed.".into());
    }
    let room = resolve_room(&client, &room_id)?;
    if call_ids.len() > 32 || call_ids.iter().any(|id| uuid::Uuid::parse_str(id).is_err()) {
        return Err("Invalid call identifiers.".into());
    }
    if !call_ids.is_empty() {
        acknowledge_calls(&state, &app, &room, &call_ids).await;
    }
    Ok(())
}

/// Bulk snapshot over every joined room.  Cheaper than N individual invokes on
/// first render for a large account — the sidebar hook calls this once at mount.
#[tauri::command]
pub async fn get_all_unread_states(
    state: State<'_, Arc<AppState>>,
) -> Result<HashMap<String, RoomUnreadState>, String> {
    let client = get_client(&state).await?;
    let snapshots = unread_snapshots(&client, &state.unread_projection, &state.raw_unread_messages, None).await;
    let pending = state.pending_unavailable_reads.lock().await;
    Ok(snapshots
        .into_iter()
        .map(|(id, snapshot)| {
            let snapshot = super::unavailable_messages::apply_pending(snapshot, pending.get(&id));
            (id.to_string(), snapshot)
        })
        .collect())
}

async fn apply_room_read_receipt(
    room: &matrix_sdk::Room,
    counts: &RawUnreadMessageCounts,
    reads: &super::unavailable_messages::PendingUnavailableReads,
    event_id: OwnedEventId,
    as_public: bool,
    at_latest: bool,
    scope: ReceiptThread,
) -> Result<(), String> {
    let receipt_type = if as_public {
        ReceiptType::Read
    } else {
        ReceiptType::ReadPrivate
    };

    // Drawer receipts never advance the room counters or its manual unread flag.
    if matches!(scope, ReceiptThread::Thread(_)) {
        return room
            .send_single_receipt(receipt_type, scope, event_id)
            .await
            .map_err(|e| format!("Failed to send thread receipt: {}", fmt_error_chain(&e)));
    }
    let main = scope == ReceiptThread::Main;
    let position = counts.lock().await.get(room.room_id()).and_then(|raw| {
        raw.position(&event_id)
            .or_else(|| at_latest.then(|| raw.received()))
    });
    let operation = if at_latest {
        Some(super::unavailable_messages::begin_read(reads, room, &event_id).await)
    } else {
        None
    };
    if let Err(error) = room
        .send_single_receipt(receipt_type, scope, event_id.clone())
        .await
    {
        if let Some(op) = operation {
            super::unavailable_messages::finish_read(reads, room, op, None).await;
        }
        return Err(format!(
            "Failed to send read receipt: {}",
            fmt_error_chain(&error)
        ));
    }

    // The SDK clears this flag automatically only for unthreaded receipts.
    if main && at_latest && room.is_marked_unread() {
        if let Err(error) = room.set_unread_flag(false).await {
            if let Some(op) = operation {
                super::unavailable_messages::finish_read(reads, room, op, None).await;
            }
            return Err(fmt_error_chain(&error));
        }
    }
    let remaining = {
        let mut counts = counts.lock().await;
        let raw = counts.entry(room.room_id().to_owned()).or_default();
        if let Some(position) = raw.position(&event_id).or(position) {
            raw.acknowledge(position);
        }
        raw.count()
    };

    if let Some(op) = operation {
        super::unavailable_messages::finish_read(reads, room, op, Some(remaining)).await;
    }
    Ok(())
}

/// Send a read receipt for `event_id` in `room_id`.
///
/// When `public` is true, sends `m.read` (federated — other users see the avatar
/// indicator).  Otherwise sends `m.read.private`, which clears notifications on the
/// server and syncs the read state across the user's own devices but is NEVER
/// federated (per MSC2285 / the spec's privacy guarantees).
///
/// Room timelines and thread drawers use separate receipts.
#[tauri::command]
pub async fn send_room_read_receipt(
    state: State<'_, Arc<AppState>>,
    app: AppHandle,
    room_id: String,
    event_id: String,
    as_public: bool,
    at_latest: Option<bool>,
    thread_id: Option<String>,
    expected_user_id: String,
) -> Result<(), String> {
    let client = get_client(&state).await?;
    if client.user_id().map(|id| id.as_str()) != Some(expected_user_id.as_str()) {
        return Err("The signed-in account changed.".into());
    }
    let room = resolve_room(&client, &room_id)?;
    let scope = match thread_id.as_deref() {
        None => ReceiptThread::Unthreaded,
        Some("main") => ReceiptThread::Main,
        Some(root) => ReceiptThread::Thread(EventId::parse(root).map_err(|_| "Invalid thread ID")?),
    };
    let thread_only = matches!(scope, ReceiptThread::Thread(_));

    let event_id = EventId::parse(&event_id).map_err(|e| format!("Invalid event ID: {e}"))?;

    apply_room_read_receipt(
        &room,
        &state.raw_unread_messages,
        &state.pending_unavailable_reads,
        event_id,
        as_public,
        at_latest.unwrap_or(true),
        scope,
    )
    .await?;
    if thread_only {
        return Ok(());
    }
    state
        .unread_projection
        .invalidate([&room.room_id().to_owned()])
        .await;
    let snapshot = room_unread_snapshot(&state, &room).await;
    let mut cache = state.unread_cache.lock().await;
    cache.insert(room.room_id().to_owned(), snapshot.clone());
    drop(cache);
    #[cfg(desktop)]
    if thread_id.is_none() && snapshot.notifications == 0 && snapshot.mentions == 0 {
        super::notifications::desktop::dismiss_rooms(&app, &[room.room_id().to_owned()]);
    }
    let _ = app.emit(
        "room-unread-changed",
        RoomUnreadChangedPayload {
            room_id,
            state: snapshot,
        },
    );
    Ok(())
}

/// Mark / unmark a room as unread (MSC2867).  The Matrix server stores this flag
/// in room account data; it's fully per-user and syncs across all the user's
/// logged-in devices.  Invoked from the room context menu ("Mark as unread").
#[tauri::command]
pub async fn set_room_marked_unread(
    state: State<'_, Arc<AppState>>,
    room_id: String,
    unread: bool,
) -> Result<(), String> {
    let client = get_client(&state).await?;
    let room = resolve_room(&client, &room_id)?;
    if unread {
        state
            .pending_unavailable_reads
            .lock()
            .await
            .remove(room.room_id());
    }
    room.set_unread_flag(unread)
        .await
        .map_err(|e| format!("Failed to set unread flag: {}", fmt_error_chain(&e)))?;
    Ok(())
}

// ---------- Sync-loop hook ----------

/// Diff selected joined rooms against the cache and emit
/// `room-unread-changed` for each room whose values moved.  Called from the
/// `start_sync` loop after each `sync_once` returns.
///
/// Rooms with feed-management traffic or answered or declined calls use a cached view of
/// the unread timeline to exclude those events from the SDK/server totals.
pub async fn emit_unread_snapshot_if_changed(
    client: &Client,
    cache: &UnreadStateCache,
    raw_unread: &RawUnreadMessageCounts,
    unread_projection: &UnreadProjectionCache,
    pending_reads: &super::unavailable_messages::PendingUnavailableReads,
    read_signal_rooms: &HashSet<OwnedRoomId>,
    changed_rooms: Option<&HashSet<OwnedRoomId>>,
    app: &AppHandle,
) -> UnreadSyncDiff {
    let snapshots = unread_snapshots(client, unread_projection, raw_unread, changed_rooms).await;
    // Only a complete snapshot proves that an omitted room was left.
    let known_now = changed_rooms.is_none().then(|| {
        snapshots.iter().map(|(id, _)| id.clone()).collect::<HashSet<_>>()
    });

    // A room may have been opened while the timeline projection was loading.
    // Apply the latest receipts when publishing, so a slow sync cannot undo a click.
    let pending = pending_reads.lock().await;
    let mut cache = cache.lock().await;

    let mut diff = UnreadSyncDiff::default();

    if let Some(joined) = known_now {
        cache.retain(|id, _| {
            if joined.contains(id) {
                return true;
            }
            diff.cleared_rooms.push(id.clone());
            false
        });
    }

    for (room_id, snapshot) in snapshots {
        let new_state = super::unavailable_messages::apply_pending(snapshot, pending.get(&room_id));
        let previous = cache.get(&room_id).cloned();
        let has_read_signal = read_signal_rooms.contains(&room_id);
        let no_unread_alerts = new_state.notifications == 0 && new_state.mentions == 0;
        let dropped_to_read = previous.as_ref().is_some_and(|prev| {
            (prev.notifications > 0 || prev.mentions > 0 || prev.messages > 0) && no_unread_alerts
        });

        if dropped_to_read || (has_read_signal && no_unread_alerts) {
            diff.cleared_rooms.push(room_id.clone());
        } else if previous.is_none() && no_unread_alerts {
            diff.initial_read_rooms.push(room_id.clone());
        }

        let changed = match previous.as_ref() {
            Some(prev) => *prev != new_state,
            None => true, // First time we've seen this room — always emit.
        };
        if !changed {
            continue;
        }
        let increase = new_state
            .notifications
            .saturating_sub(previous.as_ref().map_or(0, |s| s.notifications))
            .max(
                new_state
                    .mentions
                    .saturating_sub(previous.as_ref().map_or(0, |s| s.mentions)),
            );
        if increase > 0 {
            diff.badge_increases.insert(room_id.clone(), increase);
        }
        cache.insert(room_id.clone(), new_state.clone());

        let payload = RoomUnreadChangedPayload {
            room_id: room_id.to_string(),
            state: new_state,
        };
        let _ = app.emit("room-unread-changed", payload);
    }
    diff
}

async fn unread_snapshots(
    client: &Client,
    unread_projection: &UnreadProjectionCache,
    raw_unread: &RawUnreadMessageCounts,
    changed_rooms: Option<&HashSet<OwnedRoomId>>,
) -> Vec<(OwnedRoomId, RoomUnreadState)> {
    let rooms = match changed_rooms {
        None => client.joined_rooms(),
        Some(ids) => ids.iter()
            .filter_map(|id| client.get_room(id))
            .filter(|room| room.state() == matrix_sdk::RoomState::Joined)
            .collect(),
    };
    let inputs: Vec<_> = {
        let counts = raw_unread.lock().await;
        rooms.into_iter().map(|room| {
            let raw = counts.get(room.room_id()).map_or(0, |messages| messages.count());
            (room, raw)
        }).collect()
    };
    stream::iter(inputs.into_iter().map(|(room, raw)| async move {
        let snapshot = unread_projection.snapshot(&room, raw).await;
        (room.room_id().to_owned(), snapshot)
    }))
    .buffer_unordered(24)
    .collect()
    .await
}

/// Clear unread caches on logout / account switch so the next login starts fresh.
pub async fn clear_unread_cache(state: &Arc<AppState>) {
    state.unread_cache.lock().await.clear();
    state.unread_projection.clear().await;
    state.raw_unread_messages.lock().await.clear();
    state.pending_unavailable_reads.lock().await.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        auth::SavedSession,
        pax_auth::tests::{client, client_without_sync, Server, TestDir, USER},
        unavailable_messages::{apply_pending, PendingUnavailableReads},
    };
    use matrix_sdk::ruma::room_id;
    use serde_json::json;

    #[tokio::test]
    async fn thread_receipts_are_scoped_and_do_not_acknowledge_the_main_room() {
        let server = Server::start().await;
        let dir = TestDir::new();
        server.state.lock().unwrap().joined_test_room = true;
        let sdk = client(
            &server.home,
            &dir.0,
            SavedSession {
                user_id: USER.into(),
                device_id: "THREAD".into(),
                access_token: "token".into(),
                refresh_token: None,
            },
        )
        .await;
        let id = room_id!("!test:example.org");
        let room = sdk.get_room(id).unwrap();
        let pending = PendingUnavailableReads::default();
        let raw = RawUnreadMessageCounts::default();
        raw.lock()
            .await
            .entry(id.to_owned())
            .or_default()
            .record_message();
        let projection = UnreadProjectionCache::default();
        let mut changed = HashSet::from([room_id!("!other:example.org").to_owned()]);
        assert!(unread_snapshots(&sdk, &projection, &raw, Some(&changed)).await.is_empty());
        changed.insert(id.to_owned());
        let selected = unread_snapshots(&sdk, &projection, &raw, Some(&changed)).await;
        assert_eq!(selected.len(), 1);
        assert_eq!(selected, unread_snapshots(&sdk, &projection, &raw, None).await);
        let root = EventId::parse("$article").unwrap();
        apply_room_read_receipt(
            &room,
            &raw,
            &pending,
            EventId::parse("$reply").unwrap(),
            false,
            true,
            ReceiptThread::Thread(root),
        )
        .await
        .unwrap();
        assert_eq!(raw.lock().await[id].count(), 1);
        assert!(pending.lock().await.is_empty());
        apply_room_read_receipt(
            &room,
            &raw,
            &pending,
            EventId::parse("$chat").unwrap(),
            false,
            true,
            ReceiptThread::Main,
        )
        .await
        .unwrap();
        assert_eq!(raw.lock().await[id].count(), 0);
        let state = server.state.lock().unwrap();
        let scopes: Vec<_> = state
            .requests
            .iter()
            .filter(|(_, path, _)| path.contains("/receipt/m.read.private/"))
            .map(|(_, _, body)| body["thread_id"].clone())
            .collect();
        assert_eq!(scopes, [json!("$article"), json!("main")]);
    }

    #[tokio::test]
    async fn opening_a_message_clears_local_and_synced_badges() {
        let server = Server::start().await;
        let dir = TestDir::new();
        let room_id = room_id!("!test:example.org");
        let event_id = EventId::parse("$notified").unwrap();
        {
            let mut state = server.state.lock().unwrap();
            state.joined_test_room = true;
            state.unread_count = 1;
            state.timeline.push(json!({
                "type": "m.room.message", "event_id": event_id, "sender": "@bob:example.org",
                "origin_server_ts": 10, "content": {"msgtype": "m.text", "body": "hello"}
            }));
        }
        let session = |device: &str| SavedSession {
            user_id: USER.into(),
            device_id: device.into(),
            access_token: device.into(),
            refresh_token: None,
        };
        let phone = client(&server.home, &dir.0.join("phone"), session("PHONE")).await;
        let room = phone.get_room(room_id).unwrap();
        let pending = PendingUnavailableReads::default();
        let raw = RawUnreadMessageCounts::default();
        assert_eq!(RoomUnreadState::from_room_with_raw(&room, 0).mentions, 1);
        apply_room_read_receipt(
            &room,
            &raw,
            &pending,
            event_id.clone(),
            false,
            true,
            ReceiptThread::Unthreaded,
        )
        .await
        .unwrap();
        assert_eq!(
            apply_pending(
                RoomUnreadState::from_room_with_raw(&room, 0),
                pending.lock().await.get(room_id)
            ),
            RoomUnreadState::default()
        );

        let desktop =
            client_without_sync(&server.home, &dir.0.join("desktop"), session("DESKTOP")).await;
        let desktop_raw = RawUnreadMessageCounts::default();
        {
            let mut counts = desktop_raw.lock().await;
            let seen = counts.entry(room_id.into()).or_default();
            seen.record_message();
            seen.record_position(event_id);
        }
        let counts = desktop_raw.clone();
        let own_receipt_seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let own_receipt_seen_handler = own_receipt_seen.clone();
        desktop.add_event_handler(move |event: SyncReceiptEvent, room: matrix_sdk::Room| {
            let counts = counts.clone();
            let own_receipt_seen = own_receipt_seen_handler.clone();
            async move {
                if apply_synced_receipts(&room, &event, &counts, &Default::default()).await {
                    own_receipt_seen.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
        });
        desktop.sync_once(Default::default()).await.unwrap();
        assert!(own_receipt_seen.load(std::sync::atomic::Ordering::SeqCst));
        let room = desktop.get_room(room_id).unwrap();
        assert_eq!(
            RoomUnreadState::from_room_with_raw(&room, desktop_raw.lock().await[room_id].count()),
            RoomUnreadState::default()
        );
    }

    #[test]
    fn receipt_at_an_older_message_preserves_newer_activity_and_ignores_repeated_echoes() {
        let mut raw = RawUnreadMessages::default();
        let target = EventId::parse("$older").unwrap();
        raw.record_message();
        raw.record_position(target.clone());
        raw.record_message();
        raw.record_position(EventId::parse("$newer").unwrap());
        for _ in 0..2 {
            raw.acknowledge(raw.position(&target).unwrap());
            assert_eq!(raw.count(), 1);
        }
    }
}
