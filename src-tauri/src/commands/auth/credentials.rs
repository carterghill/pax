//! Keep the tokens and the server, device and OAuth details they belong to in
//! one authenticated record. Only token-free login hints can be saved in clear.
use std::{fs, io::ErrorKind, path::Path};

use base64::{engine::general_purpose::STANDARD, Engine};
use chacha20poly1305::{
    aead::{rand_core::RngCore, Aead, KeyInit, OsRng, Payload},
    XChaCha20Poly1305, XNonce,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{crypto_store, pax_auth, SavedCredentials};

const CONTEXT: &[u8] = b"com.carter.pax.session.v1";
const INVALID: &str =
    "Could not open the saved login. Its contents or encryption key may have changed.";

pub(super) type LoadKey = fn(&Path, bool) -> Result<crypto_store::Key, String>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Protected {
    version: u8,
    nonce: [u8; 24],
    ciphertext: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Record {
    Protected(Protected),
    Legacy(SavedCredentials),
}

fn cipher(path: &Path, create: bool, load: LoadKey) -> Result<XChaCha20Poly1305, String> {
    let key = load(path.parent().ok_or("Invalid saved login path.")?, create)?;
    Ok(XChaCha20Poly1305::new((&*key).into()))
}

// Older versions could exit between writing credentials.<uuid>.tmp in
// atomic_write and renaming it. Never restore an uncommitted session.
pub(super) fn discard_unfinished_writes(path: &Path) -> Result<(), String> {
    let error = "Could not clear an unfinished saved login.";
    let files = match fs::read_dir(path.parent().ok_or(error)?) {
        Ok(files) => files,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(error.into()),
    };
    for file in files {
        let file = file.map_err(|_| error)?;
        let name = file.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix("credentials."))
            .and_then(|s| s.strip_suffix(".tmp"))
            .and_then(|s| uuid::Uuid::try_parse(s).ok())
        else {
            continue;
        };
        if file.path() == path.with_extension(format!("{id}.tmp"))
            && file.file_type().map_err(|_| error)?.is_file()
        {
            fs::remove_file(file.path()).map_err(|_| error)?;
        }
    }
    Ok(())
}

pub(super) fn write_locked(
    path: &Path,
    creds: &SavedCredentials,
    load: LoadKey,
) -> Result<(), String> {
    write_record(path, creds, || cipher(path, true, load))
}

fn write_record(
    path: &Path,
    creds: &SavedCredentials,
    get_cipher: impl FnOnce() -> Result<XChaCha20Poly1305, String>,
) -> Result<(), String> {
    let error = "Could not protect the saved login.";
    let plain = Zeroizing::new(serde_json::to_vec(creds).map_err(|_| error)?);
    if creds.session.is_none() {
        return pax_auth::atomic_write(path, &plain);
    }
    let cipher = get_cipher()?;
    let mut nonce = [0; 24];
    OsRng.try_fill_bytes(&mut nonce).map_err(|_| error)?;
    let encrypted = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &plain,
                aad: CONTEXT,
            },
        )
        .map_err(|_| error)?;
    let protected = Protected {
        version: 1,
        nonce,
        ciphertext: STANDARD.encode(encrypted),
    };
    let bytes = serde_json::to_vec(&protected).map_err(|_| error)?;
    pax_auth::atomic_write(path, &bytes)
}

// Migration and refresh must hold the same lock through the atomic rename.
// Otherwise a concurrent read could restore an old token after rotation or logout.
pub(super) fn read_locked(path: &Path, load: LoadKey) -> Result<Option<SavedCredentials>, String> {
    read_and_update_locked(path, load, |_| false)
}

// Token rotation can use the same cipher that authenticated the file. Drop it
// before releasing the credentials lock, and always generate a new nonce.
pub(super) fn read_and_update_locked(
    path: &Path,
    load: LoadKey,
    update: impl FnOnce(&mut SavedCredentials) -> bool,
) -> Result<Option<SavedCredentials>, String> {
    let Some((mut creds, cipher)) = decode_file(path, load)? else {
        return Ok(None);
    };
    let changed = update(&mut creds);
    if let Some(cipher) = cipher {
        if changed {
            write_record(path, &creds, || Ok(cipher))?;
        }
    } else if creds.session.is_some() {
        write_locked(path, &creds, load)
            .map_err(|e| format!("The previous login is still stored in plain text. {e}"))?;
    }
    Ok(Some(creds))
}

// The opt-in voice smoke test must not modify the supplied credentials.
#[cfg(test)]
pub(crate) fn read_only(path: &Path) -> Result<Option<SavedCredentials>, String> {
    Ok(decode_file(path, crypto_store::session_key)?.map(|(creds, _)| creds))
}

fn decode_file(
    path: &Path,
    load: LoadKey,
) -> Result<Option<(SavedCredentials, Option<XChaCha20Poly1305>)>, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Could not read the saved login.".into()),
    };
    let record: Record = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    match record {
        Record::Protected(record) => {
            if record.version != 1 {
                return Err("Unsupported saved login version. Update Pax to continue.".into());
            }
            let ciphertext = STANDARD.decode(record.ciphertext).map_err(|_| INVALID)?;
            let cipher = cipher(path, false, load)?;
            let plain = cipher
                .decrypt(
                    XNonce::from_slice(&record.nonce),
                    Payload {
                        msg: &ciphertext,
                        aad: CONTEXT,
                    },
                )
                .map_err(|_| INVALID)?;
            serde_json::from_slice(&Zeroizing::new(plain))
                .map(|creds| Some((creds, Some(cipher))))
                .map_err(|_| INVALID.into())
        }
        Record::Legacy(creds) => Ok(Some((creds, None))),
    }
}
