use std::io::{BufWriter, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt};
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncWriteExt};
use tokio::time::MissedTickBehavior;
use tokio_util::io::{ReaderStream, StreamReader, SyncIoBridge};

use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
use matrix_sdk::ruma::events::room::message::{FormattedBody, RoomMessageEventContent};
use matrix_sdk::ruma::events::room::{EncryptedFile, MediaSource};
use matrix_sdk::ruma::{OwnedUserId, UInt, UserId};
use matrix_sdk::{Client, Room};
use matrix_sdk_crypto::AttachmentEncryptor;
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE};
use reqwest::Version;
use tauri::{AppHandle, Emitter, State};

use crate::AppState;

use super::media_protocol::{
    get_matrix_media_bytes_with_timeout, matrix_file_response, MATRIX_IMAGE_FULL_FETCH_TIMEOUT,
    MATRIX_IMAGE_THUMB_FETCH_TIMEOUT,
};
use super::message_display::{mime_to_file_ext, MessageThreadTarget};
use super::messages::ComposerMentions;
use super::{fmt_error_chain, get_authed_client, get_client, resolve_room, sniff_media_mime};

/// Acquire a file for a mounted media consumer. The lease protects its path
/// until release_matrix_media runs; identical requests share one download.
#[tauri::command]
pub async fn get_matrix_image_path(
    state: State<'_, Arc<AppState>>,
    request: serde_json::Value,
    lease_id: String,
    preview_edge: Option<u32>,
) -> Result<String, String> {
    let mut params: MediaRequestParameters =
        serde_json::from_value(request).map_err(|e| format!("Invalid media request: {e}"))?;
    let edge = preview_edge.map(|size| size.clamp(64, 4096));
    let identity = media_identity(&mut params, edge)?;
    if let Some(edge) = edge {
        return state
            .attachments
            .acquire(&identity, &lease_id, async {
                use super::image_preview::{prepare, Target};
                let (bytes, ext) = fetch_preview(&state, &params).await?;
                prepare(bytes, ext, Target::LongestEdge(edge)).await
            })
            .await;
    }
    state
        .attachments
        .acquire_file(&identity, &lease_id, |file| async {
            let client = get_client(&state).await?;
            download_original(&state, &client, &params, file).await
        })
        .await
}

/// The viewer already owns an original for zoom and saving. Derive a
/// display copy from that exact attachment without fetching the MXC again.
#[tauri::command]
pub async fn get_viewer_image_preview(
    state: State<'_, Arc<AppState>>,
    source_path: PathBuf,
    pixels: u32,
    lease_id: String,
) -> Result<String, String> {
    acquire_viewer_preview(&state.attachments, source_path, pixels, &lease_id).await
}

async fn acquire_viewer_preview(
    cache: &Arc<crate::attachments::AttachmentCache>,
    source: PathBuf,
    pixels: u32,
    lease: &str,
) -> Result<String, String> {
    let _pin = cache
        .pin_path(&source)
        .await?
        .ok_or("Unknown viewer attachment")?;
    let edge = pixels.clamp(64, 4096);
    let id = uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_URL,
        source.as_os_str().as_encoded_bytes(),
    );
    cache
        .acquire(
            &format!("viewer:{edge}:{id}"),
            lease,
            super::image_preview::viewer_preview(source, edge),
        )
        .await
}

fn media_identity(
    params: &mut MediaRequestParameters,
    edge: Option<u32>,
) -> Result<String, String> {
    // The viewer (and its Save action) receives the same event as the row.
    // Only the row opts into a preview. Always fetch originals for the viewer.
    let Some(edge) = edge else {
        params.format = MediaFormat::File;
        return crate::attachments::request_key(params);
    };
    if matches!(params.source, MediaSource::Encrypted(_)) {
        // Encrypted media must be decrypted locally before resizing.
        params.format = MediaFormat::File;
    } else if let MediaFormat::Thumbnail(settings) = &mut params.format {
        // Keep the existing server size as a floor. Some servers choose the
        // closest preset and some silently return the full image.
        settings.width = settings.width.max(UInt::from(edge));
        settings.height = settings.height.max(UInt::from(edge));
        settings.animated = true;
    }
    Ok(format!(
        "preview-{edge}:{}",
        crate::attachments::request_key(params)?
    ))
}

#[tauri::command]
pub async fn release_matrix_media(
    state: State<'_, Arc<AppState>>,
    lease_id: String,
) -> Result<bool, String> {
    Ok(state.attachments.release(&lease_id).await)
}

async fn fetch_preview(
    state: &AppState,
    params: &MediaRequestParameters,
) -> Result<(Vec<u8>, &'static str), String> {
    let client = get_client(state).await?;
    if matches!(params.format, MediaFormat::Thumbnail(_)) {
        match get_matrix_media_bytes_with_timeout(
            &client,
            params,
            false,
            MATRIX_IMAGE_THUMB_FETCH_TIMEOUT,
        )
        .await
        {
            Ok(bytes) => {
                let ext = mime_to_file_ext(sniff_media_mime(&bytes));
                return Ok((bytes, ext));
            }
            Err(e) => log::warn!("Matrix thumbnail unavailable, trying original: {e}"),
        }
    }
    let original = MediaRequestParameters {
        source: params.source.clone(),
        format: MediaFormat::File,
    };
    // Resizing still needs the compressed image. Reuse an SDK fallback
    // buffer directly, or stream only the plaintext into a new one.
    match fetch_original(state, &client, &original).await? {
        Original::Stream(response) => stream_original(response, &original.source, Vec::new()).await,
        Original::Buffered(bytes, ext) => Ok((bytes, ext)),
    }
}

const DOWNLOAD_CHUNK: usize = 64 * 1024;

enum Original {
    Stream(reqwest::Response),
    Buffered(Vec<u8>, &'static str),
}

pub(super) async fn download_original(
    state: &AppState,
    client: &Client,
    params: &MediaRequestParameters,
    file: std::fs::File,
) -> Result<&'static str, String> {
    match fetch_original(state, client, params).await? {
        Original::Stream(response) => {
            let writer = BufWriter::with_capacity(DOWNLOAD_CHUNK, file);
            let (_, ext) = stream_original(response, &params.source, writer).await?;
            Ok(ext)
        }
        Original::Buffered(bytes, ext) => crate::file_cache::write_bytes(file, (bytes, ext)).await,
    }
}

async fn fetch_original(
    state: &AppState,
    client: &Client,
    params: &MediaRequestParameters,
) -> Result<Original, String> {
    let response =
        matrix_file_response(state, client, params, MATRIX_IMAGE_FULL_FETCH_TIMEOUT).await;
    match response {
        Ok(response) => Ok(Original::Stream(response)),
        Err(e) => {
            // Keep the SDK's endpoint negotiation and auth refresh for servers
            // the direct client cannot reach. Never retry a failed integrity check.
            log::warn!("Direct Matrix download unavailable, trying SDK: {e}");
            let bytes = get_matrix_media_bytes_with_timeout(
                client,
                params,
                false,
                MATRIX_IMAGE_FULL_FETCH_TIMEOUT,
            )
            .await?;
            let ext = mime_to_file_ext(sniff_media_mime(&bytes));
            Ok(Original::Buffered(bytes, ext))
        }
    }
}

async fn stream_original<W: Write + Send + 'static>(
    response: reqwest::Response,
    source: &MediaSource,
    output: W,
) -> Result<(W, &'static str), String> {
    let encryption = match source {
        MediaSource::Plain(_) => None,
        MediaSource::Encrypted(file) => Some(file.as_ref().clone().into()),
    };
    // Dropping the acquisition (including at sign-out) must wake a worker
    // waiting on a stalled network read. A detached result cannot be published.
    let (_cancel, cancelled) = tokio::sync::oneshot::channel::<()>();
    let chunks = response
        .bytes_stream()
        .map_err(std::io::Error::other)
        .take_until(cancelled);
    let mut input = SyncIoBridge::new(StreamReader::new(Box::pin(chunks)));
    tokio::task::spawn_blocking(move || {
        if let Some(info) = encryption {
            let reader = matrix_sdk_crypto::AttachmentDecryptor::new(&mut input, info)
                .map_err(|e| e.to_string())?;
            copy_media(reader, output)
        } else {
            copy_media(input, output)
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

fn copy_media<W: Write>(mut reader: impl Read, mut output: W) -> Result<(W, &'static str), String> {
    let mut buffer = vec![0; DOWNLOAD_CHUNK];
    let mut prefix = [0; 12];
    let mut filled = 0;
    // Read through EOF even when Content-Length is known. The Matrix SDK
    // verifies the encrypted attachment hash on that final read.
    loop {
        let n = reader
            .read(&mut buffer)
            .map_err(|e| format!("Attachment read failed: {e}"))?;
        if n == 0 {
            break;
        }
        let take = n.min(prefix.len() - filled);
        prefix[filled..filled + take].copy_from_slice(&buffer[..take]);
        filled += take;
        output.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
    }
    output.flush().map_err(|e| e.to_string())?;
    Ok((
        output,
        mime_to_file_ext(sniff_media_mime(&prefix[..filled])),
    ))
}

/// Explicit cache clearing retires active files and removes unused ones.
/// A viewer or an in-progress Downloads copy keeps its file until release.
#[tauri::command]
pub async fn clear_media_cache(state: State<'_, Arc<AppState>>) -> Result<u32, String> {
    Ok(state.attachments.clear_unused().await)
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomFileUploadProgressEvent {
    pub upload_id: String,
    pub room_id: String,
    pub sent: u64,
    pub total: u64,
}

fn build_file_room_message(
    source: MediaSource,
    file_name: String,
    content_type: mime::Mime,
    file_size: Option<UInt>,
    caption: Option<String>,
    formatted_body: Option<String>,
    blurhash: Option<String>,
    image_width: Option<u32>,
    image_height: Option<u32>,
    audio_duration_ms: Option<u64>,
    thread: Option<MessageThreadTarget>,
) -> RoomMessageEventContent {
    use matrix_sdk::ruma::events::room::message::MessageType;

    let body_text = caption
        .as_deref()
        .filter(|c| !c.is_empty())
        .map(|c| c.to_string())
        .unwrap_or_else(|| file_name.clone());
    let has_caption = caption.as_deref().map_or(false, |c| !c.is_empty());
    let formatted = formatted_body
        .map(FormattedBody::html)
        .filter(|_| has_caption);

    let content = if content_type.type_() == mime::IMAGE {
        use matrix_sdk::ruma::events::room::message::ImageMessageEventContent;
        use matrix_sdk::ruma::events::room::ImageInfo;

        let mut info = ImageInfo::new();
        info.mimetype = Some(content_type.to_string());
        info.size = file_size;
        info.blurhash = blurhash;
        info.width = image_width.and_then(|n| UInt::try_from(u64::from(n)).ok());
        info.height = image_height.and_then(|n| UInt::try_from(u64::from(n)).ok());

        let mut img = ImageMessageEventContent::new(body_text, source);
        img.info = Some(Box::new(info));
        if has_caption {
            img.filename = Some(file_name);
            img.formatted = formatted;
        }
        RoomMessageEventContent::new(MessageType::Image(img))
    } else if content_type.type_() == mime::VIDEO {
        use matrix_sdk::ruma::events::room::message::VideoMessageEventContent;

        let mut vid = VideoMessageEventContent::new(body_text, source);
        let mut info = vid.info.take().unwrap_or_default();
        info.mimetype = Some(content_type.to_string());
        info.size = file_size;
        vid.info = Some(info);
        if has_caption {
            vid.filename = Some(file_name);
            vid.formatted = formatted;
        }
        RoomMessageEventContent::new(MessageType::Video(vid))
    } else if content_type.type_() == mime::AUDIO {
        use matrix_sdk::ruma::events::room::message::AudioMessageEventContent;

        let mut aud = AudioMessageEventContent::new(body_text, source);
        let mut info = aud.info.take().unwrap_or_default();
        info.mimetype = Some(content_type.to_string());
        info.size = file_size;
        info.duration = audio_duration_ms.map(Duration::from_millis);
        aud.info = Some(info);
        if has_caption {
            aud.filename = Some(file_name);
            aud.formatted = formatted;
        }
        RoomMessageEventContent::new(MessageType::Audio(aud))
    } else {
        use matrix_sdk::ruma::events::room::message::FileMessageEventContent;

        let mut file_msg = FileMessageEventContent::new(body_text, source);
        let mut info = file_msg.info.take().unwrap_or_default();
        info.mimetype = Some(content_type.to_string());
        info.size = file_size;
        file_msg.info = Some(info);
        if has_caption {
            file_msg.filename = Some(file_name);
            file_msg.formatted = formatted;
        }
        RoomMessageEventContent::new(MessageType::File(file_msg))
    };
    match thread {
        Some(thread) => thread.apply(content),
        None => content,
    }
}

#[cfg(test)]
#[test]
fn rss_thread_attachment_keeps_its_media_and_thread_relationship() {
    let thread: MessageThreadTarget = serde_json::from_value(serde_json::json!({
        "rootEventId": "$article",
        "latestEventId": "$last"
    }))
    .unwrap();
    let content = build_file_room_message(
        MediaSource::Plain("mxc://example.org/photo".into()),
        "photo.png".into(),
        mime::IMAGE_PNG,
        Some(UInt::from(128u32)),
        Some("Attached photo".into()),
        None,
        None,
        Some(32),
        Some(24),
        None,
        Some(thread),
    );
    let json = serde_json::to_value(content).unwrap();
    assert_eq!(json["msgtype"], "m.image");
    assert_eq!(json["url"], "mxc://example.org/photo");
    assert_eq!(json["body"], "Attached photo");
    assert_eq!(json["m.relates_to"]["rel_type"], "m.thread");
    assert_eq!(json["m.relates_to"]["event_id"], "$article");
    assert_eq!(json["m.relates_to"]["m.in_reply_to"]["event_id"], "$last");
}

#[cfg(test)]
#[test]
fn audio_message_serializes_duration_caption_and_encrypted_source() {
    use matrix_sdk::ruma::events::room::{message::MessageType, MediaSource};

    let file = serde_json::from_value(serde_json::json!({
        "url": "mxc://example.org/recording",
        "key": { "kty": "oct", "key_ops": ["encrypt", "decrypt"], "alg": "A256CTR", "k": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", "ext": true },
        "iv": "AAAAAAAAAAAAAAAAAAAAAA",
        "hashes": { "sha256": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" },
        "v": "v2"
    }))
    .unwrap();
    let content = build_file_room_message(
        MediaSource::Encrypted(Box::new(file)),
        "Voice message.wav".into(),
        "audio/wav".parse().unwrap(),
        Some(UInt::from(288_044u32)),
        Some("Listen to this".into()),
        Some("Listen to <em>this</em>".into()),
        None,
        None,
        None,
        Some(3000),
        None,
    );
    assert!(matches!(
        &content.msgtype,
        MessageType::Audio(audio) if matches!(audio.source, MediaSource::Encrypted(_))
    ));
    let json = serde_json::to_value(&content).unwrap();
    assert_eq!(json["msgtype"], "m.audio");
    assert_eq!(json["body"], "Listen to this");
    assert_eq!(json["filename"], "Voice message.wav");
    assert_eq!(json["formatted_body"], "Listen to <em>this</em>");
    assert_eq!(
        json["info"],
        serde_json::json!({ "duration": 3000, "size": 288044, "mimetype": "audio/wav" })
    );
    assert_eq!(json["file"]["url"], "mxc://example.org/recording");
    assert!(json.get("url").is_none());

    let display = super::message_display::extract_message_display(&content);
    let request: MediaRequestParameters =
        serde_json::from_value(display.file_media_request.unwrap()).unwrap();
    assert!(matches!(request.source, MediaSource::Encrypted(_)));
    assert_eq!(display.body, "Listen to this");
}

fn validate_upload_id(upload_id: &str) -> Result<(), String> {
    if upload_id.is_empty() || upload_id.len() > 200 {
        return Err("Invalid upload id".to_string());
    }
    if !upload_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("Invalid upload id".to_string());
    }
    Ok(())
}

pub(crate) fn room_file_staging_path(upload_id: &str) -> PathBuf {
    super::temp_dir().join(format!("pax_upload_staging_{upload_id}.bin"))
}

/// Truncate / create the staging file for an upload (call before chunked appends).
#[tauri::command]
pub async fn room_file_staging_reset(upload_id: String) -> Result<(), String> {
    validate_upload_id(&upload_id)?;
    let path = room_file_staging_path(&upload_id);
    let mut f = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&path)
        .await
        .map_err(|e| format!("staging reset: {e}"))?;
    f.flush().await.map_err(|e| format!("staging reset: {e}"))?;
    Ok(())
}

/// Append one base64 chunk (from the webview) to the staging file — avoids multi‑GiB IPC payloads.
#[tauri::command]
pub async fn room_file_staging_append_b64(
    upload_id: String,
    chunk_b64: String,
) -> Result<(), String> {
    validate_upload_id(&upload_id)?;
    let chunk = data_encoding::BASE64
        .decode(chunk_b64.as_bytes())
        .map_err(|e| format!("chunk base64: {e}"))?;
    let path = room_file_staging_path(&upload_id);
    let mut f = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .await
        .map_err(|e| format!("staging append: {e}"))?;
    f.write_all(&chunk)
        .await
        .map_err(|e| format!("staging append: {e}"))?;
    Ok(())
}

#[tauri::command]
pub async fn room_file_staging_byte_len(upload_id: String) -> Result<u64, String> {
    validate_upload_id(&upload_id)?;
    let path = room_file_staging_path(&upload_id);
    match tokio::fs::metadata(&path).await {
        Ok(m) => Ok(m.len()),
        Err(_) => Ok(0),
    }
}

#[tauri::command]
pub async fn room_file_staging_remove(upload_id: String) -> Result<(), String> {
    validate_upload_id(&upload_id)?;
    let path = room_file_staging_path(&upload_id);
    let _ = tokio::fs::remove_file(&path).await;
    Ok(())
}

fn ruma_uint_to_u64(u: UInt) -> u64 {
    i128::from(u) as u64
}

fn format_upload_bytes(n: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let x = n as f64;
    if x >= GB {
        format!("{:.2} GiB", x / GB)
    } else if x >= MB {
        format!("{:.2} MiB", x / MB)
    } else if x >= KB {
        format!("{:.2} KiB", x / KB)
    } else {
        format!("{n} bytes")
    }
}

async fn matrix_reported_max_upload_bytes(client: &Client) -> Option<u64> {
    match client.load_or_fetch_max_upload_size().await {
        Ok(u) => Some(ruma_uint_to_u64(u)),
        Err(e) => {
            log::warn!(
                "Could not fetch Matrix media upload limit (m.upload.size): {}",
                fmt_error_chain(&e)
            );
            None
        }
    }
}

/// Bytes for a single media upload as reported by the homeserver (`m.upload.size` from
/// `GET /_matrix/client/v1/media/config`, with legacy fallback). `None` means the client could
/// not retrieve a limit (still logged in). Uses the Matrix SDK cache after the first fetch.
#[tauri::command]
pub async fn get_matrix_max_upload_bytes(
    state: State<'_, Arc<AppState>>,
) -> Result<Option<u64>, String> {
    let client = get_client(&state).await?;
    Ok(matrix_reported_max_upload_bytes(&client).await)
}

type RoomFileUpload = (String, u64, Option<EncryptedFile>);

#[cfg(test)]
#[path = "media_files_tests.rs"]
mod tests;

pub(super) enum AttachmentMode {
    Plain,
    Encrypted,
}

impl AttachmentMode {
    pub(super) async fn for_room(room: &Room) -> Result<Self, String> {
        if super::room_encryption::checked_encryption(room).await? {
            Ok(Self::Encrypted)
        } else {
            Ok(Self::Plain)
        }
    }

    pub(super) fn media_source(
        self,
        content_uri: &str,
        encrypted_file: Option<EncryptedFile>,
    ) -> Result<MediaSource, String> {
        match (self, encrypted_file) {
            (Self::Plain, None) => Ok(MediaSource::Plain(content_uri.into())),
            (Self::Encrypted, Some(file)) if file.url.as_str() == content_uri => {
                Ok(MediaSource::Encrypted(Box::new(file)))
            }
            // Never publish a key in a plaintext event, or a plain file in an encrypted room.
            _ => Err("Attachment encryption does not match this room. Reattach the file.".into()),
        }
    }
}

const UPLOAD_CHUNK: usize = 48 * 1024;

fn upload_body(reader: impl AsyncRead + Send + 'static, sent: Arc<AtomicU64>) -> reqwest::Body {
    let stream = ReaderStream::with_capacity(reader, UPLOAD_CHUNK).map_ok(move |b: Bytes| {
        sent.fetch_add(b.len() as u64, Ordering::Relaxed);
        b
    });
    reqwest::Body::wrap_stream(stream)
}

async fn upload_staged_attachment(
    room: &Room,
    request: reqwest::RequestBuilder,
    file: tokio::fs::File,
    total: u64,
    file_name: &str,
    mime_type: &str,
    sent: Arc<AtomicU64>,
) -> Result<RoomFileUpload, String> {
    let (request, body, encryption) = match AttachmentMode::for_room(room).await? {
        AttachmentMode::Encrypted => {
            // The SDK's upload_encrypted_file buffers the whole file. Stream its
            // Matrix v2 encryptor through a bounded pipe instead, including for videos.
            let mut file = file.into_std().await;
            let (writer, reader) = tokio::io::duplex(UPLOAD_CHUNK * 2);
            let task = tokio::task::spawn_blocking(move || {
                let mut encryptor = AttachmentEncryptor::new(&mut file);
                let mut output = SyncIoBridge::new(writer);
                let written = std::io::copy(&mut encryptor, &mut output)
                    .map_err(|e| format!("Failed to encrypt attachment: {e}"))?;
                if written != total {
                    return Err("Attachment size changed during encryption.".to_string());
                }
                Ok(encryptor.finish())
            });
            (
                request.header(CONTENT_TYPE, "application/octet-stream"),
                upload_body(reader, sent),
                Some(task),
            )
        }
        AttachmentMode::Plain => {
            let mime = mime_type.parse().unwrap_or(mime::APPLICATION_OCTET_STREAM);
            (
                request
                    .query(&[("filename", file_name)])
                    .header(CONTENT_TYPE, mime.as_ref()),
                upload_body(file, sent),
                None,
            )
        }
    };

    // Assume ≥64 KiB/s effective throughput so huge files get enough wall time; cap at 24h.
    let timeout_secs = if total == 0 {
        120
    } else {
        (total / (64 * 1024)).clamp(900, 86_400)
    };
    let resp = request
        .version(Version::HTTP_11)
        .timeout(Duration::from_secs(timeout_secs))
        .header(CONTENT_LENGTH, total)
        .body(body)
        .send()
        .await
        .map_err(|e| format!("Failed to upload file: {}", fmt_error_chain(&e)))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Upload failed ({}): {}", status, body));
    }

    #[derive(serde::Deserialize)]
    struct UploadResponse {
        content_uri: String,
    }

    let UploadResponse { content_uri } = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse upload response: {e}"))?;
    let encrypted_file = if let Some(task) = encryption {
        let info = task
            .await
            .map_err(|e| format!("Attachment encryption failed: {e}"))??;
        Some(EncryptedFile::new(
            content_uri.clone().into(),
            info.encryption_info,
            info.hashes,
        ))
    } else {
        None
    };
    Ok((content_uri, total, encrypted_file))
}

async fn upload_room_file_from_staging_path(
    app: &AppHandle,
    state: &Arc<AppState>,
    room_id: &str,
    upload_id: &str,
    file_name: &str,
    mime_type: &str,
    staging_path: &std::path::Path,
) -> Result<RoomFileUpload, String> {
    let ac = get_authed_client(state).await?;
    let room = resolve_room(&ac.client, room_id)?;
    let file = tokio::fs::File::open(staging_path)
        .await
        .map_err(|e| format!("staging open for upload: {e}"))?;
    let meta = file
        .metadata()
        .await
        .map_err(|e| format!("staging metadata: {e}"))?;
    let total = meta.len();

    if total > 0 {
        if let Some(max_b) = matrix_reported_max_upload_bytes(&ac.client).await {
            if total > max_b {
                return Err(format!(
                    "This file is {} but your homeserver only allows {} per upload (Matrix m.upload.size). \
                     Use a smaller file or ask the admin to raise the media upload limit.",
                    format_upload_bytes(total),
                    format_upload_bytes(max_b),
                ));
            }
        }
    }

    let emit_progress = |sent| {
        let _ = app.emit(
            "room-file-upload-progress",
            RoomFileUploadProgressEvent {
                upload_id: upload_id.to_owned(),
                room_id: room_id.to_owned(),
                sent,
                total,
            },
        );
    };
    let request = state
        .http_client
        .post(format!("{}/_matrix/media/v3/upload", ac.homeserver))
        .bearer_auth(&ac.access_token);
    let sent = Arc::new(AtomicU64::new(0));
    let mut upload = std::pin::pin!(upload_staged_attachment(
        &room,
        request,
        file,
        total,
        file_name,
        mime_type,
        sent.clone(),
    ));
    let mut interval = tokio::time::interval(Duration::from_millis(500));
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            result = &mut upload => {
                let uploaded = result?;
                emit_progress(total);
                return Ok(uploaded);
            }
            _ = interval.tick() => emit_progress(sent.load(Ordering::Relaxed)),
        }
    }
}

pub(super) async fn upload_room_file_staged_impl(
    app: &AppHandle,
    state: &Arc<AppState>,
    room_id: &str,
    upload_id: &str,
    file_name: &str,
    mime_type: &str,
) -> Result<RoomFileUpload, String> {
    validate_upload_id(upload_id)?;
    let path = room_file_staging_path(upload_id);
    if !path.exists() {
        return Err("Upload staging file missing (finish copying first)".to_string());
    }
    let r = upload_room_file_from_staging_path(
        app, state, room_id, upload_id, file_name, mime_type, &path,
    )
    .await;
    let _ = tokio::fs::remove_file(&path).await;
    r
}

async fn send_file_message_impl(
    state: &Arc<AppState>,
    room_id: &str,
    expected_dm_peer_user_id: Option<&UserId>,
    content_uri: &str,
    encrypted_file: Option<EncryptedFile>,
    file_name: &str,
    mime_type: &str,
    file_size_bytes: Option<u64>,
    caption: Option<&str>,
    formatted_body: Option<String>,
    mentions: Option<ComposerMentions>,
    blurhash: Option<&str>,
    image_width: Option<u32>,
    image_height: Option<u32>,
    audio_duration_ms: Option<u64>,
    thread: Option<MessageThreadTarget>,
) -> Result<String, String> {
    let client = get_client(state).await?;
    let room = resolve_room(&client, room_id)?;

    let content_type: mime::Mime = mime_type.parse().unwrap_or(mime::APPLICATION_OCTET_STREAM);
    let mentions = mentions.unwrap_or_default().into_matrix(&room).await;
    // Upload can finish while the attachment is still a draft. Recheck before sending.
    let source = AttachmentMode::for_room(&room)
        .await?
        .media_source(content_uri, encrypted_file)?;

    let file_size = file_size_bytes.and_then(|n| UInt::try_from(n).ok());

    let content = build_file_room_message(
        source,
        file_name.to_string(),
        content_type,
        file_size,
        caption.map(|s| s.to_string()),
        formatted_body,
        blurhash.map(|s| s.to_string()),
        image_width,
        image_height,
        audio_duration_ms,
        thread,
    )
    .add_mentions(mentions);

    super::direct_messages::ensure_recipient(&room, expected_dm_peer_user_id).await?;
    let response = room
        .send(content)
        .await
        .map_err(|e| format!("Failed to send file message: {}", fmt_error_chain(&e)))?;

    Ok(response.response.event_id.to_string())
}

/// Upload only (emits `room-file-upload-progress`). Reads bytes from the on-disk staging file
/// built with `room_file_staging_reset` + `room_file_staging_append_b64`.
#[tauri::command]
pub async fn upload_room_file(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    room_id: String,
    upload_id: String,
    file_name: String,
    mime_type: String,
) -> Result<RoomFileUpload, String> {
    upload_room_file_staged_impl(&app, &state, &room_id, &upload_id, &file_name, &mime_type).await
}

/// Send a previously uploaded MXC as an `m.room.message`. Returns the event id.
#[tauri::command]
pub async fn send_file_message(
    state: State<'_, Arc<AppState>>,
    room_id: String,
    expected_dm_peer_user_id: Option<OwnedUserId>,
    content_uri: String,
    encrypted_file: Option<EncryptedFile>,
    file_name: String,
    mime_type: String,
    file_size: Option<u64>,
    caption: Option<String>,
    formatted_body: Option<String>,
    mentions: Option<ComposerMentions>,
    blurhash: Option<String>,
    image_width: Option<u32>,
    image_height: Option<u32>,
    audio_duration_ms: Option<u64>,
    thread: Option<MessageThreadTarget>,
) -> Result<String, String> {
    send_file_message_impl(
        &state,
        &room_id,
        expected_dm_peer_user_id.as_deref(),
        &content_uri,
        encrypted_file,
        &file_name,
        &mime_type,
        file_size,
        caption.as_deref(),
        formatted_body,
        mentions,
        blurhash.as_deref(),
        image_width,
        image_height,
        audio_duration_ms,
        thread,
    )
    .await
}

/// Upload a file to the Matrix media repo and send it as an `m.room.message`.
///
/// `data` is full base64 (legacy / small payloads). Decodes to a staging file on disk, then
/// streams to Matrix — avoids holding the decoded file in RAM. Prefer chunked staging from the UI for large files.
#[tauri::command]
pub async fn upload_and_send_file(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    room_id: String,
    file_name: String,
    mime_type: String,
    data: String,
    caption: Option<String>,
) -> Result<(), String> {
    let upload_id = uuid::Uuid::new_v4().to_string();
    validate_upload_id(&upload_id)?;

    let uid = upload_id.clone();
    tokio::task::spawn_blocking(move || {
        let mut decoder = base64::read::DecoderReader::new(
            std::io::Cursor::new(data.as_bytes()),
            &base64::engine::general_purpose::STANDARD,
        );
        let path = room_file_staging_path(&uid);
        let mut out = std::fs::File::create(&path).map_err(|e| e.to_string())?;
        std::io::copy(&mut decoder, &mut out).map_err(|e| e.to_string())?;
        Ok::<(), String>(())
    })
    .await
    .map_err(|e| format!("staging join: {e}"))??;

    let (content_uri, byte_size, encrypted_file) =
        upload_room_file_staged_impl(&app, &state, &room_id, &upload_id, &file_name, &mime_type)
            .await?;

    let _ = send_file_message_impl(
        &state,
        &room_id,
        None,
        &content_uri,
        encrypted_file,
        &file_name,
        &mime_type,
        Some(byte_size),
        caption.as_deref(),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await?;

    Ok(())
}
