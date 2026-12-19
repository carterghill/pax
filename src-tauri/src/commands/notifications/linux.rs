use std::{
    collections::HashMap,
    sync::{Arc, OnceLock, Weak},
};

use futures_util::StreamExt;
use glib::prelude::ObjectExt;
use matrix_sdk::ruma::OwnedRoomId;
use parking_lot::Mutex as SyncMutex;
use tauri::{AppHandle, Manager};
use tokio::sync::Mutex;
use zbus::{zvariant::Value, Connection, Proxy};

use super::MessageTarget;
use crate::commands::notifications::message_open;

fn active_notifications() -> &'static SyncMutex<HashMap<OwnedRoomId, Vec<u32>>> {
    static ACTIVE: OnceLock<SyncMutex<HashMap<OwnedRoomId, Vec<u32>>>> = OnceLock::new();
    ACTIVE.get_or_init(|| SyncMutex::new(HashMap::new()))
}

fn track_notification(room_id: OwnedRoomId, id: u32) {
    let mut map = active_notifications().lock();
    let entry = map.entry(room_id).or_default();
    if !entry.contains(&id) {
        entry.push(id);
    }
}

fn untrack_notification(room_id: &OwnedRoomId, id: u32) {
    let mut map = active_notifications().lock();
    if let Some(ids) = map.get_mut(room_id) {
        ids.retain(|&existing| existing != id);
        if ids.is_empty() {
            map.remove(room_id);
        }
    }
}

// Outstanding banners share a session-bus connection, including when a sync
// batch delivers many messages at once. The last dismissal releases it.
async fn notification_service() -> zbus::Result<Arc<Proxy<'static>>> {
    static SERVICE: Mutex<Weak<Proxy<'static>>> = Mutex::const_new(Weak::new());
    let mut service = SERVICE.lock().await;
    if let Some(proxy) = service.upgrade() {
        return Ok(proxy);
    }
    let proxy = Arc::new(
        Proxy::new_owned(
            Connection::session().await?,
            "org.freedesktop.Notifications",
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
        )
        .await?,
    );
    *service = Arc::downgrade(&proxy);
    Ok(proxy)
}

pub(super) async fn show(
    app: &AppHandle,
    target: MessageTarget,
    title: &str,
    body: &str,
) -> zbus::Result<()> {
    let proxy = notification_service().await?;
    let capabilities: Vec<String> = proxy.call("GetCapabilities", &()).await?;
    let supports_actions = capabilities.iter().any(|cap| cap == "actions");
    let actions = if supports_actions {
        vec!["default", "Open Pax"]
    } else {
        vec![]
    };
    let body = if capabilities.iter().any(|cap| cap == "body-markup") {
        glib::markup_escape_text(body).to_string()
    } else {
        body.to_owned()
    };
    // Subscribe before posting so an immediate click or dismissal is queued.
    let signals = if supports_actions {
        Some(proxy.receive_all_signals().await?)
    } else {
        None
    };
    let hints = HashMap::from([("desktop-entry", Value::new("pax"))]);
    let reply = proxy
        .call_method(
            "Notify",
            &("Pax", 0u32, "pax", title, body, actions, hints, -1i32),
        )
        .await?;
    let id: u32 = reply.body().deserialize()?;
    let room_id = target.room_id.clone();
    track_notification(room_id.clone(), id);
    let Some(mut signals) = signals else {
        return Ok(());
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut activation_token = None;
        while let Some(signal) = signals.next().await {
            // A restarted notification daemon can recycle the previous daemon's IDs.
            if signal.header().sender() != reply.header().sender() {
                break;
            }
            match signal.header().member().map(|name| name.as_str()) {
                Some("ActivationToken") => {
                    if let Ok((clicked, token)) = signal.body().deserialize::<(u32, String)>() {
                        if clicked == id {
                            activation_token = Some(token);
                        }
                    }
                }
                Some("ActionInvoked") => {
                    if let Ok((clicked, action)) = signal.body().deserialize::<(u32, String)>() {
                        if clicked == id && action == "default" {
                            untrack_notification(&room_id, id);
                            open(&app, target, activation_token);
                            break;
                        }
                    }
                }
                Some("NotificationClosed") => {
                    if let Ok((closed, _)) = signal.body().deserialize::<(u32, u32)>() {
                        if closed == id {
                            untrack_notification(&room_id, id);
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        untrack_notification(&room_id, id);
        drop(proxy);
    });
    Ok(())
}

pub(super) async fn dismiss_rooms(_: &AppHandle, room_ids: &[OwnedRoomId]) -> zbus::Result<()> {
    let ids: Vec<u32> = {
        let mut map = active_notifications().lock();
        room_ids
            .iter()
            .filter_map(|room_id| map.remove(room_id))
            .flatten()
            .collect()
    };
    if ids.is_empty() {
        return Ok(());
    }
    let proxy = notification_service().await?;
    for id in ids {
        let _ = proxy.call_method("CloseNotification", &(id,)).await;
    }
    Ok(())
}

pub(super) async fn dismiss_all(_: &AppHandle) -> zbus::Result<()> {
    let ids: Vec<u32> = {
        let mut map = active_notifications().lock();
        map.drain().flat_map(|(_, ids)| ids).collect()
    };
    if ids.is_empty() {
        return Ok(());
    }
    let proxy = notification_service().await?;
    for id in ids {
        let _ = proxy.call_method("CloseNotification", &(id,)).await;
    }
    Ok(())
}

fn open(app: &AppHandle, target: MessageTarget, activation_token: Option<String>) {
    message_open::open(app, target);
    // On Wayland the compositor can require this token to raise Pax.
    if let (Some(token), Some(window)) = (activation_token, app.get_webview_window("main")) {
        let _ = app.run_on_main_thread(move || {
            if let Ok(gtk_window) = window.gtk_window() {
                gtk_window.set_property("startup-id", token);
            }
        });
    }
}
