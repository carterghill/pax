use std::ffi::{c_char, CString};

use tauri::AppHandle;

use super::MessageTarget;

extern "C" {
    fn pax_show_unbundled_message(
        title: *const c_char,
        body: *const c_char,
        target: *const c_char,
        icon_png: *const u8,
        icon_length: usize,
    ) -> bool;
    fn pax_show_mac_message(title: *const c_char, body: *const c_char, target: *const c_char);
}

pub(super) async fn show(
    _: &AppHandle,
    target: MessageTarget,
    title: &str,
    body: &str,
) -> Result<(), String> {
    let title = CString::new(title.replace('\0', " ")).expect("NULs replaced");
    let body = CString::new(body.replace('\0', " ")).expect("NULs replaced");
    let payload = serde_json::to_string(&target).map_err(|e| e.to_string())?;
    let target = CString::new(payload).expect("JSON escapes NULs");
    const ICON: &[u8] = include_bytes!("../../../icons/128x128.png");
    // Both presenters copy the strings before scheduling work on the main thread.
    unsafe {
        if !pax_show_unbundled_message(
            title.as_ptr(),
            body.as_ptr(),
            target.as_ptr(),
            ICON.as_ptr(),
            ICON.len(),
        ) {
            pax_show_mac_message(title.as_ptr(), body.as_ptr(), target.as_ptr());
        }
    }
    Ok(())
}
