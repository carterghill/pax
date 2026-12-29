//! NSIS replaces pax.exe. Hand the signed download to an independent window
//! and wait for its first frame before shutting down the main process.
use sha2::{Digest, Sha256};
use std::{io::Write, path::Path, process::Stdio, time::Duration};
use tauri::{ipc::Channel, Manager, ResourceId, Webview};
use tauri_plugin_updater::Update;
use tokio::{io::AsyncReadExt, process::Command, time::timeout};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE},
};

const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/PaxUpdater.exe"));

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Palette {
    bg_secondary: String,
    bg_tertiary: String,
    text_heading: String,
    text_secondary: String,
    border: String,
}

#[tauri::command]
pub async fn install_windows_update(
    webview: Webview,
    rid: ResourceId,
    palette: Palette,
    progress: Channel<Option<u8>>,
) -> Result<(), String> {
    // Use the exact update selected by check(), including its target and
    // signature. Never accept an executable path or URL from the frontend.
    let update = webview
        .resources_table()
        .get::<Update>(rid)
        .map_err(|e| e.to_string())?;
    if !update.download_url.path().ends_with("-setup.exe") {
        return Err("Expected a Pax Windows setup executable.".into());
    }
    let mut downloaded = 0u64;
    let mut last = None;
    let bytes = update
        .download(
            |chunk, total| {
                downloaded += chunk as u64;
                let percent = total
                    .filter(|&n| n > 0)
                    .map(|n| (downloaded * 100 / n).min(99) as u8);
                if last != Some(percent) {
                    let _ = progress.send(percent);
                    last = Some(percent);
                }
            },
            || {},
        )
        .await
        .map_err(|e| e.to_string())?;
    // download() verifies the signature before returning.
    let _ = progress.send(Some(100));
    let cache = webview
        .app_handle()
        .path()
        .app_cache_dir()
        .map_err(|e| e.to_string())?;
    start(&cache.join("updater"), &bytes, &update.version, palette)
        .await
        .map_err(|e| format!("Could not start the Pax updater. {e}"))?;
    webview.app_handle().exit(0);
    Ok(())
}

async fn start(dir: &Path, bytes: &[u8], version: &str, palette: Palette) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let helper = dir.join("PaxUpdater.exe");
    let mut binary = tempfile::NamedTempFile::new_in(dir)?;
    binary.write_all(HELPER)?;
    drop(binary.persist(&helper)?);

    let mut setup = tempfile::Builder::new()
        .prefix("pax-")
        .suffix("-setup.exe")
        .tempfile_in(dir)?;
    setup.write_all(bytes)?;
    let mut setup = setup.into_temp_path();
    let mut child = Command::new(helper)
        .current_dir(dir)
        .arg(std::process::id().to_string())
        .arg(setup.file_name().unwrap())
        .arg(format!("{:X}", Sha256::digest(bytes)))
        .arg(version)
        .args([
            palette.bg_secondary,
            palette.bg_tertiary,
            palette.text_heading,
            palette.text_secondary,
            palette.border,
        ])
        .stdout(Stdio::piped())
        .spawn()?;

    // The helper locks and checks the staged file before acknowledging.
    // If it cannot start, keep Pax running and allow a retry.
    let mut stdout = child.stdout.take().unwrap();
    if !matches!(
        timeout(Duration::from_secs(20), stdout.read_u8()).await,
        Ok(Ok(1))
    ) {
        let _ = child.kill().await;
        return Err(std::io::Error::other("The updater did not become ready."));
    }
    // The helper removes the installer when NSIS exits.
    setup.disable_cleanup(true);
    Ok(())
}

/// Called after React mounts. Only the requested version can dismiss the window.
#[tauri::command]
pub fn windows_update_ready(app: tauri::AppHandle) {
    let name: Vec<u16> = format!("Local\\Pax.Update.{}\0", app.package_info().version)
        .encode_utf16()
        .collect();
    unsafe {
        let event = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if !event.is_null() {
            SetEvent(event);
            CloseHandle(event);
        }
    }
}
