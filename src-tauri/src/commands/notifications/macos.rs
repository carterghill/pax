use std::ffi::{c_char, CString};

use matrix_sdk::ruma::OwnedRoomId;
use tauri::AppHandle;

use super::MessageTarget;

extern "C" {
    fn pax_show_unbundled_message(
        title: *const c_char,
        body: *const c_char,
        target: *const c_char,
        room_id: *const c_char,
        icon_png: *const u8,
        icon_length: usize,
    ) -> bool;
    fn pax_show_mac_message(
        title: *const c_char,
        body: *const c_char,
        target: *const c_char,
        room_id: *const c_char,
        event_id: *const c_char,
    );
    fn pax_dismiss_unbundled_rooms(rooms_json: *const c_char) -> bool;
    fn pax_dismiss_mac_rooms(rooms_json: *const c_char);
    fn pax_dismiss_unbundled_all() -> bool;
    fn pax_dismiss_mac_all();
}

pub(super) async fn show(
    _: &AppHandle,
    target: MessageTarget,
    title: &str,
    body: &str,
) -> Result<(), String> {
    let title = CString::new(title.replace('\0', " ")).expect("NULs replaced");
    let body = CString::new(body.replace('\0', " ")).expect("NULs replaced");
    let room_id = CString::new(target.room_id.as_str()).map_err(|e| e.to_string())?;
    let event_id = CString::new(target.event_id.as_deref().map_or("", |id| id.as_str()))
        .map_err(|e| e.to_string())?;
    let payload = serde_json::to_string(&target).map_err(|e| e.to_string())?;
    let target = CString::new(payload).expect("JSON escapes NULs");
    const ICON: &[u8] = include_bytes!("../../../icons/128x128.png");
    // Both presenters copy the strings before scheduling work on the main thread.
    unsafe {
        if !pax_show_unbundled_message(
            title.as_ptr(),
            body.as_ptr(),
            target.as_ptr(),
            room_id.as_ptr(),
            ICON.as_ptr(),
            ICON.len(),
        ) {
            pax_show_mac_message(
                title.as_ptr(),
                body.as_ptr(),
                target.as_ptr(),
                room_id.as_ptr(),
                event_id.as_ptr(),
            );
        }
    }
    Ok(())
}

pub(super) async fn dismiss_rooms(_: &AppHandle, room_ids: &[OwnedRoomId]) -> Result<(), String> {
    if room_ids.is_empty() {
        return Ok(());
    }
    let rooms: Vec<&str> = room_ids.iter().map(|id| id.as_str()).collect();
    let payload = serde_json::to_string(&rooms).map_err(|e| e.to_string())?;
    let json = CString::new(payload).expect("JSON escapes NULs");
    unsafe {
        if !pax_dismiss_unbundled_rooms(json.as_ptr()) {
            pax_dismiss_mac_rooms(json.as_ptr());
        }
    }
    Ok(())
}

pub(super) async fn dismiss_all(_: &AppHandle) -> Result<(), String> {
    unsafe {
        if !pax_dismiss_unbundled_all() {
            pax_dismiss_mac_all();
        }
    }
    Ok(())
}
