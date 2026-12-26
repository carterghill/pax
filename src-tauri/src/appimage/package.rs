//! Only recognize the desktop client. Several distributions also ship an
//! unrelated archive program named pax. A package-name match is insufficient.
use super::*;
use std::process::{Command, Stdio};

const DESKTOP: &str = "/usr/share/applications/pax.desktop";
const BINARY: &str = "/usr/bin/pax";

#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq, Clone, Copy)]
pub(super) enum ManagerKind {
    Debian,
    RPM,
    Pacman,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq, Clone)]
pub(super) struct Package {
    pub manager: ManagerKind,
    pub version: String,
    pub desktop: String,
}

impl ManagerKind {
    fn removal(self) -> &'static [&'static str] {
        match self {
            Self::Debian => &["/usr/bin/dpkg", "--remove", "pax"],
            Self::RPM => &["/usr/bin/rpm", "-e", "pax"],
            Self::Pacman => &["/usr/bin/pacman", "-R", "--noconfirm", "pax"],
        }
    }
}

fn query(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .current_dir("/")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8(out.stdout).ok()?.trim().to_owned())
}

fn identify(desktop: &str, run: impl Fn(&str, &[&str]) -> Option<String>) -> Option<Package> {
    use ManagerKind::*;
    if !desktop.lines().any(|l| {
        l.strip_prefix("MimeType=")
            .is_some_and(|m| m.split(';').any(|s| s == "x-scheme-handler/pax"))
    }) || !desktop.lines().any(|l| {
        matches!(
            l.strip_prefix("Exec=")
                .and_then(|s| s.split_whitespace().next()),
            Some("pax" | "/usr/bin/pax")
        )
    }) {
        return None;
    }
    let mut found = None;
    for (manager, tool, list, info) in [
        (
            Debian,
            "/usr/bin/dpkg-query",
            &["-L", "pax"][..],
            &["-W", "-f=${db:Status-Status} ${Version}", "pax"][..],
        ),
        (
            RPM,
            "/usr/bin/rpm",
            &["-ql", "pax"],
            &["-q", "--qf", "%{VERSION}-%{RELEASE}", "pax"],
        ),
        (Pacman, "/usr/bin/pacman", &["-Qlq", "pax"], &["-Q", "pax"]),
    ] {
        let Some(files) = run(tool, list) else {
            continue;
        };
        if ![BINARY, DESKTOP]
            .iter()
            .all(|path| files.lines().any(|line| line == *path))
        {
            continue;
        }
        let raw = run(tool, info)?;
        let version = match manager {
            Debian => raw.strip_prefix("installed ")?,
            RPM => raw.as_str(),
            Pacman => raw.strip_prefix("pax ")?,
        };
        if found.is_some() || version.is_empty() || version.contains(char::is_whitespace) {
            return None;
        }
        found = Some(Package {
            manager,
            version: version.into(),
            desktop: desktop.into(),
        });
    }
    found
}

pub(super) fn detect() -> Option<Package> {
    if !Path::new(BINARY).is_file() {
        return None;
    }
    identify(&read(Path::new(DESKTOP)).ok()??, query)
}

pub(super) fn remove(expected: &Package) -> Result<(), String> {
    if detect().as_ref() != Some(expected) {
        return Err("The system package changed. Review it again.".into());
    }
    // Fixed, dependency-checking single-package operations. No shell, paths,
    // package names or flags supplied by the renderer. Never purge user data.
    let args = expected.manager.removal();
    let output=Command::new("/usr/bin/pkexec").args(args).current_dir("/")
        .env_remove("LD_LIBRARY_PATH").env_remove("LD_PRELOAD")
        .stdin(Stdio::null()).output()
        .map_err(|e|format!("Could not request administrator authorization ({e}). You can remove the system package in your software manager."))?;
    if matches!(output.status.code(), Some(126 | 127)) {
        return Err("Removal cancelled or not authorized. You can keep both versions.".into());
    }
    if !output.status.success() {
        return Err(format!(
            "Package removal failed. {}",
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(600)
                .collect::<String>()
        ));
    }
    if detect().is_some() {
        return Err("The system package is still installed.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requires_client_metadata_and_both_owned_files() {
        let desktop = "Exec=pax\nMimeType=x-scheme-handler/pax;";
        for (tool, version, kind) in [
            ("/usr/bin/dpkg-query", "installed 1.0", ManagerKind::Debian),
            ("/usr/bin/rpm", "1.0", ManagerKind::RPM),
            ("/usr/bin/pacman", "pax 1.0", ManagerKind::Pacman),
        ] {
            let mock = |program: &str, args: &[&str]| {
                (program == tool).then(|| {
                    if args.last() == Some(&"pax") && matches!(args[0], "-L" | "-ql" | "-Qlq") {
                        format!("{BINARY}\n{DESKTOP}")
                    } else {
                        version.into()
                    }
                })
            };
            let pkg = identify(desktop, mock).unwrap();
            assert_eq!(pkg.manager, kind);
            assert_eq!(pkg.version, "1.0");
            assert_eq!(pkg.manager.removal().last(), Some(&"pax"));
            assert!(identify("Exec=pax", mock).is_none());
        }
        assert!(identify(desktop, |_, _| Some(BINARY.into())).is_none());
    }
}
