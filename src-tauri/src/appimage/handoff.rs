//! A private socket lets the new binary acknowledge startup before we remove
//! the download. Wait for the old process to exit before registering on D-Bus.
use super::*;
use std::{
    io::Read,
    os::unix::net::{UnixListener, UnixStream},
    process::Command,
    time::{Duration, Instant},
};

const KEY: &str = "PAX_INSTALL_HANDOFF";

// AppRun prepends its mount to PATH. Removing the entire variable also
// hides the host's fusermount binary from the next AppImage runtime.
fn clean_environment(
    command: &mut Command,
    mount: &Path,
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) {
    let mut has_path = false;
    for (key, value) in vars {
        let search_path = key == "PATH";
        has_path |= search_path;
        if !search_path && !std::env::split_paths(&value).any(|p| p.starts_with(mount)) {
            continue;
        }
        let remaining = std::env::split_paths(&value)
            .filter(|p| !p.as_os_str().is_empty() && !p.starts_with(mount));
        // Components came from split_paths, so none contain the Unix separator.
        let cleaned = std::env::join_paths(remaining).expect("valid Unix path list");
        if !cleaned.is_empty() {
            command.env(key, cleaned);
        } else if search_path {
            has_path = false;
        } else {
            command.env_remove(key);
        }
    }
    if !has_path {
        command.env("PATH", "/usr/bin:/bin");
    }
}

pub(super) fn start(image: &Path) -> io::Result<UnixStream> {
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("ready");
    let listener = UnixListener::bind(&socket)?;
    listener.set_nonblocking(true)?;
    let mut command = Command::new(image);
    if let Some(mount) = std::env::var_os("APPDIR") {
        clean_environment(&mut command, Path::new(&mount), std::env::vars_os());
    }
    for key in ["APPIMAGE", "APPDIR", "ARGV0", "OWD"] {
        command.env_remove(key);
    }
    let mut child = command
        .env(KEY, &socket)
        .args(
            std::env::args_os()
                .skip(1)
                .filter(|a| a.to_string_lossy().starts_with("pax:")),
        )
        .spawn()?;
    let started = Instant::now();
    loop {
        match listener.accept() {
            Ok((stream, _)) => return Ok(stream),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "Installed Pax exited before startup ({status}). Your original file was kept."
            )));
        }
        if started.elapsed() > Duration::from_secs(30) {
            return Err(io::Error::other(
                "Installed Pax did not respond within 30 seconds. Your original file was kept.",
            ));
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

pub(crate) fn wait_for_installer() {
    let Some(socket) = std::env::var_os(KEY) else {
        return;
    };
    std::env::remove_var(KEY);
    let mut pid = [0; 4];
    if UnixStream::connect(socket)
        .and_then(|mut s| s.read_exact(&mut pid))
        .is_err()
    {
        std::process::exit(1)
    }
    let parent = PathBuf::from(format!("/proc/{}", u32::from_le_bytes(pid)));
    for _ in 0..600 {
        if !parent.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relaunch_keeps_host_tools_but_drops_the_previous_mount() {
        let mut cmd = Command::new("Pax.AppImage");
        clean_environment(
            &mut cmd,
            Path::new("/tmp/.mount_Pax"),
            [
                (
                    "PATH".into(),
                    "/tmp/.mount_Pax/usr/bin:/usr/local/bin:/usr/bin:/bin".into(),
                ),
                (
                    "LD_LIBRARY_PATH".into(),
                    "/opt/lib:/tmp/.mount_Pax/usr/lib:".into(),
                ),
                ("GTK_PATH".into(), "/tmp/.mount_Pax/usr/lib/gtk".into()),
            ],
        );
        let env: std::collections::HashMap<_, _> = cmd.get_envs().collect();
        assert_eq!(
            env[std::ffi::OsStr::new("PATH")],
            Some(std::ffi::OsStr::new("/usr/local/bin:/usr/bin:/bin"))
        );
        assert_eq!(
            env[std::ffi::OsStr::new("LD_LIBRARY_PATH")],
            Some(std::ffi::OsStr::new("/opt/lib"))
        );
        assert_eq!(env[std::ffi::OsStr::new("GTK_PATH")], None);
    }

    #[test]
    fn mount_only_path_gets_system_fallback() {
        let mut cmd = Command::new("Pax.AppImage");
        clean_environment(
            &mut cmd,
            Path::new("/mount"),
            [("PATH".into(), "/mount/bin".into())],
        );
        assert_eq!(
            cmd.get_envs().next().unwrap().1,
            Some(std::ffi::OsStr::new("/usr/bin:/bin"))
        );
    }
}
