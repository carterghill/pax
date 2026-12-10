use matrix_sdk::ruma::{OwnedEventId, OwnedRoomId, OwnedUserId};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MessageTarget {
    pub user_id: OwnedUserId,
    pub room_id: OwnedRoomId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_id: Option<OwnedEventId>,
}

#[derive(Default)]
pub(crate) struct PendingMessageOpen(Mutex<Option<MessageOpen>>);

#[derive(Clone, Serialize)]
pub(crate) struct MessageOpen {
    id: String,
    #[serde(flatten)]
    target: MessageTarget,
}

#[cfg(target_os = "windows")]
impl MessageTarget {
    pub(super) fn toast_url(&self) -> tauri::Url {
        let payload = serde_json::to_string(self).expect("Matrix IDs serialize as strings");
        let mut url = tauri::Url::parse("pax://notification").expect("valid notification URL");
        url.query_pairs_mut().append_pair("target", &payload);
        url
    }

    pub(crate) fn from_toast_args(args: &[String]) -> Option<Self> {
        let [_, url] = args else { return None };
        let url = tauri::Url::parse(url).ok()?;
        if url.scheme() != "pax" || url.host_str() != Some("notification") {
            return None;
        }
        let (_, payload) = url.query_pairs().find(|(key, _)| key == "target")?;
        serde_json::from_str(&payload).ok()
    }
}

pub(crate) fn open(app: &AppHandle, target: MessageTarget) {
    let request = MessageOpen {
        id: uuid::Uuid::new_v4().to_string(),
        target,
    };
    *app.state::<PendingMessageOpen>().0.lock() = Some(request.clone());
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
    let _ = app.emit_to("main", "desktop-notification-open", request);
}

#[tauri::command]
pub(crate) fn pending_desktop_notification_open(
    state: State<'_, PendingMessageOpen>,
    user_id: String,
) -> Option<MessageOpen> {
    state
        .0
        .lock()
        .as_ref()
        .filter(|p| p.target.user_id.as_str() == user_id)
        .cloned()
}

#[tauri::command]
pub(crate) fn acknowledge_desktop_notification_open(
    state: State<'_, PendingMessageOpen>,
    id: String,
) {
    let mut pending = state.0.lock();
    if pending.as_ref().is_some_and(|p| p.id == id) {
        *pending = None;
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use matrix_sdk::ruma::{EventId, RoomId, UserId};

    #[test]
    fn toast_activation_preserves_the_account_room_and_optional_event() {
        for event_id in [Some(EventId::parse("$a+/=&:example.org").unwrap()), None] {
            let target = MessageTarget {
                user_id: UserId::parse("@me:example.org").unwrap(),
                room_id: RoomId::parse("!room:example.org").unwrap(),
                event_id,
            };
            let args = ["pax.exe".into(), target.toast_url().to_string()];
            let opened = MessageTarget::from_toast_args(&args).unwrap();
            assert_eq!(opened.user_id, target.user_id);
            assert_eq!(opened.room_id, target.room_id);
            assert_eq!(opened.event_id, target.event_id);
        }
        for url in [
            "pax://room?id=!room:example.org",
            "pax://notification?target=invalid",
        ] {
            assert!(MessageTarget::from_toast_args(&["pax.exe".into(), url.into()]).is_none());
        }
    }
}
