use super::DeviceLists;
use js_int::UInt;
pub use ruma_client_api::sync::sync_events::v3::*;
use ruma_common::{
    OneTimeKeyAlgorithm,
    api::{auth_scheme::AccessToken, request, response},
    metadata,
    presence::PresenceState,
};
use serde::Deserialize;
use std::{collections::BTreeMap, time::Duration};

metadata! {
    method: GET,
    rate_limited: false,
    authentication: AccessToken,
    history: {
        1.0 => "/_matrix/client/r0/sync",
        1.1 => "/_matrix/client/v3/sync",
    }
}

/// Request type for the `sync` endpoint.
#[request(error = ruma_client_api::Error)]
#[derive(Default)]
pub struct Request {
    /// A filter represented either as its full JSON definition or the ID of a saved filter.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ruma_api(query)]
    pub filter: Option<Filter>,

    /// A point in time to continue a sync from.
    ///
    /// Should be a token from the `next_batch` field of a previous `/sync`
    /// request.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ruma_api(query)]
    pub since: Option<String>,

    /// Controls whether to include the full state for all rooms the user is a member of.
    #[serde(default, skip_serializing_if = "ruma_common::serde::is_default")]
    #[ruma_api(query)]
    pub full_state: bool,

    /// Controls whether the client is automatically marked as online by polling this API.
    ///
    /// Defaults to `PresenceState::Online`.
    #[serde(default, skip_serializing_if = "ruma_common::serde::is_default")]
    #[ruma_api(query)]
    pub set_presence: PresenceState,

    /// The maximum time to poll in milliseconds before returning this request.
    #[serde(
        with = "ruma_common::serde::duration::opt_ms",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    #[ruma_api(query)]
    pub timeout: Option<Duration>,

    /// Controls whether to receive state changes between the previous sync and the **start** of
    /// the timeline, or between the previous sync and the **end** of the timeline.
    #[serde(default, skip_serializing_if = "ruma_common::serde::is_default")]
    #[ruma_api(query)]
    pub use_state_after: bool,
}

/// Response type for the `sync` endpoint.
#[response(error = ruma_client_api::Error)]
pub struct Response {
    /// The batch token to supply in the `since` param of the next `/sync` request.
    pub next_batch: String,

    /// Updates to rooms.
    #[serde(
        default,
        skip_serializing_if = "Rooms::is_empty",
        deserialize_with = "read_rooms"
    )]
    pub rooms: Rooms,

    /// Updates to the presence status of other users.
    #[serde(default, skip_serializing_if = "Presence::is_empty")]
    pub presence: Presence,

    /// The global private data created by this user.
    #[serde(default, skip_serializing_if = "GlobalAccountData::is_empty")]
    pub account_data: GlobalAccountData,

    /// Messages sent directly between devices.
    #[serde(default, skip_serializing_if = "ToDevice::is_empty")]
    pub to_device: ToDevice,

    /// Information on E2E device updates.
    ///
    /// Only present on an incremental sync.
    #[serde(default, skip_serializing_if = "DeviceLists::is_empty")]
    pub device_lists: DeviceLists,

    /// For each key algorithm, the number of unclaimed one-time keys
    /// currently held on the server for a device.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub device_one_time_keys_count: BTreeMap<OneTimeKeyAlgorithm, UInt>,

    /// The unused fallback key algorithms.
    ///
    /// The presence of this field indicates that the server supports
    /// fallback keys.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_unused_fallback_key_types: Option<Vec<OneTimeKeyAlgorithm>>,
}

impl Request {
    /// Creates an empty `Request`.
    pub fn new() -> Self {
        Default::default()
    }
}

impl Response {
    /// Creates a new `Response` with the given batch token.
    pub fn new(next_batch: String) -> Self {
        Self {
            next_batch,
            rooms: Default::default(),
            presence: Default::default(),
            account_data: Default::default(),
            to_device: Default::default(),
            device_lists: Default::default(),
            device_one_time_keys_count: BTreeMap::new(),
            device_unused_fallback_key_types: None,
        }
    }
}

/// Events that are still sticky, including those outside the timeline.
pub type StickyBatch = BTreeMap<String, Vec<serde_json::Value>>;

tokio::task_local! {
    static CAPTURE: std::cell::RefCell<StickyBatch>;
}

/// Scope the extra data to exactly one sync call. No global client or room state.
pub async fn with_sticky<F: Future>(sync: F) -> (F::Output, StickyBatch) {
    CAPTURE
        .scope(Default::default(), async {
            let result = sync.await;
            (result, CAPTURE.with(|batch| batch.take()))
        })
        .await
}

fn read_rooms<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Rooms, D::Error> {
    use serde_json::value::RawValue;
    #[derive(Deserialize)]
    struct Extra {
        #[serde(default)]
        join: BTreeMap<String, ExtraRoom>,
    }
    #[derive(Deserialize)]
    struct ExtraRoom {
        sticky: Option<serde_json::Value>,
    }
    let raw = Box::<RawValue>::deserialize(de)?;
    let rooms: Rooms = serde_json::from_str(raw.get()).map_err(serde::de::Error::custom)?;
    // Preserve the outer sticky metadata before SDK decryption removes it.
    let _ = CAPTURE.try_with(|cell| {
        let mut batch = cell.borrow_mut();
        if raw.get().contains("\"sticky\"") {
            if let Ok(extra) = serde_json::from_str::<Extra>(raw.get()) {
                for (id, room) in extra.join {
                    if let Some(events) = room.sticky.as_ref().and_then(|s| s["events"].as_array())
                    {
                        batch.entry(id).or_default().extend(events.iter().cloned());
                    }
                }
            }
            for (id, room) in &rooms.join {
                for event in &room.timeline.events {
                    if event.json().get().contains("\"sticky\"") {
                        if let Ok(value) = event.deserialize_as::<serde_json::Value>() {
                            batch.entry(id.to_string()).or_default().push(value);
                        }
                    }
                }
            }
        }
    });
    Ok(rooms)
}
