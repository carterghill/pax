use std::{
    fs,
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use tauri::{AppHandle, Manager};
use tempfile::NamedTempFile;
use webkit2gtk::gio::{self, prelude::FileExt};

struct Launcher {
    source: PathBuf,
    root: PathBuf,
    desktop: PathBuf,
}

impl Launcher {
    fn detect(app: &AppHandle) -> Result<Option<Self>, String> {
        let Some(source) = app.env().appimage.map(PathBuf::from) else {
            return Ok(None);
        };
        if !source.is_absolute() || !source.is_file() {
            return Ok(None);
        }
        let data = app.path().data_dir().map_err(|e| e.to_string())?;
        Ok(Some(Self {
            source,
            root: data.join(app.config().identifier.as_str()).join("appimage"),
            desktop: data.join("applications/pax.desktop"),
        }))
    }

    fn image(&self) -> PathBuf {
        self.root.join("Pax.AppImage")
    }
    fn icon(&self) -> PathBuf {
        self.root.join("pax.png")
    }
    fn answered(&self) -> PathBuf {
        self.root.join("launcher-answered")
    }

    fn preview(&self) -> io::Result<Preview> {
        let image = self.image();
        let current = match fs::symlink_metadata(&self.desktop) {
            Ok(m) if m.is_file() && m.len() <= 1024 * 1024 => Some(fs::read_to_string(&self.desktop)?),
            Ok(_) => return Err(io::Error::other("Cannot safely replace this launcher. Check pax.desktop for a symbolic link or oversized file.")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let exec = desktop_path(&image)?
            .replace('%', "%%")
            .replace('\\', r"\\")
            .replace('"', r#"\\""#)
            .replace('$', r"\\$")
            .replace('`', r"\\`");
        let icon = desktop_path(&self.icon())?;
        let proposed = format!(
            r#"[Desktop Entry]
Type=Application
Name=Pax
Comment=Chat and call on Matrix
Exec="{exec}" %u
Icon={icon}
Terminal=false
StartupWMClass=pax
Categories=Network;InstantMessaging;
MimeType=x-scheme-handler/pax;
"#
        );
        Ok(Preview {
            desktop: self.desktop.clone(),
            current,
            proposed,
            copy: self.source != image,
            installed: image.try_exists()?,
            image,
            ask: !self.answered().try_exists()?,
        })
    }

    fn install(&self, expected: &Preview) -> io::Result<()> {
        let check = || {
            if self.preview()? != *expected {
                return Err(io::Error::other(
                    "The launcher changed. Review it again before saving.",
                ));
            }
            Ok(())
        };
        check()?;
        self.write_icon()?;
        let dir = self.desktop.parent().unwrap();
        fs::create_dir_all(dir)?;
        let mut entry = NamedTempFile::new_in(dir)?;
        entry.write_all(expected.proposed.as_bytes())?;
        entry
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
        if expected.copy {
            let mut copy = NamedTempFile::new_in(&self.root)?;
            io::copy(&mut fs::File::open(&self.source)?, &mut copy)?;
            copy.as_file()
                .set_permissions(fs::Permissions::from_mode(0o755))?;
            copy.as_file().sync_all()?;
            check()?;
            copy.persist(self.image())?;
        }
        if expected.current.is_none() {
            entry.persist_noclobber(&self.desktop)?;
        } else {
            entry.persist(&self.desktop)?;
        }
        if expected.copy {
            apply_icon(&self.image(), &self.icon());
        }
        Ok(())
    }

    fn write_icon(&self) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        let bytes = include_bytes!("../icons/128x128@2x.png");
        if fs::read(self.icon()).is_ok_and(|existing| existing == bytes) {
            return Ok(());
        }
        let mut file = NamedTempFile::new_in(&self.root)?;
        file.write_all(bytes)?;
        file.persist(self.icon())?;
        Ok(())
    }
}

fn desktop_path(path: &Path) -> io::Result<String> {
    let s = path
        .to_str()
        .filter(|s| !s.contains(char::is_control))
        .ok_or_else(|| io::Error::other("Unsupported application data path"))?;
    Ok(s.replace('\\', r"\\"))
}

// GVfs metadata is optional. Never modify the signed AppImage bytes.
fn apply_icon(image: &Path, icon: &Path) {
    let _ = gio::File::for_path(image).set_attribute_string(
        "metadata::custom-icon",
        &gio::File::for_path(icon).uri(),
        gio::FileQueryInfoFlags::NONE,
        None::<&gio::Cancellable>,
    );
}

pub fn set_file_icon(app: &AppHandle) {
    if let Ok(Some(paths)) = Launcher::detect(app) {
        std::thread::spawn(move || {
            if paths.write_icon().is_ok() {
                apply_icon(&paths.source, &paths.icon());
            }
        });
    }
}

#[derive(serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Preview {
    desktop: PathBuf,
    current: Option<String>,
    proposed: String,
    image: PathBuf,
    copy: bool,
    installed: bool,
    ask: bool,
}

#[tauri::command]
pub fn appimage_launcher(app: AppHandle) -> Result<Option<Preview>, String> {
    Launcher::detect(&app)?
        .map(|p| p.preview())
        .transpose()
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn save_appimage_launcher(
    app: AppHandle,
    expected: Option<Preview>,
) -> Result<(), String> {
    let paths = Launcher::detect(&app)?.ok_or("Open the Pax AppImage first.")?;
    tauri::async_runtime::spawn_blocking(move || -> io::Result<()> {
        if let Some(preview) = expected {
            paths.install(&preview)?;
        }
        fs::create_dir_all(&paths.root)?;
        fs::File::create_new(paths.answered())
            .map(|_| ())
            .or_else(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    Ok(())
                } else {
                    Err(e)
                }
            })
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(dir: &Path) -> Launcher {
        let source = dir.join("download.AppImage");
        fs::write(&source, b"test image").unwrap();
        Launcher {
            source,
            root: dir.join("Pax files"),
            desktop: dir.join("applications/pax.desktop"),
        }
    }

    #[test]
    fn installed_launcher_survives_moving_download() {
        let dir = tempfile::tempdir().unwrap();
        let paths = fixture(dir.path());
        let preview = paths.preview().unwrap();
        assert!(preview.current.is_none() && preview.ask);
        paths.install(&preview).unwrap();
        fs::rename(&paths.source, dir.path().join("moved")).unwrap();
        let entry = fs::read_to_string(&paths.desktop).unwrap();
        assert!(entry.contains(&format!("Exec=\"{}\" %u", paths.image().display())));
        assert!(entry.contains(&format!("Icon={}", paths.icon().display())));
        assert!(paths.icon().is_file());
        assert_eq!(fs::read(paths.image()).unwrap(), b"test image");
        assert_ne!(
            fs::metadata(paths.image()).unwrap().permissions().mode() & 0o100,
            0
        );
    }

    #[test]
    fn replacement_requires_matching_preview() {
        let dir = tempfile::tempdir().unwrap();
        let paths = fixture(dir.path());
        fs::create_dir_all(paths.desktop.parent().unwrap()).unwrap();
        fs::write(&paths.desktop, "old").unwrap();
        let preview = paths.preview().unwrap();
        assert_eq!(preview.current.as_deref(), Some("old"));
        fs::write(&paths.desktop, "edited").unwrap();
        assert!(paths.install(&preview).is_err());
        assert_eq!(fs::read_to_string(&paths.desktop).unwrap(), "edited");
        paths.install(&paths.preview().unwrap()).unwrap();
        assert_eq!(
            fs::read_to_string(&paths.desktop).unwrap(),
            preview.proposed
        );
    }
}
