use super::{load_keyring_key, Key, Path, Purpose};
use parking_lot::Mutex;
use security_framework::os::macos::keychain::SecKeychain;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(debug_assertions)]
mod dev;

pub(crate) const APPROVAL_REQUIRED: &str = "pax needs permission to use your Mac Keychain.";

pub(crate) fn approval_message(message: String) -> String {
    #[cfg(debug_assertions)]
    if std::env::var_os("PAX_DEV_KEYCHAIN_SHA256").is_some() {
        return format!(
            "{message} To remember access across rebuilds, check that the requester is pax-dev-keychain before choosing Always Allow for each item."
        );
    }
    message
}

pub(super) fn needs_approval(error: &keyring::Error) -> bool {
    match error {
        keyring::Error::PlatformFailure(error) => error
            .downcast_ref::<security_framework::base::Error>()
            // User cancelled, authentication failed, interaction not allowed or required.
            .is_some_and(|e| matches!(e.code(), -128 | -25293 | -25308 | -25315)),
        _ => false,
    }
}

// Restore can move between Tokio workers and refresh tokens on another thread.
// A concurrent operation can only be made quieter, never more privileged.
static QUIET_RESTORES: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct QuietRestore;

impl QuietRestore {
    pub(crate) fn start() -> Self {
        QUIET_RESTORES.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for QuietRestore {
    fn drop(&mut self) {
        QUIET_RESTORES.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(super) fn load_key(base: &Path, create: bool, purpose: Purpose) -> Result<Key, String> {
    // Serialize reads and creation even when separate helper processes handle
    // them, so simultaneous requests cannot race first use or show two dialogs.
    static ACCESS: Mutex<()> = Mutex::new(());
    let _access = ACCESS.lock();

    // Only the local debug runner opts in. Never retry a failed helper request
    // as the changing app executable: that would prompt for a second caller.
    #[cfg(debug_assertions)]
    if let Some(expected) = std::env::var_os("PAX_DEV_KEYCHAIN_SHA256") {
        return load_dev_key(&expected, base, create, purpose);
    }
    with_keychain(|| load_keyring_key(base, create, purpose))
}

#[cfg(debug_assertions)]
fn load_dev_key(
    expected: &std::ffi::OsStr,
    base: &Path,
    create: bool,
    purpose: Purpose,
) -> Result<Key, String> {
    use sha2::{Digest, Sha256};
    let error = "Could not verify the development Keychain helper. Run npm start again.";
    let helper = std::env::current_exe()
        .map_err(|_| error)?
        .with_file_name("pax-dev-keychain");
    let digest = Sha256::digest(std::fs::read(&helper).map_err(|_| error)?);
    if expected != std::ffi::OsStr::new(&format!("{digest:x}")) {
        return Err(error.into());
    }
    let (service, account) = super::item(base, purpose)?;
    let quiet = QUIET_RESTORES.load(Ordering::SeqCst) != 0
        || !SecKeychain::user_interaction_allowed().map_err(|_| APPROVAL_REQUIRED)?;
    let mut key = Key::new([0; 32]);
    let code = dev::request(&helper, service, &account, create, quiet, &mut key)
        .map_err(|_| "The development Keychain helper could not complete the request.")?;
    if code != 0 {
        let error = security_framework::base::Error::from_code(code);
        return Err(super::vault_error(keyring::macos::decode_error(error)));
    }
    Ok(key)
}

fn with_keychain<T>(operation: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    // keyring uses the file-based login Keychain. Its UI setting is process-wide.
    // Serialize access and restore the prior setting before leaving this call,
    // including on errors. Never hold the setting across a network request.
    let _quiet = if QUIET_RESTORES.load(Ordering::SeqCst) != 0
        && SecKeychain::user_interaction_allowed().map_err(|_| APPROVAL_REQUIRED)?
    {
        Some(SecKeychain::disable_user_interaction().map_err(|_| APPROVAL_REQUIRED)?)
    } else {
        None
    };
    operation()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_restore_cannot_prompt_even_on_a_worker_and_restores_the_ui_policy() {
        let before = SecKeychain::user_interaction_allowed().unwrap();
        let restore = QuietRestore::start();
        let result = std::thread::spawn(|| {
            with_keychain(|| {
                assert!(!SecKeychain::user_interaction_allowed().unwrap());
                Err::<(), _>("locked".to_owned())
            })
        })
        .join()
        .unwrap();
        assert_eq!(result.unwrap_err(), "locked");
        assert_eq!(SecKeychain::user_interaction_allowed().unwrap(), before);
        drop(restore);
        with_keychain(|| {
            assert_eq!(SecKeychain::user_interaction_allowed().unwrap(), before);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn denial_and_missing_key_stay_distinct() {
        for code in [-128, -25293, -25308, -25315] {
            let error = security_framework::base::Error::from_code(code);
            assert!(needs_approval(&keyring::Error::PlatformFailure(Box::new(
                error
            ))));
        }
        assert!(!needs_approval(&keyring::Error::NoEntry));
    }
}
