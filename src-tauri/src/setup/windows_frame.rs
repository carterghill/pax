use tauri::{WebviewWindow, WindowEvent};
use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{
        GetWindowLongW, SetWindowLongW, SetWindowPos, GWL_STYLE, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WS_MINIMIZE, WS_OVERLAPPEDWINDOW,
    },
};

pub(super) fn install(window: &WebviewWindow) {
    let main = window.clone();
    window.on_window_event(move |event| {
        if !matches!(event, WindowEvent::Resized(_) | WindowEvent::Focused(true)) {
            return;
        }
        let Ok(hwnd) = main.hwnd() else { return };
        let Some(style) = missing_frame(hwnd) else {
            return;
        };
        if !matches!(main.is_fullscreen(), Ok(false)) || !matches!(main.is_decorated(), Ok(true)) {
            return;
        }

        // Resync Tao's minimized flag with the now-restored HWND so that
        // subsequent fullscreen transitions can update the style normally.
        let _ = main.unminimize();
        match restore_frame(hwnd, style) {
            Ok(()) => log::info!("Restored missing Windows frame after fullscreen"),
            Err(error) => log::warn!("Could not restore Windows frame: {error}"),
        }
    });
}

// Tao strips WS_OVERLAPPEDWINDOW for WebView2 fullscreen. If minimized
// on exit, it can restore placement but skip the style write, even
// though is_decorated() still reports true.
fn missing_frame(hwnd: HWND) -> Option<u32> {
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    (style != 0 && style & (WS_OVERLAPPEDWINDOW | WS_MINIMIZE).0 == 0).then_some(style)
}

fn restore_frame(hwnd: HWND, style: u32) -> windows::core::Result<()> {
    unsafe {
        // The previous style is known to be nonzero.
        if SetWindowLongW(hwnd, GWL_STYLE, (style | WS_OVERLAPPEDWINDOW.0) as i32) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::{
        core::w,
        Win32::{
            Foundation::RECT,
            UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, GetClientRect, GetWindowRect, WS_CLIPSIBLINGS,
            },
        },
    };

    #[test]
    fn restores_caption_and_resize_border_without_moving_or_showing_window() {
        unsafe {
            let hwnd = CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                None,
                WS_OVERLAPPEDWINDOW | WS_CLIPSIBLINGS,
                50,
                50,
                640,
                480,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let original = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            let mut outer = RECT::default();
            let mut client = RECT::default();
            GetWindowRect(hwnd, &mut outer).unwrap();
            GetClientRect(hwnd, &mut client).unwrap();

            // Simulate the fullscreen style left behind at the restored size.
            let stripped = original & !WS_OVERLAPPEDWINDOW.0;
            SetWindowLongW(hwnd, GWL_STYLE, (stripped | WS_MINIMIZE.0) as i32);
            assert_eq!(missing_frame(hwnd), None);
            SetWindowLongW(hwnd, GWL_STYLE, stripped as i32);
            restore_frame(hwnd, missing_frame(hwnd).unwrap()).unwrap();

            assert_eq!(missing_frame(hwnd), None);
            assert_eq!(GetWindowLongW(hwnd, GWL_STYLE) as u32, original);
            let mut restored = RECT::default();
            GetWindowRect(hwnd, &mut restored).unwrap();
            assert_eq!(restored, outer);
            GetClientRect(hwnd, &mut restored).unwrap();
            assert_eq!(restored, client);
            DestroyWindow(hwnd).unwrap();
        }
    }
}
