//! Per-user installation for the Linux AppImage. All paths come from Tauri,
//! never from a webview request. A preview doubles as an optimistic lock.
mod files;
mod handoff;
mod icons;
mod package;

use files::{read, stamp, Changes};
pub(crate) use handoff::wait_for_installer;
use semver::Version;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
};
use tauri::{AppHandle, Manager};
use tempfile::NamedTempFile;

static INSTALLER: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);
static SOURCE: OnceLock<String> = OnceLock::new();
pub fn installer_active() -> bool {
    INSTALLER.load(Ordering::Acquire)
}
pub fn busy() -> bool {
    BUSY.load(Ordering::Acquire)
}
const ICON: &[u8] = include_bytes!("../icons/128x128@2x.png");

struct Launcher {
    source: PathBuf,
    home: PathBuf,
    data: PathBuf,
    root: PathBuf,
    version: Version,
    system: Option<package::Package>,
}

#[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    source: PathBuf,
    image: PathBuf,
    desktop: PathBuf,
    current: Option<String>,
    proposed: String,
    version: String,
    installed_version: Option<String>,
    mode: String,
    ask: bool,
    source_id: String,
    target_id: Option<String>,
    legacy: Option<PathBuf>,
    legacy_id: Option<String>,
    external: Option<PathBuf>,
    startup: Option<String>,
    owned_entry: bool,
    system: Option<package::Package>,
    offer_removal: bool,
    system_startup: bool,
}

impl Preview {
    fn duplicate(&self) -> bool {
        matches!(self.mode.as_str(), "same" | "update" | "downgrade")
    }
}

fn desktop_path(path: &Path) -> io::Result<String> {
    Ok(path
        .to_str()
        .filter(|s| !s.contains(char::is_control))
        .ok_or_else(|| io::Error::other("Unsupported application path"))?
        .replace('\\', r"\\"))
}
fn quoted(path: &Path) -> io::Result<String> {
    let exec = desktop_path(path)?
        .replace('%', "%%")
        .replace('\\', r"\\")
        .replace('"', r#"\\""#)
        .replace('$', r"\\$")
        .replace('`', r"\\`");
    Ok(format!("\"{exec}\""))
}
fn entry(image: &Path, icon: &Path) -> io::Result<String> {
    let exec = quoted(image)?;
    let icon = desktop_path(icon)?;
    Ok(format!(
        r#"[Desktop Entry]
Type=Application
Name=Pax
Comment=Chat and call on Matrix
Exec={exec} %u
Icon={icon}
Terminal=false
StartupWMClass=pax
Categories=Network;InstantMessaging;
MimeType=x-scheme-handler/pax;
"#
    ))
}

impl Launcher {
    fn detect(app: &AppHandle) -> Result<Option<Self>, String> {
        // A native Pax process can inherit AppImage variables from a parent.
        // Only offer to move the image whose runtime contains this binary.
        let env = app.env();
        let Some(mount) = env.appdir.map(PathBuf::from) else {
            return Ok(None);
        };
        if !mount.is_absolute() || !std::env::current_exe().is_ok_and(|exe| exe.starts_with(&mount))
        {
            return Ok(None);
        }
        let Some(source) = env.appimage.map(PathBuf::from) else {
            return Ok(None);
        };
        if !source.is_absolute() || !source.is_file() {
            return Ok(None);
        }
        let mut header = [0u8; 11];
        if !fs::File::open(&source)
            .is_ok_and(|mut f| std::io::Read::read_exact(&mut f, &mut header).is_ok())
            || &header[..4] != b"\x7fELF"
            || &header[8..] != b"AI\x02"
        {
            return Ok(None);
        }
        let data = app.path().data_dir().map_err(|e| e.to_string())?;
        Ok(Some(Self {
            source,
            home: app.path().home_dir().map_err(|e| e.to_string())?,
            root: data.join(&app.config().identifier).join("appimage"),
            data,
            version: app.package_info().version.clone(),
            system: package::detect(),
        }))
    }
    fn image(&self) -> PathBuf {
        self.home.join("Applications/Pax.AppImage")
    }
    fn desktop(&self) -> PathBuf {
        self.data.join("applications/pax.desktop")
    }
    fn icon(&self) -> PathBuf {
        self.data.join("icons/hicolor/256x256/apps/pax.png")
    }
    fn legacy(&self) -> PathBuf {
        self.root.join("Pax.AppImage")
    }
    fn record(&self) -> PathBuf {
        self.root.join("installed-version")
    }
    fn startup(&self) -> PathBuf {
        self.home.join(".config/autostart/pax.desktop")
    }
    fn kept(&self, pkg: &package::Package) -> PathBuf {
        let key = Sha256::digest(format!("{:?}-{}", pkg.manager, pkg.version));
        self.root.join(format!("keep-package-{key:x}"))
    }
    fn external(&self) -> Option<PathBuf> {
        let source = self.source.to_str()?;
        let escaped = quoted(&self.source).ok()?;
        for item in fs::read_dir(self.data.join("applications")).ok()?.flatten() {
            let path = item.path();
            if !path.extension().is_some_and(|s| s == "desktop") {
                continue;
            }
            let Ok(Some(text)) = read(&path) else {
                continue;
            };
            if text
                .lines()
                .filter_map(|l| l.strip_prefix("Exec="))
                .any(|cmd| {
                    cmd.contains(&escaped)
                        || cmd.split_whitespace().any(|arg| arg == source)
                        || cmd.contains(&format!("'{source}'"))
                })
            {
                return Some(path);
            }
        }
        None
    }
    fn preview(&self) -> io::Result<Preview> {
        let image = self.image();
        let source_id = stamp(&self.source)?.ok_or_else(|| {
            io::Error::other("The AppImage moved. Reopen it from its new location.")
        })?;
        if SOURCE.get().is_some_and(|s| s != &source_id) {
            return Err(io::Error::other(
                "The running AppImage has changed. Reopen it before installing.",
            ));
        }
        let target_id = stamp(&image)?;
        let current = read(&self.desktop())?;
        let proposed = entry(&image, &self.icon())?;
        let owned_entry = current.as_ref() == Some(&proposed);
        let legacy_entry = entry(&self.legacy(), &self.root.join("pax.png"))?;
        let legacy = (target_id.is_none()
            && current.as_ref() == Some(&legacy_entry)
            && self.legacy().is_file())
        .then(|| self.legacy());
        let legacy_id = legacy.as_ref().map(|p| stamp(p)).transpose()?.flatten();
        let record = read(&self.record())?;
        let installed = record
            .as_deref()
            .and_then(|s| s.split_once('\n'))
            .filter(|(_, id)| Some(*id) == target_id.as_deref())
            .and_then(|(v, _)| Version::parse(v).ok());
        let managed = installed.is_some();
        // A symlinked Applications directory or a hard link can make the
        // same file appear at two paths. Never offer to delete it as a copy.
        let running_installed = managed && target_id.as_ref() == Some(&source_id);
        let external = if legacy.is_none() && !running_installed {
            self.external()
        } else {
            None
        };
        let mode = if external.is_some() {
            "external"
        } else if running_installed {
            "installed"
        } else if legacy.is_some() {
            "migrate"
        } else if let Some(v) = &installed {
            match self.version.cmp(v) {
                std::cmp::Ordering::Less => "downgrade",
                std::cmp::Ordering::Greater => "update",
                _ => "same",
            }
        } else if target_id.is_some() && self.source != image {
            "conflict"
        } else {
            "install"
        };
        let startup = read(&self.startup())?.filter(|text| {
            text.contains("Comment=paxstartup script")
                && text
                    .lines()
                    .filter_map(|l| l.strip_prefix("Exec="))
                    .any(|exec| {
                        (self.system.is_some()
                            && matches!(exec.trim().trim_matches('"'), "pax" | "/usr/bin/pax"))
                            || [&self.source, &image, &self.legacy()].iter().any(|p| {
                                exec.trim() == p.to_string_lossy()
                                    || quoted(p).is_ok_and(|s| s == exec.trim())
                            })
                    })
        });
        let system_startup = startup.as_ref().is_some_and(|text| {
            text.lines()
                .filter_map(|l| l.strip_prefix("Exec="))
                .any(|exec| matches!(exec.trim().trim_matches('"'), "pax" | "/usr/bin/pax"))
        });
        let offer_removal = mode == "installed"
            && !system_startup
            && owned_entry
            && self
                .system
                .as_ref()
                .is_some_and(|pkg| !self.kept(pkg).exists());
        Ok(Preview {
            system: self.system.clone(),
            offer_removal,
            system_startup,
            source: self.source.clone(),
            image,
            desktop: self.desktop(),
            current,
            proposed,
            version: self.version.to_string(),
            installed_version: installed.map(|v| v.to_string()),
            mode: mode.into(),
            ask: offer_removal || !matches!(mode, "installed" | "external"),
            source_id,
            target_id,
            legacy,
            legacy_id,
            external,
            startup,
            owned_entry,
        })
    }

    fn check(&self, p: &Preview) -> io::Result<()> {
        if self.preview()? != *p {
            return Err(io::Error::other(
                "The installation changed. Review it again before continuing.",
            ));
        }
        Ok(())
    }

    fn open_installed(
        &self,
        p: &Preview,
        delete_installer: bool,
        launch: impl FnOnce(&Path) -> io::Result<Box<dyn Write>>,
    ) -> io::Result<()> {
        self.check(p)?;
        if !p.duplicate() {
            return Err(io::Error::other("No separate managed installation found."));
        }
        let mut child = launch(&self.image())?;
        // The child connected from the installed executable and is waiting
        // for our PID. Recheck both files before moving anything aside.
        self.check(p)?;
        let mut changes = Changes::default();
        if delete_installer {
            changes.replace(&self.source, None).map_err(|e| {
                io::Error::other(format!(
                    "Could not delete the installer ({e}). You can open Pax and keep the file."
                ))
            })?;
        }
        child.write_all(&std::process::id().to_le_bytes())?;
        changes.commit();
        Ok(())
    }

    fn install(
        &self,
        p: &Preview,
        package_choice: Option<PackageChoice>,
        launch: impl FnOnce(&Path) -> io::Result<Box<dyn Write>>,
    ) -> io::Result<bool> {
        self.check(p)?;
        if matches!(p.mode.as_str(), "external" | "conflict") {
            return Err(io::Error::other("Cannot replace this AppImage."));
        }
        let moving = p.mode != "installed" && self.source != self.image();
        let staged = if moving {
            Some(files::stage_image(&self.source, &self.image())?)
        } else {
            None
        };
        self.check(p)?;
        if files::regular(&self.icon())?.is_some()
            && fs::read(self.icon())? != ICON
            && !p.owned_entry
        {
            return Err(io::Error::other(format!(
                "Another icon exists at {}. Move it before installing.",
                self.icon().display()
            )));
        }
        let mut changes = Changes::default();
        if let Some(tmp) = staged {
            changes.replace(&self.image(), Some(tmp))?
        }
        changes.write(&self.icon(), ICON)?;
        changes.write(&self.desktop(), p.proposed.as_bytes())?;
        if let Some(startup) = &p.startup {
            let exec = quoted(&self.image())?;
            let new = startup
                .lines()
                .map(|l| {
                    if l.starts_with("Exec=") {
                        format!("Exec={exec}")
                    } else {
                        l.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            changes.write(&self.startup(), new.as_bytes())?;
        }
        let id =
            stamp(&self.image())?.ok_or_else(|| io::Error::other("Missing installed AppImage"))?;
        changes.write(&self.record(), format!("{}\n{id}", self.version).as_bytes())?;
        // Only an explicit package switch changes this preference. Stage it
        // with the launcher so a failed handoff restores the previous choice.
        // Removal itself still requires authorization from the installed app.
        if matches!(p.mode.as_str(), "install" | "migrate") {
            if let Some(system) = &self.system {
                let marker = self.kept(system);
                match package_choice {
                    Some(PackageChoice::Keep) => changes.write(&marker, b"")?,
                    Some(PackageChoice::Remove) => changes.replace(&marker, None)?,
                    None => {
                        return Err(io::Error::other(
                            "Choose whether to keep the system package.",
                        ))
                    }
                }
            }
        }
        if moving {
            let mut child = launch(&self.image())?;
            if stamp(&self.source)?.as_ref() != Some(&p.source_id) {
                return Err(io::Error::other(
                    "The download changed during installation.",
                ));
            }
            changes.replace(&self.source, None)?;
            if let Some(old) = &p.legacy {
                if *old != self.source {
                    if stamp(old)? != p.legacy_id {
                        return Err(io::Error::other("The previous installation changed."));
                    }
                    changes.replace(old, None)?;
                }
            }
            child.write_all(&std::process::id().to_le_bytes())?;
        }
        changes.commit();
        Ok(moving)
    }

    fn uninstall(&self, p: &Preview) -> io::Result<()> {
        self.check(p)?;
        if p.mode != "installed" && !p.duplicate() {
            return Err(io::Error::other("No managed installation to uninstall."));
        }
        let mut changes = Changes::default();
        if p.owned_entry {
            changes.replace(&self.desktop(), None)?
        }
        if p.startup.is_some() && !p.system_startup {
            changes.replace(&self.startup(), None)?
        }
        if fs::read(self.icon()).is_ok_and(|b| b == ICON) {
            changes.replace(&self.icon(), None)?
        }
        changes.replace(&self.record(), None)?;
        changes.replace(&self.image(), None)?;
        changes.commit();
        Ok(())
    }
}

pub fn set_file_icon(app: &AppHandle) {
    let Ok(Some(paths)) = Launcher::detect(app) else {
        return;
    };
    let Ok(Some(id)) = stamp(&paths.source) else {
        return;
    };
    let _ = SOURCE.set(id.clone());
    // The updater replaces the inode in place. Only trust a new version after
    // that executable itself has launched at the managed location.
    if paths.source == paths.image() && paths.record().is_file() {
        let mut changes = Changes::default();
        if changes
            .write(
                &paths.record(),
                format!("{}\n{id}", paths.version).as_bytes(),
            )
            .is_ok()
        {
            changes.commit()
        }
    }
    let cache = app.path().cache_dir().ok();
    std::thread::spawn(move || icons::apply(&paths, cache));
}

fn window_mode(app: &AppHandle, installer: bool) {
    if INSTALLER.swap(installer, Ordering::AcqRel) == installer {
        return;
    }
    if let Some(window) = app.get_webview_window("main") {
        let (w, h, title) = if installer {
            (540, 610, "Install Pax")
        } else {
            (900, 600, "Pax")
        };
        let _ = window.set_title(title);
        let _ = window.set_size(tauri::LogicalSize::new(w, h));
        let _ = window.center();
    }
}

#[tauri::command]
pub async fn appimage_launcher(app: AppHandle, startup: bool) -> Result<Option<Preview>, String> {
    let Some(paths) = Launcher::detect(&app)? else {
        return Ok(None);
    };
    let preview = tauri::async_runtime::spawn_blocking(move || paths.preview())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    if startup && preview.ask {
        window_mode(&app, true);
        if preview.offer_removal {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_title("Pax installation");
            }
        }
    }
    Ok(Some(preview))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageChoice {
    Keep,
    Remove,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Install,
    Uninstall,
    Open,
    OpenOnly,
    Portable,
    Show,
    Keep,
    Retain,
    Remove,
}

#[tauri::command]
pub async fn save_appimage_launcher(
    app: AppHandle,
    expected: Preview,
    action: Action,
    package_choice: Option<PackageChoice>,
) -> Result<(), String> {
    if BUSY.swap(true, Ordering::AcqRel) {
        return Err("Another installation action is in progress.".into());
    }
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        if matches!(action, Action::Portable) {
            window_mode(&app, false);
            return Ok(());
        }
        if matches!(action, Action::Retain) {
            window_mode(&app, false);
        }
        let Some(paths) = Launcher::detect(&app)? else {
            return Err("Reopen the AppImage first.".into());
        };
        let exit = match action {
            Action::Keep => {
                paths.check(&expected).map_err(|e| e.to_string())?;
                if paths.system.is_none()
                    || !matches!(expected.mode.as_str(), "install" | "migrate")
                {
                    return Err("No system installation found.".into());
                }
                true
            }
            Action::Retain | Action::Remove => {
                paths.check(&expected).map_err(|e| e.to_string())?;
                let system = paths.system.as_ref().ok_or("No system package found.")?;
                if expected.mode != "installed" || !expected.owned_entry || expected.system_startup
                {
                    return Err(
                        "Repair the AppImage installation before removing the system package."
                            .into(),
                    );
                }
                if matches!(action, Action::Remove) {
                    package::remove(system)?;
                } else {
                    fs::File::create_new(paths.kept(system)).map_err(|e| e.to_string())?;
                }
                false
            }
            Action::Portable => unreachable!(),
            Action::Show => {
                crate::commands::downloads::open_containing_folder(
                    app.clone(),
                    paths.source.to_string_lossy().into_owned(),
                )?;
                false
            }
            Action::Install => paths
                .install(&expected, package_choice, |p| {
                    Ok(Box::new(handoff::start(p)?))
                })
                .map_err(|e| e.to_string())?,
            Action::Uninstall => {
                paths.uninstall(&expected).map_err(|e| e.to_string())?;
                true
            }
            Action::Open | Action::OpenOnly => {
                paths
                    .open_installed(&expected, matches!(action, Action::Open), |p| {
                        Ok(Box::new(handoff::start(p)?))
                    })
                    .map_err(|e| e.to_string())?;
                true
            }
        };
        if exit {
            app.exit(0)
        } else if matches!(action, Action::Install | Action::Retain | Action::Remove)
            && installer_active()
        {
            window_mode(&app, false)
        }
        Ok(())
    })
    .await;
    BUSY.store(false, Ordering::Release);
    result.map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests;
