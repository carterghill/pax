//! One request per process. Keep both ends private and wait for the helper
//! to exit before using its fixed-size reply (an OSStatus and, on success, a key).
use std::{
    io::{self, Read},
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    process::{Command, Stdio},
};

pub(super) fn request(
    helper: &Path,
    service: &str,
    account: &str,
    create: bool,
    quiet: bool,
    key: &mut [u8; 32],
) -> io::Result<i32> {
    let (mut socket, peer) = UnixStream::pair()?;
    let status = Command::new(helper)
        .args([
            service,
            account,
            if create { "create" } else { "read" },
            if quiet { "quiet" } else { "prompt" },
        ])
        .stdin(OwnedFd::from(peer))
        .stdout(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(io::Error::other("Keychain helper rejected request"));
    }
    let mut code = [0; 4];
    socket.read_exact(&mut code)?;
    let code = i32::from_ne_bytes(code);
    if code == 0 {
        socket.read_exact(key)?;
    }
    Ok(code)
}
