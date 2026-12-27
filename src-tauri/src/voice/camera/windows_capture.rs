//! The WinRT reader lives on one MTA thread. It samples the latest NV12
//! frame, never a queue of older frames, and feeds the same WebRTC source
//! for Matrix calls and LiveKit rooms.
use super::{
    CameraCapture, I420Buffer, NativeVideoSource, VideoFrame, VideoResolution, VideoRotation,
};
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    sync::{mpsc, LazyLock},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter};
use windows::{
    core::{AgileReference, Interface, Result},
    Graphics::Imaging::{BitmapBufferAccessMode, BitmapPixelFormat, BitmapSize, SoftwareBitmap},
    Media::{
        Capture::{
            Frames::{MediaFrameReader, MediaFrameReaderStartStatus, MediaFrameSourceKind},
            MediaCapture, MediaCaptureInitializationSettings, MediaCaptureMemoryPreference,
            MediaCaptureSharingMode, MediaStreamType, StreamingCaptureMode,
        },
        MediaProperties::MediaEncodingSubtypes,
    },
    Win32::System::WinRT::{
        IMemoryBufferByteAccess, RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED,
    },
};

const PERIOD: Duration = Duration::from_nanos(1_000_000_000 / 15);
const STALL: Duration = Duration::from_secs(2);

// One unread buffer per active camera. Only the local WebView command can
// retrieve it, and no preview bytes are serialized when the tile is hidden.
struct Slot {
    stop: mpsc::Sender<()>,
    latest: Option<I420Buffer>,
}

static DEVICES: LazyLock<Mutex<HashMap<String, Slot>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) fn preview(id: &str) -> Vec<u8> {
    let frame = DEVICES.lock().get_mut(id).and_then(|s| s.latest.take());
    frame
        .as_ref()
        .map(crate::video_recv::pack_frame)
        .unwrap_or_default()
}

pub(super) struct Device {
    id: String,
}

// Turning the camera off must not wait for the remote peer to answer.
pub(super) fn cancel(id: &str) {
    if let Some(slot) = DEVICES.lock().get_mut(id) {
        slot.latest = None;
        let _ = slot.stop.send(());
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        DEVICES.lock().remove(&self.id);
    }
}

pub(super) async fn open(app: AppHandle, id: String) -> Option<CameraCapture> {
    let (stop, stopped) = mpsc::channel();
    {
        let mut devices = DEVICES.lock();
        if devices.contains_key(&id) {
            return None;
        }
        devices.insert(id.clone(), Slot { stop, latest: None });
    }
    let device = Device { id: id.clone() };
    let (ready, first) = tokio::sync::oneshot::channel();
    let key = id.clone();
    std::thread::Builder::new()
        .name("pax-camera".into())
        .spawn(move || {
            // SAFETY: this thread owns its apartment and drops all WinRT objects
            // before uninitializing it.
            if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_err() {
                return;
            }
            if let Err(error) = run(&app, &key, ready, stopped) {
                log::debug!("Native camera unavailable: {error}");
            }
            unsafe { RoUninitialize() };
        })
        .ok()?;
    let (source, width, height) = tokio::time::timeout(Duration::from_secs(6), first)
        .await
        .ok()?
        .ok()?;
    Some(CameraCapture {
        id,
        width,
        height,
        source,
        _device: Some(device),
    })
}

struct Reader {
    capture: MediaCapture,
    frames: MediaFrameReader,
}

impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.frames.Close();
        let _ = self.capture.Close();
    }
}

fn dimensions(width: u32, height: u32) -> (u32, u32) {
    let longest = width.max(height).max(640);
    let scale = |n: u32| ((n as u64 * 640 / longest as u64) as u32 & !1).max(2);
    (scale(width), scale(height))
}

fn run(
    app: &AppHandle,
    id: &str,
    ready: tokio::sync::oneshot::Sender<(NativeVideoSource, u32, u32)>,
    stopped: mpsc::Receiver<()>,
) -> Result<()> {
    // The initial camera consent operation belongs to the UI's STA. Pass
    // an agile reference across apartments and wait only on this worker.
    let (send, receive) = mpsc::channel();
    let key = id.to_owned();
    if app
        .run_on_main_thread(move || {
            if !DEVICES.lock().contains_key(&key) {
                return;
            }
            let initialize = || -> Result<_> {
                let capture = MediaCapture::new()?;
                let settings = MediaCaptureInitializationSettings::new()?;
                settings.SetStreamingCaptureMode(StreamingCaptureMode::Video)?;
                settings.SetMemoryPreference(MediaCaptureMemoryPreference::Cpu)?;
                settings.SetSharingMode(MediaCaptureSharingMode::SharedReadOnly)?;
                let action = capture.InitializeWithSettingsAsync(&settings)?;
                Ok((AgileReference::new(&capture)?, action))
            };
            let _ = send.send(initialize());
        })
        .is_err()
    {
        return Ok(());
    }
    let Ok(init) = receive.recv_timeout(Duration::from_secs(5)) else {
        return Ok(());
    };
    let (reference, action) = init?;
    action.join()?;
    let capture = reference.resolve()?;
    if ready.is_closed() || !matches!(stopped.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        return Ok(());
    }
    let sources = capture.FrameSources()?;
    let source = sources
        .into_iter()
        .filter_map(|pair| pair.Value().ok())
        .find(|s| {
            s.Info().is_ok_and(|info| {
                info.SourceKind().ok() == Some(MediaFrameSourceKind::Color)
                    && matches!(
                        info.MediaStreamType(),
                        Ok(MediaStreamType::VideoPreview | MediaStreamType::VideoRecord)
                    )
            })
        });
    let Some(source) = source else { return Ok(()) };
    let format = source.CurrentFormat()?.VideoFormat()?;
    let (width, height) = dimensions(format.Width()?, format.Height()?);
    let frames = capture
        .CreateFrameReaderWithSubtypeAndSizeAsync(
            &source,
            &MediaEncodingSubtypes::Nv12()?,
            BitmapSize {
                Width: width,
                Height: height,
            },
        )?
        .join()?;
    let reader = Reader { capture, frames };
    if reader.frames.StartAsync()?.join()? != MediaFrameReaderStartStatus::Success {
        return Ok(());
    }
    let video = NativeVideoSource::new(VideoResolution { width, height }, false);
    let mut ready = Some(ready);
    let mut last = Instant::now();
    loop {
        if !matches!(stopped.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            break;
        }
        let start = Instant::now();
        if let Ok(frame) = reader.frames.TryAcquireLatestFrame() {
            let buffer = frame
                .VideoMediaFrame()
                .and_then(|v| v.SoftwareBitmap())
                .ok()
                .and_then(|bitmap| convert(&bitmap, width, height));
            let _ = frame.Close();
            if let Some(buffer) = buffer {
                let frame = VideoFrame {
                    rotation: VideoRotation::VideoRotation0,
                    timestamp_us: 0,
                    buffer,
                };
                video.capture_frame(&frame);
                if let Some(slot) = DEVICES.lock().get_mut(id) {
                    slot.latest = Some(frame.buffer);
                }
                if let Some(tx) = ready.take() {
                    if tx.send((video.clone(), width, height)).is_err() {
                        break;
                    }
                }
                last = start;
            }
        }
        if last.elapsed() > STALL {
            if ready.is_none() {
                if let Some(slot) = DEVICES.lock().get_mut(id) {
                    slot.latest = None;
                }
                let _ = app.emit("native-camera-lost", (id, width, height));
            }
            break;
        }
        if !matches!(
            stopped.recv_timeout(PERIOD.saturating_sub(start.elapsed())),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            break;
        }
    }
    Ok(())
}

fn convert(bitmap: &SoftwareBitmap, width: u32, height: u32) -> Option<I420Buffer> {
    if bitmap.BitmapPixelFormat().ok()? != BitmapPixelFormat::Nv12
        || bitmap.PixelWidth().ok()? != width as i32
        || bitmap.PixelHeight().ok()? != height as i32
    {
        return None;
    }
    let lock = bitmap.LockBuffer(BitmapBufferAccessMode::Read).ok()?;
    let y = lock.GetPlaneDescription(0).ok()?;
    let uv = lock.GetPlaneDescription(1).ok()?;
    let reference = lock.CreateReference().ok()?;
    let access: IMemoryBufferByteAccess = reference.cast().ok()?;
    let (mut ptr, mut capacity) = (std::ptr::null_mut(), 0);
    // SAFETY: the read lock and memory reference outlive the conversion.
    // Nothing from the bitmap is retained by the owned I420 result.
    unsafe { access.GetBuffer(&mut ptr, &mut capacity) }.ok()?;
    if ptr.is_null() || capacity as usize > isize::MAX as usize {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, capacity as usize) };
    nv12(
        bytes,
        width,
        height,
        (y.StartIndex, y.Stride),
        (uv.StartIndex, uv.Stride),
    )
}

fn nv12(
    bytes: &[u8],
    width: u32,
    height: u32,
    y: (i32, i32),
    uv: (i32, i32),
) -> Option<I420Buffer> {
    let plane = |(start, stride): (i32, i32), rows: u32| {
        if stride < width as i32 {
            return None;
        }
        let len = (stride as usize).checked_mul(rows as usize)?;
        bytes.get(start as usize..)?.get(..len)
    };
    let luma = plane(y, height)?;
    let chroma = plane(uv, height / 2)?;
    let mut buffer = I420Buffer::new(width, height);
    let (sy, su, sv) = buffer.strides();
    let (dy, du, dv) = buffer.data_mut();
    libwebrtc::native::yuv_helper::nv12_to_i420(
        luma,
        y.1 as u32,
        chroma,
        uv.1 as u32,
        dy,
        sy,
        du,
        su,
        dv,
        sv,
        width as i32,
        height as i32,
    );
    Some(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_interrupts_pending_publication_and_drop_releases_preview() {
        let id = "pending-camera";
        let (stop, stopped) = mpsc::channel();
        let device = Device { id: id.into() };
        DEVICES.lock().insert(
            id.into(),
            Slot {
                stop,
                latest: Some(I420Buffer::new(2, 2)),
            },
        );
        cancel("unrelated");
        assert!(stopped.try_recv().is_err());
        cancel(id);
        assert!(stopped.try_recv().is_ok());
        assert!(preview(id).is_empty());
        drop(device);
        assert!(!DEVICES.lock().contains_key(id));
    }

    #[test]
    fn native_camera_keeps_even_dimensions_and_handles_plane_padding() {
        assert_eq!(dimensions(1920, 1080), (640, 360));
        assert_eq!(dimensions(480, 640), (480, 640));
        let bytes = [0, 10, 20, 0, 0, 30, 40, 0, 0, 65, 95, 0, 0];
        let frame = nv12(&bytes, 2, 2, (1, 4), (9, 4)).unwrap();
        assert_eq!(
            &crate::video_recv::pack_frame(&frame)[8..],
            &[10, 20, 30, 40, 65, 95]
        );
        assert!(nv12(&bytes[..10], 2, 2, (1, 4), (9, 4)).is_none());
        assert!(nv12(&bytes, 2, 2, (1, -1), (9, 4)).is_none());
    }
}
