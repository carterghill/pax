use std::path::Path;

use zeroize::Zeroizing;

pub(crate) type Key = Zeroizing<[u8; 32]>;

enum Purpose {
    Matrix,
    Session,
}

pub(super) fn load(base: &Path, create: bool) -> Result<Key, String> {
    load_key(base, create, Purpose::Matrix)
}

pub(crate) fn session_key(base: &Path, create: bool) -> Result<Key, String> {
    load_key(base, create, Purpose::Session)
}

fn decode(bytes: Vec<u8>) -> Result<Key, String> {
    let bytes = Zeroizing::new(bytes);
    let mut key = Zeroizing::new([0; 32]);
    if bytes.len() != key.len() {
        return Err("The local encryption key is invalid.".into());
    }
    key.copy_from_slice(&bytes);
    Ok(key)
}

#[cfg(not(target_os = "android"))]
fn item(base: &Path, purpose: Purpose) -> Result<(&'static str, String), String> {
    use sha2::{Digest, Sha256};

    let base = base.canonicalize().map_err(super::store_error)?;
    let id = Sha256::digest(base.as_os_str().as_encoded_bytes());
    let service = match purpose {
        Purpose::Matrix => "com.carter.pax.matrix-crypto",
        Purpose::Session => "com.carter.pax.session-v1",
    };
    Ok((service, format!("{id:x}")))
}

#[cfg(not(target_os = "android"))]
fn entry(base: &Path, purpose: Purpose) -> Result<keyring::Entry, String> {
    let (service, account) = item(base, purpose)?;
    keyring::Entry::new(service, &account).map_err(vault_error)
}

#[cfg(target_os = "linux")]
fn load_key(base: &Path, create: bool, purpose: Purpose) -> Result<Key, String> {
    run_keyring(|| load_keyring_key(base, create, purpose))
}

// Linux Secret Service uses zbus's blocking API, which starts its own Tokio
// runtime. Keep the entire operation, including cleanup, outside Pax's runtime.
#[cfg(target_os = "linux")]
fn run_keyring(operation: impl FnOnce() -> Result<Key, String> + Send) -> Result<Key, String> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("pax-keyring".into())
            .spawn_scoped(scope, operation)
            .map_err(|_| "Could not start the system credential store worker.")?
            .join()
            .map_err(|_| "The system credential store worker stopped unexpectedly.")?
    })
}

#[cfg(all(test, target_os = "linux"))]
#[tokio::test]
async fn keyring_runs_outside_tokio_during_session_restore() {
    let result = run_keyring(|| {
        assert!(tokio::runtime::Handle::try_current().is_err());
        Err("credential store locked".into())
    });
    assert_eq!(result.unwrap_err(), "credential store locked");
}

#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(target_os = "macos")]
use macos::load_key;

#[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos")))]
use load_keyring_key as load_key;

#[cfg(not(target_os = "android"))]
fn load_keyring_key(base: &Path, create: bool, purpose: Purpose) -> Result<Key, String> {
    use chacha20poly1305::aead::rand_core::{OsRng, RngCore};

    let entry = entry(base, purpose)?;
    match entry.get_secret() {
        Ok(bytes) => decode(bytes),
        Err(keyring::Error::NoEntry) if create => {
            let mut key = Zeroizing::new([0; 32]);
            OsRng
                .try_fill_bytes(key.as_mut())
                .map_err(|_| "Could not generate a local encryption key.")?;
            entry.set_secret(key.as_ref()).map_err(vault_error)?;
            let saved = decode(entry.get_secret().map_err(vault_error)?)?;
            if *saved != *key {
                return Err("Could not verify the local encryption key.".into());
            }
            Ok(saved)
        }
        Err(error) => Err(vault_error(error)),
    }
}

#[cfg(not(target_os = "android"))]
fn vault_error(error: keyring::Error) -> String {
    #[cfg(target_os = "macos")]
    if macos::needs_approval(&error) {
        return macos::APPROVAL_REQUIRED.into();
    }
    if matches!(error, keyring::Error::NoEntry) {
        "The local encryption key is missing from your system credential store.".into()
    } else {
        "Could not access your system credential store. Unlock it and try again.".into()
    }
}

#[cfg(all(test, target_os = "windows"))]
#[test]
#[ignore = "Creates and removes an isolated Windows Credential Manager test entry"]
fn windows_session_vault_reopens_a_migrated_login() {
    use crate::commands::{auth, pax_auth::tests::TestDir};
    let dir = TestDir::new();
    let path = dir.0.join(auth::CREDENTIALS_FILENAME);
    let entry = entry(&dir.0, Purpose::Session).unwrap();
    assert!(matches!(entry.get_secret(), Err(keyring::Error::NoEntry)));
    std::fs::write(
        &path,
        serde_json::json!({
            "homeserver": "https://example.org",
            "session": {"user_id":"@alice:example.org", "device_id":"DEVICE",
                        "access_token":"synthetic-access", "refresh_token":"synthetic-refresh"}
        })
        .to_string(),
    )
    .unwrap();
    let first = auth::read_credentials_at(&path);
    let second = auth::read_credentials_at(&path);
    let cleanup = entry.delete_credential();
    first.unwrap().unwrap();
    cleanup.unwrap();
    let session = second.unwrap().unwrap().session.unwrap();
    assert_eq!(session.access_token, "synthetic-access");
    assert_eq!(session.refresh_token.as_deref(), Some("synthetic-refresh"));
    assert!(!std::fs::read_to_string(&path)
        .unwrap()
        .contains("synthetic-"));
    assert!(auth::read_credentials_at(&path).is_err());
}

#[cfg(target_os = "android")]
pub(crate) use android::initialize_android;
#[cfg(target_os = "android")]
use android::load_key;

#[cfg(target_os = "android")]
mod android {
    use super::{decode, Key, Path, Purpose};
    use jni::{
        objects::{GlobalRef, JByteArray, JClass, JValue},
        JavaVM,
    };
    use std::sync::OnceLock;

    static VAULT: OnceLock<(JavaVM, GlobalRef)> = OnceLock::new();

    pub(crate) fn initialize_android(vm: &JavaVM) -> jni::errors::Result<()> {
        let mut env = vm.get_env()?;
        let class = env.find_class("com/carter/pax/PaxStoreKey")?;
        let class = env.new_global_ref(class)?;
        let vm = env.get_java_vm()?;
        let _ = VAULT.set((vm, class));
        Ok(())
    }

    pub(super) fn load_key(base: &Path, create: bool, purpose: Purpose) -> Result<Key, String> {
        let error = "Could not open the encryption key in Android Keystore.";
        let (vm, class) = VAULT.get().ok_or(error)?;
        let mut env = vm.attach_current_thread().map_err(|_| error)?;
        let path = base.join(match purpose {
            Purpose::Matrix => "matrix-crypto-key.enc",
            Purpose::Session => "session-key-v1.enc",
        });
        let path = env
            .new_string(path.to_str().ok_or(error)?)
            .map_err(|_| error)?;
        let result = env.call_static_method(
            <&JClass>::from(class.as_obj()),
            "open",
            "(Ljava/lang/String;Z)[B",
            &[JValue::Object(&path), JValue::Bool(u8::from(create))],
        );
        let result = match result {
            Ok(value) => value.l().map_err(|_| error)?,
            Err(_) => {
                let _ = env.exception_clear();
                return Err(error.into());
            }
        };
        if result.is_null() {
            return Err("The local encryption key is missing from Android Keystore.".into());
        }
        decode(
            env.convert_byte_array(JByteArray::from(result))
                .map_err(|_| error)?,
        )
    }
}
