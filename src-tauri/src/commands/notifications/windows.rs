use matrix_sdk::ruma::{EventId, OwnedRoomId, RoomId};
use sha2::{Digest, Sha256};
use tauri::AppHandle;
use windows::{
    core::{IInspectable, HSTRING},
    Data::Xml::Dom::XmlDocument,
    Foundation::TypedEventHandler,
    UI::Notifications::{ToastNotification, ToastNotificationManager},
};

use super::MessageTarget;
use crate::commands::notifications::message_open;

const DEV_APP_ID: &str =
    r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe";

fn toast_app_id(app: &AppHandle) -> &str {
    if tauri::is_dev() {
        DEV_APP_ID
    } else {
        &app.config().identifier
    }
}

fn short_hash(prefix: &str, value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    let mut out = String::with_capacity(prefix.len() + 32);
    out.push_str(prefix);
    for byte in &digest[..16] {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn toast_group(room_id: &RoomId) -> String {
    short_hash("r_", room_id.as_str())
}

fn toast_tag(event_id: Option<&EventId>) -> String {
    match event_id {
        Some(id) => short_hash("e_", id.as_str()),
        None => format!("m_{}", uuid::Uuid::new_v4().simple()),
    }
}

pub(super) async fn show(
    app: &AppHandle,
    target: MessageTarget,
    title: &str,
    body: &str,
) -> windows::core::Result<()> {
    let xml = XmlDocument::new()?;
    xml.LoadXml(&HSTRING::from(r#"<toast><visual><binding template="ToastGeneric"><text/><text/></binding></visual></toast>"#))?;
    let lines = xml.GetElementsByTagName(&HSTRING::from("text"))?;
    for (index, line) in [title, body].into_iter().enumerate() {
        lines
            .Item(index as u32)?
            .AppendChild(&xml.CreateTextNode(&HSTRING::from(line))?)?;
    }

    // Installed toasts can outlive the process. Windows opens the registered Pax URL
    // in either the running instance or a fresh launch from Notification Center.
    if !tauri::is_dev() {
        let root = xml.DocumentElement()?;
        root.SetAttribute(&HSTRING::from("activationType"), &HSTRING::from("protocol"))?;
        root.SetAttribute(
            &HSTRING::from("launch"),
            &HSTRING::from(target.toast_url().as_str()),
        )?;
    }
    let toast = ToastNotification::CreateToastNotification(&xml)?;
    toast.SetGroup(&HSTRING::from(toast_group(&target.room_id)))?;
    toast.SetTag(&HSTRING::from(toast_tag(target.event_id.as_deref())))?;
    let app_id = toast_app_id(app);
    if tauri::is_dev() {
        // Match the notification plugin's fallback for an uninstalled executable.
        let app = app.clone();
        toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
            move |_, _| {
                message_open::open(&app, target.clone());
                Ok(())
            },
        ))?;
    }
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app_id))?.Show(&toast)
}

pub(super) async fn dismiss_rooms(
    app: &AppHandle,
    room_ids: &[OwnedRoomId],
) -> windows::core::Result<()> {
    if room_ids.is_empty() {
        return Ok(());
    }
    let history = ToastNotificationManager::History()?;
    let app_id = HSTRING::from(toast_app_id(app));
    for room_id in room_ids {
        let group = HSTRING::from(toast_group(room_id));
        let _ = history.RemoveGroupWithId(&group, &app_id);
    }
    Ok(())
}

pub(super) async fn dismiss_all(app: &AppHandle) -> windows::core::Result<()> {
    let history = ToastNotificationManager::History()?;
    let app_id = HSTRING::from(toast_app_id(app));
    let _ = history.ClearWithId(&app_id);
    Ok(())
}
