use matrix_sdk::{
    authentication::{matrix::MatrixSession, SessionTokens},
    config::StoreConfig,
    ruma::{api::MatrixVersion, user_id},
    Client, SessionMeta,
};
use rusqlite::{Connection, OpenFlags};
use zeroize::Zeroizing;

use super::*;
use crate::commands::pax_auth::tests::TestDir;

fn key(_: &Path, _: bool) -> Result<vault::Key, String> {
    Ok(Zeroizing::new([42; 32]))
}

fn wrong_key(_: &Path, _: bool) -> Result<vault::Key, String> {
    Ok(Zeroizing::new([7; 32]))
}

fn directory() -> TestDir {
    let directory =
        TestDir(std::env::temp_dir().join(format!("pax-crypto-{}", uuid::Uuid::new_v4())));
    fs::create_dir(&directory.0).unwrap();
    directory
}

async fn device(store: SqliteCryptoStore) -> Client {
    let client = crate::commands::auth::client_builder()
        .unwrap()
        .homeserver_url("http://127.0.0.1:9")
        .server_versions([MatrixVersion::V1_11])
        .store_config(
            StoreConfig::new(CrossProcessLockConfig::multi_process("main")).crypto_store(store),
        )
        .build()
        .await
        .unwrap();
    client
        .restore_session(MatrixSession {
            meta: SessionMeta {
                user_id: user_id!("@alice:example.org").to_owned(),
                device_id: "PAXDEVICE".into(),
            },
            tokens: SessionTokens {
                access_token: "local-test".into(),
                refresh_token: None,
            },
        })
        .await
        .unwrap();
    client
}

fn raw_account(path: &Path) -> Vec<u8> {
    let store = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    store
        .query_row("SELECT value FROM kv WHERE key = 'account'", [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[tokio::test]
async fn preserves_the_device_and_room_keys_and_reopens_the_encrypted_store_offline() {
    let dir = directory();
    let root = session_path(&dir.0, "old-session").unwrap();
    let legacy = root.join(DATABASE);
    let fixture = dir.0.join("room-keys.txt");
    fs::write(
        &fixture,
        include_bytes!("../commands/fixtures/test-room-key-export.txt"),
    )
    .unwrap();
    let original = device(SqliteCryptoStore::open(&root, None).await.unwrap()).await;
    let signing_key = original.encryption().ed25519_key().await.unwrap();
    assert_eq!(
        original
            .encryption()
            .import_room_keys(fixture.clone(), "1234")
            .await
            .unwrap()
            .imported_count,
        1
    );
    let old_record = raw_account(&legacy);
    drop(original);

    // Recreate the 0.16.1 layout in this disposable database. The SDK must
    // upgrade it before Pax can copy the account and room keys to protected storage.
    Connection::open(&legacy)
        .unwrap()
        .execute_batch(
            "DROP TABLE room_key_backups_fully_downloaded;
             DROP TABLE rooms_pending_key_bundle;
             DROP TABLE secrets_inbox;
             CREATE TABLE secrets (secret_name BLOB NOT NULL, data BLOB NOT NULL);
             DROP INDEX key_request_info_idx;
             ALTER TABLE key_requests DROP COLUMN info;
             UPDATE kv SET value = X'0D' WHERE key = 'version';",
        )
        .unwrap();

    let during_conversion = open_crypto_with(&dir.0, &root, OpenMode::DeferMigration, wrong_key)
        .await
        .unwrap();
    let during_conversion = device(during_conversion).await;
    assert_eq!(
        during_conversion
            .encryption()
            .ed25519_key()
            .await
            .as_deref(),
        Some(signing_key.as_str())
    );
    assert!(legacy.exists());
    assert!(!root.join(PROTECTED).exists());
    drop(during_conversion);

    drop(
        open_crypto_with(&dir.0, &root, OpenMode::Migrate, key)
            .await
            .unwrap(),
    );
    assert!(!legacy.exists());
    assert!(!root.join(STAGING).exists());
    assert_ne!(
        raw_account(&root.join(PROTECTED).join(DATABASE)),
        old_record
    );
    assert!(
        open_crypto_with(&dir.0, &root, OpenMode::Existing, wrong_key)
            .await
            .is_err()
    );

    // Background readers and subsequent foreground opens use the same store.
    let reopened = device(
        open_crypto_with(&dir.0, &root, OpenMode::Existing, key)
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        reopened.encryption().ed25519_key().await.as_deref(),
        Some(signing_key.as_str())
    );
    let duplicate = reopened
        .encryption()
        .import_room_keys(fixture, "1234")
        .await
        .unwrap();
    assert_eq!(duplicate.total_count, 1);
    assert_eq!(duplicate.imported_count, 0);
}

#[tokio::test]
async fn migration_preserves_secret_and_room_lookups_added_since_schema_13() {
    use matrix_sdk::ruma::{
        events::secret::request::SecretName, room_id, MilliSecondsSinceUnixEpoch, TransactionId,
    };
    use matrix_sdk_crypto::store::{
        types::{Changes, RoomPendingKeyBundleDetails, SecretsInboxItem},
        CryptoStore, GossipRequest,
    };

    let dir = directory();
    let root = dir.0.join("legacy");
    let room = room_id!("!keys:example.org");
    let inviter = user_id!("@bob:example.org");
    let timestamp = MilliSecondsSinceUnixEpoch::now();
    let request = GossipRequest {
        request_recipient: user_id!("@alice:example.org").to_owned(),
        request_id: TransactionId::new(),
        info: SecretName::RecoveryKey.into(),
        sent_out: true,
    };
    let mut changes = Changes::default();
    changes.key_requests.push(request.clone());
    changes.secrets.push(SecretsInboxItem {
        secret_name: SecretName::RecoveryKey,
        secret: Zeroizing::new("test-only-secret".to_owned()),
    });
    changes
        .room_key_backups_fully_downloaded
        .insert(room.to_owned());
    changes.rooms_pending_key_bundle.insert(
        room.to_owned(),
        Some(RoomPendingKeyBundleDetails {
            room_id: room.to_owned(),
            invite_accepted_at: timestamp,
            inviter: inviter.to_owned(),
        }),
    );
    let store = SqliteCryptoStore::open(&root, None).await.unwrap();
    store.save_changes(changes).await.unwrap();
    drop(store);

    // Query the published store via the SDK. A wrong table hash domain can
    // pass byte-for-byte copy verification but make records undiscoverable.
    let store = open_crypto_with(&dir.0, &root, OpenMode::Migrate, key)
        .await
        .unwrap();
    let restored = store
        .get_secret_request_by_info(&request.info)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restored.request_id, request.request_id);
    assert!(restored.sent_out);
    let secrets = store
        .get_secrets_from_inbox(&SecretName::RecoveryKey)
        .await
        .unwrap();
    assert_eq!(secrets.len(), 1);
    assert_eq!(secrets[0].as_str(), "test-only-secret");
    assert!(store.has_downloaded_all_room_keys(room).await.unwrap());
    let details = store
        .get_pending_key_bundle_details_for_room(room)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(details.inviter, inviter);
    assert_eq!(details.invite_accepted_at, timestamp);
}

#[tokio::test]
async fn unsupported_schema_leaves_the_source_readable_and_can_be_retried() {
    let dir = directory();
    let root = dir.0.join("old-session");
    let original = device(SqliteCryptoStore::open(&root, None).await.unwrap()).await;
    let original_key = original.encryption().ed25519_key().await.unwrap();
    drop(original);
    let db = Connection::open(root.join(DATABASE)).unwrap();
    db.execute_batch("CREATE TABLE future_sdk_table (key BLOB)")
        .unwrap();

    assert!(open_crypto_with(&dir.0, &root, OpenMode::Migrate, key)
        .await
        .is_err());
    assert!(root.join(DATABASE).exists());
    assert!(!root.join(PROTECTED).exists());
    db.execute_batch("DROP TABLE future_sdk_table").unwrap();
    drop(db);

    let migrated = device(
        open_crypto_with(&dir.0, &root, OpenMode::Migrate, key)
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        migrated.encryption().ed25519_key().await.as_deref(),
        Some(original_key.as_str())
    );
    assert!(!root.join(DATABASE).exists());
}

#[tokio::test]
async fn conversion_on_a_fresh_install_creates_an_encrypted_store() {
    let dir = directory();
    let root = dir.0.join("new-session");
    drop(
        open_crypto_with(&dir.0, &root, OpenMode::DeferMigration, key)
            .await
            .unwrap(),
    );
    assert!(!root.join(DATABASE).exists());
    assert!(root.join(PROTECTED).join(DATABASE).exists());
}

#[cfg(windows)]
#[tokio::test]
async fn publishing_waits_for_windows_to_release_sqlite_files() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = directory();
    let staging = dir.0.join(STAGING);
    let protected = dir.0.join(PROTECTED);
    fs::create_dir(&staging).unwrap();
    fs::write(staging.join(DATABASE), b"encrypted store").unwrap();
    let handle = File::options()
        .read(true)
        .share_mode(0)
        .open(staging.join(DATABASE))
        .unwrap();
    // Reproduce Windows refusing publication while a SQLite file is open.
    assert_eq!(
        fs::rename(&staging, &protected).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    let release = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        drop(handle);
    });

    retry_store_file_operation(|| fs::rename(&staging, &protected))
        .await
        .unwrap();
    release.await.unwrap();
    assert!(!staging.exists());
    assert_eq!(
        fs::read(protected.join(DATABASE)).unwrap(),
        b"encrypted store"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn migration_retries_cleanup_of_locked_staging_files() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = directory();
    let root = dir.0.join("new-session");
    let staging = root.join(STAGING);
    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join(DATABASE), b"unfinished migration").unwrap();
    let handle = File::options()
        .read(true)
        .share_mode(0)
        .open(staging.join(DATABASE))
        .unwrap();
    let release = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        drop(handle);
    });

    drop(
        open_crypto_with(&dir.0, &root, OpenMode::Migrate, key)
            .await
            .unwrap(),
    );
    release.await.unwrap();
    assert!(!staging.exists());
    assert!(!root.join(DATABASE).exists());
    assert!(root.join(PROTECTED).join(DATABASE).exists());
    drop(
        open_crypto_with(&dir.0, &root, OpenMode::Existing, key)
            .await
            .unwrap(),
    );
}
