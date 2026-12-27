//! Matrix avatar policy over the shared file cache. Passive projections use
//! `cached`; visible avatar requests use `load`. No network work is started by
//! reading a message, room list, or voice participant snapshot.

use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use avatar_image::{
    codecs::{jpeg::JpegDecoder, png::PngDecoder},
    DynamicImage, ImageDecoder, ImageFormat,
};
use futures_util::future::BoxFuture;
use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
use matrix_sdk::ruma::events::room::MediaSource;
use matrix_sdk::ruma::MxcUri;
use matrix_sdk::Client;
use tokio::sync::{watch, Semaphore};

use crate::file_cache::FileCache;

// One shared display size covers the profile dialog as well as high-DPI sidebar icons.
const DISPLAY_SIZE: u32 = 256;
static RESIZE_SLOT: Semaphore = Semaphore::const_new(1);

pub(crate) fn display_key(mxc: &str) -> String {
    format!("avatar-{DISPLAY_SIZE}:{mxc}")
}

fn thumbnail(bytes: &[u8]) -> Option<Vec<u8>> {
    let input = Cursor::new(bytes);
    let mut decoder: Box<dyn ImageDecoder + '_> = match avatar_image::guess_format(bytes).ok()? {
        ImageFormat::Jpeg => Box::new(JpegDecoder::new(input).ok()?),
        ImageFormat::Png => {
            let png = PngDecoder::new(input).ok()?;
            if png.is_apng().ok()? {
                return None;
            }
            Box::new(png)
        }
        // Preserve animated GIF/WebP and any formats only the WebView supports.
        _ => return None,
    };
    let (w, h) = decoder.dimensions();
    let short = w.min(h);
    if short <= DISPLAY_SIZE || decoder.total_bytes() > 64 * 1024 * 1024 {
        return None;
    }
    // Preserve the aspect ratio so each view keeps its own crop.
    let long = (w.max(h) * DISPLAY_SIZE / short).min(1024);
    let orientation = decoder.orientation().ok()?;
    let mut preview = DynamicImage::from_decoder(decoder)
        .ok()?
        .thumbnail(long, long);
    preview.apply_orientation(orientation);
    let mut output = Cursor::new(Vec::new());
    preview.write_to(&mut output, ImageFormat::Png).ok()?;
    Some(output.into_inner())
}

pub struct AvatarService {
    files: Arc<FileCache>,
    downloads: Semaphore,
    session: watch::Sender<u64>,
}

pub(crate) enum AvatarCache {
    Resume,
    Clear,
}

/// Captured before profile/state lookup, preserving the session across awaits
/// that happen before the media download starts.
pub struct AvatarSession<'a> {
    service: &'a AvatarService,
    session: watch::Receiver<u64>,
}

impl AvatarSession<'_> {
    async fn run<T>(
        &self,
        work: impl std::future::Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        let mut session = self.session.clone();
        tokio::select! {
            biased;
            _ = session.changed() => Err("Avatar request cancelled".into()),
            result = work => result,
        }
    }

    pub async fn load(&self, client: &Client, mxc: &MxcUri) -> Result<String, String> {
        self.run(self.service.load(client, mxc)).await
    }
}

impl AvatarService {
    pub fn new(files: Arc<FileCache>) -> Self {
        Self {
            files,
            downloads: Semaphore::new(8),
            session: watch::channel(0).0,
        }
    }

    /// Cancel work from the previous client in either case. On a saved-session
    /// restore the sidebar already has paths into the hydrated disk cache.
    pub(crate) async fn reset(&self, cache: AvatarCache) {
        self.session.send_modify(|generation| *generation += 1);
        match cache {
            AvatarCache::Resume => self.files.invalidate_loads(),
            AvatarCache::Clear => self.files.clear().await,
        }
    }

    pub fn session(&self) -> AvatarSession<'_> {
        AvatarSession {
            service: self,
            session: self.session.subscribe(),
        }
    }

    pub async fn in_session<T>(
        &self,
        work: impl std::future::Future<Output = T>,
    ) -> Result<T, String> {
        self.session().run(async { Ok(work.await) }).await
    }

    pub async fn cached(&self, mxc: Option<&MxcUri>) -> Option<String> {
        let key = mxc?.as_str();
        match self.files.get_file(&display_key(key)).await {
            Some(path) => Some(path),
            None => self.files.get_file(key).await,
        }
    }

    pub fn load<'a>(
        &'a self,
        client: &'a Client,
        mxc: &'a MxcUri,
    ) -> BoxFuture<'a, Result<String, String>> {
        // Keep the Matrix media future out of the command's inline storage.
        // Android's WebView dispatches commands on a small JNI thread stack.
        Box::pin(async move {
            self.fetch(mxc, async {
                let request = MediaRequestParameters {
                    source: MediaSource::Plain(mxc.to_owned()),
                    format: MediaFormat::File,
                };
                client.media().get_media_content(&request, true).await
            })
            .await
        })
    }

    async fn fetch(
        &self,
        mxc: &MxcUri,
        bytes: impl std::future::Future<Output = Result<Vec<u8>, matrix_sdk::Error>>,
    ) -> Result<String, String> {
        self.session()
            .run(self.files.get_or_load(&display_key(mxc.as_str()), async {
                let _permit = self.downloads.acquire().await.map_err(|e| e.to_string())?;
                // Upgrade old file-cache entries on demand, including offline.
                let existing = match self.files.get_file(mxc.as_str()).await {
                    Some(path) => tokio::fs::read(path).await.ok(),
                    None => None,
                };
                let bytes = match existing {
                    Some(bytes) => bytes,
                    None => tokio::time::timeout(Duration::from_secs(10), bytes)
                        .await
                        .map_err(|_| "Avatar download timed out".to_string())?
                        .map_err(|e| e.to_string())?,
                };
                let slot = RESIZE_SLOT.acquire().await.map_err(|e| e.to_string())?;
                tokio::task::spawn_blocking(move || {
                    let _slot = slot;
                    if let Some(preview) = thumbnail(&bytes) {
                        return (preview, "png");
                    }
                    let ext = match crate::commands::sniff_image_mime(&bytes) {
                        "image/jpeg" => "jpg",
                        "image/gif" => "gif",
                        "image/webp" => "webp",
                        _ => "png",
                    };
                    (bytes, ext)
                })
                .await
                .map_err(|e| e.to_string())
            }))
            .await
    }

    /// Includes profile lookup in the session lifetime, so a late profile
    /// response cannot start a download after logout.
    pub async fn user_avatar(
        &self,
        client: &Client,
        user_id: &str,
    ) -> Result<Option<String>, String> {
        self.session().run(self.resolve_user(client, user_id)).await
    }

    async fn resolve_user(&self, client: &Client, user_id: &str) -> Result<Option<String>, String> {
        use matrix_sdk::ruma::api::client::profile::{get_profile::v3::Request, AvatarUrl};
        let uid = matrix_sdk::ruma::UserId::parse(user_id).map_err(|e| e.to_string())?;
        // Profile edits may reach this device before their room-state echoes.
        if client.user_id() != Some(&*uid) {
            for room in client.joined_rooms() {
                if let Some(member) = room
                    .get_member_no_sync(&uid)
                    .await
                    .map_err(|e| e.to_string())?
                {
                    if let Some(mxc) = member.avatar_url() {
                        return self.load(client, mxc).await.map(Some);
                    }
                }
            }
        }
        // An absent local reference may be incomplete room state. Only a
        // successful profile response confirms that the user has no avatar.
        let profile = tokio::time::timeout(Duration::from_secs(5), client.send(Request::new(uid)))
            .await
            .map_err(|_| "Avatar profile lookup timed out".to_string())?
            .map_err(|e| e.to_string())?;
        match profile
            .get_static::<AvatarUrl>()
            .map_err(|e| e.to_string())?
        {
            Some(mxc) => self.load(client, &mxc).await.map(Some),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn large_static_images_keep_their_aspect_ratio_and_small_images_pass_through() {
        for format in [ImageFormat::Png, ImageFormat::Jpeg] {
            let mut input = Cursor::new(Vec::new());
            DynamicImage::new_rgb8(800, 400)
                .write_to(&mut input, format)
                .unwrap();
            let output = thumbnail(input.get_ref()).unwrap();
            let decoded = avatar_image::load_from_memory(&output).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (512, 256));
            assert!(thumbnail(&output).is_none());
        }
        assert!(thumbnail(b"GIF89a").is_none());
        assert!(thumbnail(b"broken").is_none());
    }

    #[tokio::test]
    async fn restoring_a_session_keeps_sidebar_paths_and_never_downloads_cached_icons() {
        let dir = crate::file_cache::tests::TestDir::new();
        let mxc = "mxc://server/space";
        let key = display_key(mxc);
        let filename = FileCache::filename_for_key(&key, "png");
        let path = dir.0.join(&filename);
        let legacy = "mxc://server/legacy";
        let old_filename = FileCache::filename_for_key(legacy, "png");
        let mut png = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(32, 32)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        std::fs::write(&path, png.get_ref()).unwrap();
        std::fs::write(dir.0.join(&old_filename), png.get_ref()).unwrap();
        std::fs::write(
            dir.0.join("index.json"),
            serde_json::to_vec(&serde_json::json!({ (key): filename, (legacy): old_filename }))
                .unwrap(),
        )
        .unwrap();

        let files = Arc::new(FileCache::new());
        files.clone().init_with_dir(dir.0.clone()).await.unwrap();
        let service = AvatarService::new(files);
        let previous = service.session();
        service.reset(AvatarCache::Resume).await;
        assert!(previous.run(async { Ok(()) }).await.is_err());
        assert_eq!(
            service.cached(Some(mxc.into())).await.as_deref(),
            path.to_str()
        );
        let offline = || async { panic!("cached icon requested from Matrix") };
        let icon = service.fetch(mxc.into(), offline()).await.unwrap();
        assert_eq!(std::path::Path::new(&icon), path);
        assert_eq!(std::fs::read(&icon).unwrap(), *png.get_ref());
        let upgraded = service.fetch(legacy.into(), offline()).await.unwrap();
        assert_eq!(std::fs::read(&upgraded).unwrap(), *png.get_ref());

        service.reset(AvatarCache::Clear).await;
        assert!(service.cached(Some(mxc.into())).await.is_none());
        assert!(!path.exists());
        assert!(!std::path::Path::new(&upgraded).exists());
    }

    #[tokio::test]
    async fn a_late_profile_cannot_start_loading_in_a_replacement_session() {
        let service = AvatarService::new(Arc::new(FileCache::new()));
        let request = service.session();
        service.reset(AvatarCache::Clear).await;
        let called = AtomicUsize::new(0);
        assert!(request
            .run(async {
                called.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await
            .is_err());
        assert_eq!(called.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn reset_cancels_downloads_and_passive_lookup_never_waits_for_them() {
        let files = Arc::new(FileCache::new());
        let service = Arc::new(AvatarService::new(files.clone()));
        let (started, ready) = tokio::sync::oneshot::channel();
        let background = service.clone();
        let download = tokio::spawn(async move {
            background
                .fetch("mxc://server/pending".into(), async {
                    started.send(()).unwrap();
                    std::future::pending().await
                })
                .await
        });
        ready.await.unwrap();
        assert!(service
            .cached(Some("mxc://server/pending".into()))
            .await
            .is_none());
        service.reset(AvatarCache::Resume).await;
        assert!(tokio::time::timeout(Duration::from_secs(1), download)
            .await
            .unwrap()
            .unwrap()
            .is_err());
        assert!(files.snapshot().await.is_empty());
    }

    #[tokio::test]
    async fn downloads_are_limited_across_distinct_avatars() {
        let dir = crate::file_cache::tests::TestDir::new();
        let files = Arc::new(FileCache::new());
        files.clone().init_with_dir(dir.0.clone()).await.unwrap();
        let service = Arc::new(AvatarService::new(files));
        let active = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let mut jobs = Vec::new();
        for id in 0..16 {
            let service = service.clone();
            let active = active.clone();
            let maximum = maximum.clone();
            let started = started.clone();
            let gate = gate.clone();
            jobs.push(tokio::spawn(async move {
                let uri = format!("mxc://server/{id}");
                service
                    .fetch(uri.as_str().into(), async {
                        let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                        maximum.fetch_max(count, Ordering::SeqCst);
                        started.fetch_add(1, Ordering::SeqCst);
                        gate.acquire().await.unwrap().forget();
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(vec![1])
                    })
                    .await
            }));
        }
        tokio::time::timeout(Duration::from_secs(1), async {
            while started.load(Ordering::SeqCst) < 8 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(started.load(Ordering::SeqCst), 8);
        gate.add_permits(16);
        for job in jobs {
            job.await.unwrap().unwrap();
        }
        assert_eq!(maximum.load(Ordering::SeqCst), 8);
    }
}
