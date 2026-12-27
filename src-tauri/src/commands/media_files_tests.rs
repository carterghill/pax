use std::io::Read;

use super::*;
use crate::commands::{
    auth::SavedSession,
    pax_auth::tests::{client, Server, TestDir, USER},
};
use matrix_sdk_crypto::AttachmentDecryptor;
use serde_json::json;

const UPLOAD: &str = "/_matrix/media/v3/upload";
const URI: &str = "mxc://example.org/attachment";
const ENCRYPTION: &str = "/_matrix/client/v3/rooms/!test:example.org/state/m.room.encryption/";

#[test]
fn chat_previews_and_originals_have_distinct_cache_entries() {
    for media in [
        json!({"url": URI}),
        json!({"file": {
            "url": URI, "v": "v2", "iv": "AAAAAAAAAAAAAAAAAAAAAA",
            "key": {"kty":"oct","key_ops":["encrypt","decrypt"],"alg":"A256CTR","k":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","ext":true},
            "hashes": {"sha256":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}
        }}),
    ] {
        let mut event = json!({"msgtype":"m.image", "body":"photo.jpg","info":{"w":3200,"h":2400}});
        event
            .as_object_mut()
            .unwrap()
            .extend(media.as_object().unwrap().clone());
        let display = super::super::message_display::extract_message_display(
            &serde_json::from_value(event).unwrap(),
        );
        assert_eq!(
            (display.image_width, display.image_height),
            (Some(3200), Some(2400))
        );
        let request: MediaRequestParameters =
            serde_json::from_value(display.image_media_request.unwrap()).unwrap();
        let mut preview = request.clone();
        let key = media_identity(&mut preview, Some(1088)).unwrap();
        assert_eq!(
            key,
            media_identity(&mut request.clone(), Some(1088)).unwrap()
        );
        assert_ne!(
            key,
            media_identity(&mut request.clone(), Some(576)).unwrap()
        );
        if media.get("file").is_some() {
            assert!(matches!(preview.source, MediaSource::Encrypted(_)));
            assert!(matches!(preview.format, MediaFormat::File));
        } else {
            let MediaFormat::Thumbnail(settings) = preview.format else {
                panic!()
            };
            assert_eq!(u64::from(settings.width), 1088);
            assert!(settings.animated);
        }
        let mut original = request;
        assert_ne!(key, media_identity(&mut original, None).unwrap());
        assert!(matches!(original.format, MediaFormat::File));
    }
}

async fn fixture(encrypted: bool) -> (Server, TestDir, Room) {
    let server = Server::start().await;
    let dir = TestDir::new();
    {
        let mut state = server.state.lock().unwrap();
        state.joined_test_room = true;
        if !encrypted {
            state.route_overrides.insert(
                ("GET".into(), "/_matrix/client/v3/sync".into()),
                (200, json!({
                    "next_batch": "s1",
                    "rooms": { "join": { "!test:example.org": {
                        "state": { "events": [{
                            "type": "m.room.member", "state_key": USER, "sender": USER,
                            "event_id": "$me", "origin_server_ts": 1, "content": {"membership": "join"}
                        }] }
                    } } }
                })),
            );
        }
        state.route_overrides.insert(
            ("POST".into(), UPLOAD.into()),
            (200, json!({"content_uri": URI})),
        );
    }
    let sdk = client(
        &server.home,
        &dir.0,
        SavedSession {
            user_id: USER.into(),
            device_id: "ONE".into(),
            access_token: "token".into(),
            refresh_token: None,
        },
    )
    .await;
    let room = resolve_room(&sdk, "!test:example.org").unwrap();
    (server, dir, room)
}

async fn upload(
    server: &Server,
    dir: &TestDir,
    room: &Room,
    mime: &str,
    bytes: &[u8],
) -> Result<RoomFileUpload, String> {
    let path = dir.0.join("staged");
    tokio::fs::write(&path, bytes).await.unwrap();
    let request = reqwest::Client::new()
        .post(format!("{}{UPLOAD}", server.home))
        .bearer_auth("token");
    let sent = Arc::new(AtomicU64::new(0));
    let result = upload_staged_attachment(
        room,
        request,
        tokio::fs::File::open(path).await.unwrap(),
        bytes.len() as u64,
        "private.pdf",
        mime,
        sent.clone(),
    )
    .await;
    if result.is_ok() {
        assert_eq!(sent.load(Ordering::Relaxed), bytes.len() as u64);
    }
    result
}

#[tokio::test]
async fn encrypted_uploads_hide_metadata_and_round_trip_through_matrix_events() {
    let (server, dir, room) = fixture(true).await;
    // Larger than the pipe, with a partial final chunk.
    let original = vec![0x5a; UPLOAD_CHUNK * 4 + 17];
    for (mime, msgtype) in [
        ("image/png", "m.image"),
        ("video/mp4", "m.video"),
        ("application/pdf", "m.file"),
        ("audio/wav", "m.audio"),
        ("application/octet-stream", "m.file"),
        ("", "m.file"),
    ] {
        let (uri, size, file) = upload(&server, &dir, &room, mime, &original).await.unwrap();
        let (target, content_type, ciphertext) =
            server.state.lock().unwrap().media_uploads.pop().unwrap();
        assert_eq!(target, UPLOAD, "filename leaked for {mime}");
        assert_eq!(content_type, "application/octet-stream");
        assert_eq!(size, original.len() as u64);
        assert_eq!(ciphertext.len(), original.len());
        assert!(ciphertext != original, "plaintext upload for {mime}");

        let source = AttachmentMode::for_room(&room)
            .await
            .unwrap()
            .media_source(&uri, file)
            .unwrap();
        let event = build_file_room_message(
            source,
            "private.pdf".into(),
            mime.parse().unwrap_or(mime::APPLICATION_OCTET_STREAM),
            UInt::try_from(size).ok(),
            Some("Caption".into()),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["msgtype"], msgtype);
        assert_eq!(json["file"]["url"], URI);
        assert_eq!(json["filename"], "private.pdf");
        assert!(json.get("url").is_none());
        let file: EncryptedFile = serde_json::from_value(json["file"].clone()).unwrap();
        assert!(AttachmentMode::Plain
            .media_source(URI, Some(file.clone()))
            .is_err());
        assert!(AttachmentMode::Encrypted
            .media_source("mxc://example.org/other", Some(file.clone()))
            .is_err());
        let mut plaintext = Vec::new();
        AttachmentDecryptor::new(&mut ciphertext.as_slice(), file.into())
            .unwrap()
            .read_to_end(&mut plaintext)
            .unwrap();
        assert!(plaintext == original, "decryption failed for {mime}");
    }
    assert!(AttachmentMode::Encrypted.media_source(URI, None).is_err());
}

#[tokio::test]
async fn plain_upload_requires_confirmed_absence_of_encryption() {
    let (server, dir, room) = fixture(false).await;
    let bytes = b"ordinary file";
    let (uri, _, file) = upload(&server, &dir, &room, "application/pdf", bytes)
        .await
        .unwrap();
    let (target, content_type, body) = server.state.lock().unwrap().media_uploads.pop().unwrap();
    assert_eq!(target, format!("{UPLOAD}?filename=private.pdf"));
    assert_eq!(content_type, "application/pdf");
    assert_eq!(body, bytes);
    assert!(matches!(
        AttachmentMode::for_room(&room)
            .await
            .unwrap()
            .media_source(&uri, file),
        Ok(MediaSource::Plain(_))
    ));

    // Cached room state is still plain. Block both an old draft and a new upload
    // if encryption was enabled since sync or we cannot check the current state.
    for response in [
        (200, json!({"algorithm":"m.megolm.v1.aes-sha2"})),
        (
            403,
            json!({"errcode":"M_FORBIDDEN","error":"Cannot read state"}),
        ),
    ] {
        server
            .state
            .lock()
            .unwrap()
            .route_overrides
            .insert(("GET".into(), ENCRYPTION.into()), response);
        assert!(AttachmentMode::for_room(&room).await.is_err());
        assert!(upload(&server, &dir, &room, "application/pdf", bytes)
            .await
            .is_err());
        assert!(server.state.lock().unwrap().media_uploads.is_empty());
    }
}

#[tokio::test]
async fn failed_encrypted_upload_does_not_retry_in_plaintext() {
    let (server, dir, room) = fixture(true).await;
    server.state.lock().unwrap().route_overrides.insert(
        ("POST".into(), UPLOAD.into()),
        (
            403,
            json!({"errcode":"M_FORBIDDEN","error":"Upload refused"}),
        ),
    );
    let original = b"private attachment";
    assert!(upload(&server, &dir, &room, "image/png", original)
        .await
        .is_err());
    let state = server.state.lock().unwrap();
    assert_eq!(state.media_uploads.len(), 1);
    let (target, mime, body) = &state.media_uploads[0];
    assert_eq!(target, UPLOAD);
    assert_eq!(mime, "application/octet-stream");
    assert_ne!(body.as_slice(), original);
}

#[tokio::test]
async fn empty_upload_in_an_encrypted_room_still_has_an_encrypted_descriptor() {
    let (server, dir, room) = fixture(true).await;
    let (_, size, file) = upload(&server, &dir, &room, "", &[]).await.unwrap();
    assert_eq!(size, 0);
    let sha256 = matrix_sdk::ruma::events::room::EncryptedFileHashAlgorithm::Sha256;
    assert!(file.unwrap().hashes.contains_key(&sha256));
    assert_eq!(server.state.lock().unwrap().media_uploads[0].0, UPLOAD);
}
