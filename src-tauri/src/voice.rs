use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use futures_util::StreamExt;
use livekit::options::TrackPublishOptions;
use livekit::prelude::*;
use livekit::track::{LocalAudioTrack, LocalTrack, RemoteTrack, TrackSource};
use livekit::webrtc::{
    audio_frame::AudioFrame,
    audio_source::native::NativeAudioSource,
    audio_stream::native::NativeAudioStream,
    prelude::{AudioSourceOptions, RtcAudioSource},
};
use nnnoiseless::DenoiseState;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde::Serialize;
/// Rust-native voice chat using the LiveKit Rust SDK + cpal for audio I/O.
///
/// This module replaces the browser-based livekit-client JS SDK, which cannot
/// work inside WebKitGTK because WebRTC is unreliable/unsupported there.
///
/// Architecture:
///   Mic:  cpal input → ring buffer → tokio task → NativeAudioSource → LiveKit
///   Spkr: decoded tracks → mic leveling → per-user volume → mix and limit → output
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;
use tokio::time::{interval_at, Instant as TokioInstant, MissedTickBehavior};

pub(crate) mod camera;
pub(crate) mod echo;
pub(crate) mod encryption;
pub(crate) mod peer;
mod playback;
pub(crate) mod recording;
use playback::{MixLimiter, TrackPlayback};

fn should_auto_rejoin(reason: livekit::DisconnectReason) -> bool {
    use livekit::DisconnectReason as Reason;
    !matches!(reason,
        Reason::ParticipantRemoved | Reason::DuplicateIdentity
        | Reason::RoomDeleted | Reason::RoomClosed
        | Reason::UserRejected | Reason::ClientInitiated)
}
// cpal::Stream is !Send because of platform internals, but we only ever
// create streams on one thread and drop them (possibly on another).
// This is safe for our use case.

/// Audio stream: cpal on most platforms, GStreamer pulse{src,sink} on Linux.
///
/// On Linux, cpal's ALSA backend gives useless virtual device names ("default",
/// "pipewire", "pulse") that all route through PipeWire's default device.
/// Using GStreamer `pulsesrc`/`pulsesink` lets us target a specific
/// PulseAudio/PipeWire device by name, matching what Discord/Firefox do.
#[allow(dead_code)]
enum AudioStream {
    Cpal(cpal::Stream),
    #[cfg(target_os = "linux")]
    Gst {
        pipeline: gstreamer::Pipeline,
        shutdown: Arc<AtomicBool>,
        _thread: Option<std::thread::JoinHandle<()>>,
    },
}
unsafe impl Send for AudioStream {}
unsafe impl Sync for AudioStream {}

impl AudioStream {
    fn play(&self) -> Result<(), String> {
        match self {
            AudioStream::Cpal(s) => s.play().map_err(|e| format!("{}", e)),
            #[cfg(target_os = "linux")]
            AudioStream::Gst { .. } => Ok(()), // pipeline already Playing when constructed
        }
    }
}

impl Drop for AudioStream {
    fn drop(&mut self) {
        match self {
            AudioStream::Cpal(_) => {} // cpal::Stream stops on drop
            #[cfg(target_os = "linux")]
            AudioStream::Gst {
                pipeline,
                shutdown,
                _thread,
            } => {
                use gstreamer::prelude::*;
                shutdown.store(true, Ordering::Relaxed);
                let _ = pipeline.set_state(gstreamer::State::Null);
                if let Some(t) = _thread.take() {
                    let _ = t.join();
                }
            }
        }
    }
}
// ─── Constants ──────────────────────────────────────────────────────────────
const SAMPLE_RATE: u32 = 48000;
const NUM_CHANNELS: u32 = 1;
const SAMPLES_PER_10MS: u32 = SAMPLE_RATE / 100; // 480
const CAMERA_SUBSCRIBED_TOPIC: &str = "com.carter.pax.camera.subscribed";
/// EMA blend for smoothed RMS (higher = snappier).
const SPEAKING_LEVEL_EMA: f32 = 0.22;
/// Normalized RMS (0..1) — above this shows the speaking ring alongside LiveKit’s active list.
/// LiveKit’s server-side `active` flag is conservative; this picks up normal conversation levels.
const SPEAKING_LEVEL_THRESHOLD: f32 = 0.009;
/// How often to push voice state so RMS-based speaking indicators stay responsive.
const SPEAKING_UI_TICK_MS: u64 = 90;
// ─── Types emitted to the frontend ─────────────────────────────────────────
#[derive(Clone, Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VoiceParticipantInfo {
    pub identity: String,
    pub is_speaking: bool,
    pub is_local: bool,
    pub is_muted: bool,
    pub is_deafened: bool,
    pub connection_interrupted: bool,
}
#[derive(Clone, Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VoiceStateEvent {
    pub room_id: String,
    pub attempt_id: String,
    pub connected_room_id: Option<String>,
    pub is_connecting: bool,
    pub is_reconnecting: bool,
    pub is_mic_enabled: bool,
    pub is_deafened: bool,
    pub is_noise_suppressed: bool,
    pub remote_video: Vec<CallVideo>,
    /// Whether this client is currently sharing its own screen
    pub is_local_screen_sharing: bool,
    pub error: Option<String>,
    pub participants: Vec<VoiceParticipantInfo>,
}

#[derive(Clone, Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CallVideo {
    identity: String,
    stream_id: String,
    source: CallVideoSource,
}

#[derive(Clone, Copy, Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
enum CallVideoSource {
    Screen,
    Camera,
}

impl CallVideoSource {
    fn from_track(source: TrackSource) -> Option<Self> {
        match source {
            TrackSource::Camera => Some(Self::Camera),
            TrackSource::Screenshare => Some(Self::Screen),
            _ => None,
        }
    }
}

struct VideoReceiver {
    video: CallVideo,
    track_id: String,
    muted: bool,
    stop: tokio_util::sync::CancellationToken,
}

impl VideoReceiver {
    fn start(
        identity: String, source: CallVideoSource, track_id: String, muted: bool,
        track: libwebrtc::video_track::RtcVideoTrack, app: Arc<AppHandle>,
    ) -> Self {
        // Each subscription gets its own renderer, even when resubscribing to the same track.
        let stream_id = uuid::Uuid::new_v4().to_string();
        let stop = tokio_util::sync::CancellationToken::new();
        // A camera can move into a clipped avatar. Use the DOM renderer for both positions.
        let parent = match source {
            CallVideoSource::Screen => get_parent_hwnd_for_overlay(&app),
            CallVideoSource::Camera => None,
        };
        crate::video_recv::spawn_video_receiver(stream_id.clone(), track, stop.clone(), app, parent);
        Self { video: CallVideo { identity, stream_id, source }, track_id, muted, stop }
    }
}

impl Drop for VideoReceiver {
    fn drop(&mut self) {
        self.stop.cancel();
        crate::video_recv::clear_frame_buffer_for(&self.video.stream_id);
        crate::native_overlay::destroy_overlay(&self.video.stream_id);
    }
}

#[derive(Clone, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Clone, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceList {
    pub input: Vec<AudioDeviceInfo>,
    pub output: Vec<AudioDeviceInfo>,
}
// ─── Internal shared audio state ────────────────────────────────────────────
struct AudioState {
    rtc_names: Option<Arc<parking_lot::RwLock<HashMap<String, String>>>>,
    attempt_id: String,
    last_emitted: Option<VoiceStateEvent>,
    transport_reconnecting: bool,
    reconnect_after_matrix_loss: bool,
    /// Per-track playback buffers from remote participants (f32, mono).
    /// Key is a track identifier like "identity::Microphone" or "identity::ScreenshareAudio".
    /// The speaker output callback sums all buffers to produce the final mix.
    playback_buffers: HashMap<String, VecDeque<f32>>,
    /// Per-user volume multiplier (0.0 – 2.0, default 1.0)
    user_volumes: HashMap<String, f32>,
    /// Currently active speakers (from LiveKit server)
    active_speakers: Vec<String>,
    /// Smoothed normalized RMS (0..1) from local mic frames (post noise processing).
    local_mic_level_smooth: f32,
    /// Smoothed normalized RMS per remote identity from decoded mic audio.
    remote_mic_level_smooth: HashMap<String, f32>,
    /// All remote participant identities we know about
    remote_participants: Vec<String>,
    /// Remote participants with LiveKit quality Lost who are still in the room.
    interrupted_participants: HashSet<String>,
    /// Per-remote participant mic mute state (true = muted)
    remote_mic_muted: HashMap<String, bool>,
    /// Count of subscribed remote audio tracks that are not the participant's microphone.
    /// When this is non-zero, participant-wide active speaker events are not mic-specific.
    remote_non_mic_audio_tracks: HashMap<String, usize>,
    /// Per-remote participant deafen state (Pax attribute-based)
    remote_deafened: HashMap<String, bool>,
    /// Whether mic is enabled
    mic_enabled: bool,
    /// Whether local playback is deafened
    deafened: bool,
    /// Whether mic noise suppression is enabled
    noise_suppression_enabled: bool,
    video_receivers: Vec<VideoReceiver>,
    /// Whether this client is currently sharing its own screen
    is_local_screen_sharing: bool,
}

fn participant_volume_key(identity: &str, source: &str) -> String {
    // Match the existing per-user slider key for Matrix IDs and LiveKit device identities.
    let user = identity.split('|').next().unwrap_or(identity);
    let user = user.split(':').take(2).collect::<Vec<_>>().join(":");
    format!("{user}::{source}")
}

impl AudioState {
    fn set_participant_volume(&mut self, identity: &str, volume: f32, source: &str) {
        self.user_volumes.insert(participant_volume_key(identity, source), volume.clamp(0.0, 2.0));
    }
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            rtc_names: None,
            attempt_id: String::new(),
            last_emitted: None,
            transport_reconnecting: false,
            reconnect_after_matrix_loss: false,
            playback_buffers: HashMap::new(),
            user_volumes: HashMap::new(),
            active_speakers: Vec::new(),
            local_mic_level_smooth: 0.0,
            remote_mic_level_smooth: HashMap::new(),
            remote_participants: Vec::new(),
            interrupted_participants: HashSet::new(),
            remote_mic_muted: HashMap::new(),
            remote_non_mic_audio_tracks: HashMap::new(),
            remote_deafened: HashMap::new(),
            mic_enabled: true,
            deafened: false,
            noise_suppression_enabled: true,
            video_receivers: Vec::new(),
            is_local_screen_sharing: false,
        }
    }
}
// ─── VoiceSession ───────────────────────────────────────────────────────────
/// Holds the LiveKit room + audio state for one active voice call.
pub struct VoiceSession {
    room: Arc<livekit::Room>,
    audio_state: Arc<Mutex<AudioState>>,
    room_id: String,
    local_identity: String,
    /// Stored to keep the cpal/GStreamer mic stream alive (dropped on disconnect)
    _input_stream: Option<AudioStream>,
    _output_stream: Option<AudioStream>,
    /// Cancellation handle for the event loop
    shutdown_tx: mpsc::Sender<()>,
    camera: Arc<tokio::sync::Mutex<Option<camera::CameraPublication>>>,
    /// Screen share handle (track + capture shutdown); cleared on stop.
    screen_handle: Arc<Mutex<Option<crate::screen::ScreenShareHandle>>>,
    /// Monotonic token used to invalidate stale auto-stop monitors.
    screen_share_generation: Arc<AtomicU64>,
    /// Noise processor for tunable suppression (shared with mic callback)
    noise_proc: Arc<Mutex<NoiseProcessor>>,
    /// Signaled by the event loop when LiveKit reconnects after a drop.
    /// The call-member refresh loop listens on this to do an immediate refresh.
    reconnect_notify: Arc<tokio::sync::Notify>,
    /// Shutdown flag for the adaptive bitrate monitor task.
    _abr_shutdown: Arc<AtomicBool>,
}
/// Global singleton for the current voice session.
/// Only one voice call is active at a time.
pub struct VoiceManager {
    session: Mutex<Option<VoiceSession>>,
}

pub struct VoiceMembershipHeartbeat {
    pub room: Arc<livekit::Room>,
    pub reconnected: Arc<tokio::sync::Notify>,
    audio: Arc<Mutex<AudioState>>,
}

impl VoiceMembershipHeartbeat {
    pub async fn reconnect_after_membership_loss(&self) {
        self.audio.lock().reconnect_after_matrix_loss = true;
        let _ = self.room.close().await;
    }
}

impl VoiceManager {
    pub fn new() -> Self {
        Self {
            session: Mutex::new(None),
        }
    }
    /// Connect to a LiveKit room and start audio.
    pub async fn connect(
        &self,
        room_id: String,
        attempt_id: String,
        livekit_url: String,
        jwt: String,
        security: encryption::CallSecurity,
        local_identity: String,
        app_handle: AppHandle,
        input_device_id: Option<String>,
        output_device_id: Option<String>,
    ) -> Result<(), String> {
        // Disconnect existing session first
        self.disconnect_inner().await;
        // AppHandle::clone uses Rc for the event loop — share via Arc from this tokio task
        // and from nested spawns (e.g. video receiver) instead of cloning AppHandle on workers.
        let app_handle = Arc::new(app_handle);
        // Emit "connecting" state
        let _ = app_handle.emit(
            "voice-state-changed",
            VoiceStateEvent {
                room_id: room_id.clone(),
                attempt_id: attempt_id.clone(),
                connected_room_id: Some(room_id.clone()),
                is_connecting: true,
                is_reconnecting: false,
                is_mic_enabled: false,
                is_deafened: false,
                is_noise_suppressed: true,
                remote_video: vec![],
                is_local_screen_sharing: false,
                error: None,
                participants: vec![],
            },
        );
        let audio_state = Arc::new(Mutex::new(AudioState {
            rtc_names: security.rtc.as_ref().map(|s| s.names.clone()),
            attempt_id,
            ..AudioState::default()
        }));
        // Pax processes the mic against its own speaker mix before publishing.
        let audio_source = NativeAudioSource::new(
            AudioSourceOptions {
                echo_cancellation: false,
                noise_suppression: false,
                auto_gain_control: false,
            },
            SAMPLE_RATE,
            NUM_CHANNELS,
            100, // 100ms buffer
        );
        // 2. Connect to LiveKit room (do this BEFORE creating cpal streams,
        //    because cpal::Stream is !Send and can't exist across await points)
        let room_options = security.options();
        let (room, events) = livekit::Room::connect(&livekit_url, &jwt, room_options)
            .await
            .map_err(|e| format!("LiveKit connection failed: {}", e))?;
        let room = Arc::new(room);
        if let Err(error) = security.validate(&room) {
            let _ = room.close().await;
            return Err(error.into());
        }
        // 3. Publish mic track
        let mic_track = LocalAudioTrack::create_audio_track(
            "microphone",
            RtcAudioSource::Native(audio_source.clone()),
        );
        if let Err(error) = room
            .local_participant()
            .publish_track(
                LocalTrack::Audio(mic_track),
                TrackPublishOptions {
                    source: TrackSource::Microphone,
                    ..Default::default()
                },
            )
            .await
        {
            let _ = room.close().await;
            return Err(format!("Failed to publish mic track: {error}"));
        }
        // Publication awaits the SFU. Matrix may have changed the room policy
        // in the meantime, before the first microphone sample is captured.
        if let Err(error) = security.validate(&room) {
            let _ = room.close().await;
            return Err(error.into());
        }
        let (input_stream, output_stream, noise_proc) = match start_call_audio(
            &audio_state, audio_source, input_device_id.as_deref(), output_device_id.as_deref(),
        ) {
            Ok(streams) => streams,
            Err(error) => {
                let _ = room.close().await;
                return Err(error);
            }
        };
        // 6. Start event loop
        let (shutdown_tx, shutdown_rx) = mpsc::channel::<()>(1);
        let reconnect_notify = Arc::new(tokio::sync::Notify::new());
        let evt_state = audio_state.clone();
        let evt_room_id = room_id.clone();
        let evt_room = room.clone();
        let evt_local_id = local_identity.clone();
        let evt_reconnect = reconnect_notify.clone();
        tokio::spawn(async move {
            run_event_loop(
                events,
                evt_state,
                evt_room,
                evt_room_id,
                evt_local_id,
                app_handle,
                shutdown_rx,
                evt_reconnect,
                security,
            )
            .await;
        });
        // Store session
        {
            let mut guard = self.session.lock();
            *guard = Some(VoiceSession {
                room,
                audio_state,
                room_id,
                local_identity,
                _input_stream: Some(input_stream),
                _output_stream: Some(output_stream),
                shutdown_tx,
                camera: Default::default(),
                screen_handle: Arc::new(Mutex::new(None)),
                screen_share_generation: Arc::new(AtomicU64::new(0)),
                noise_proc,
                reconnect_notify,
                _abr_shutdown: Arc::new(AtomicBool::new(false)),
            });
        }
        Ok(())
    }
    /// Disconnect from voice, cleaning up all resources.
    pub async fn disconnect(&self) {
        self.disconnect_inner().await;
    }

    /// Notify LiveKit before the process exits. The saved session and Matrix call
    /// lifecycle stay available for recovery, and capture threads exit with Pax.
    pub async fn close_media_for_exit(&self) {
        let session = self
            .session
            .lock()
            .as_ref()
            .map(|session| (session.room.clone(), session.shutdown_tx.clone()));
        if let Some((room, shutdown)) = session {
            let _ = shutdown.try_send(());
            if let Err(error) = room.close().await {
                log::debug!("Closing LiveKit during app exit: {error}");
            }
        }
    }

    async fn disconnect_inner(&self) {
        let session = {
            let mut guard = self.session.lock();
            guard.take()
        };
        if let Some(session) = session {
            // Stop adaptive bitrate monitor
            session._abr_shutdown.store(true, Ordering::Relaxed);
            session
                .screen_share_generation
                .fetch_add(1, Ordering::Relaxed);
            if let Some(mut handle) = session.screen_handle.lock().take() {
                handle.stop();
            }
            session.audio_state.lock().video_receivers.clear();
            crate::video_recv::clear_all_frame_buffers();
            crate::native_overlay::destroy_all_overlays();

            // Signal the event loop to stop
            let _ = session.shutdown_tx.send(()).await;
            // Close the LiveKit room
            if let Err(e) = session.room.close().await {
                log::error!("Error closing LiveKit room: {}", e);
            }
            // cpal streams are dropped here automatically
        }
    }
    /// Toggle mic mute/unmute. Returns new enabled state.
    pub fn toggle_mic(&self) -> Result<bool, String> {
        let guard = self.session.lock();
        let session = guard.as_ref().ok_or("Not in a voice call")?;
        let mut state = session.audio_state.lock();
        state.mic_enabled = !state.mic_enabled;
        let mic_enabled = state.mic_enabled;
        let deafened = state.deafened;
        let room = session.room.clone();
        drop(state);
        // Mute/unmute only the microphone track — leave screen share audio untouched.
        // LocalTrackPublication::mute()/unmute() sends MuteTrackRequest to the LiveKit
        // server so other participants (Element, Cinny, etc.) receive TrackMuted/TrackUnmuted.
        let publications = session.room.local_participant().track_publications();
        let mut found_mic = false;
        for (_sid, pub_) in publications.iter() {
            if pub_.source() != TrackSource::Microphone {
                continue;
            }
            found_mic = true;
            log::info!(
                "toggle_mic: setting mic track sid={} muted={}",
                pub_.sid(),
                !mic_enabled
            );
            if mic_enabled {
                pub_.unmute();
            } else {
                pub_.mute();
            }
        }
        if !found_mic {
            log::warn!("toggle_mic: no Microphone publication found in local_participant — mute signal not sent to server");
        }
        // Deafen is Pax-specific — best-effort attribute (may fail without canUpdateOwnMetadata)
        update_local_deafen_attribute(room, deafened);
        Ok(mic_enabled)
    }

    /// Toggle noise suppression on/off. Returns new enabled state.
    pub fn toggle_noise_suppression(&self) -> Result<bool, String> {
        let guard = self.session.lock();
        let session = guard.as_ref().ok_or("Not in a voice call")?;
        let mut st = session.audio_state.lock();
        st.noise_suppression_enabled = !st.noise_suppression_enabled;
        let enabled = st.noise_suppression_enabled;
        drop(st);
        session.noise_proc.lock().set_enabled(enabled);
        Ok(enabled)
    }

    /// Toggle local deafen on/off. Returns new deafened state.
    pub fn toggle_deafen(&self) -> Result<bool, String> {
        let guard = self.session.lock();
        let session = guard.as_ref().ok_or("Not in a voice call")?;
        let mut st = session.audio_state.lock();
        st.deafened = !st.deafened;
        let deafened = st.deafened;
        let room = session.room.clone();
        drop(st);
        update_local_deafen_attribute(room, deafened);
        Ok(deafened)
    }

    /// Update noise suppression parameters (takes effect immediately when in a call).
    pub fn set_noise_suppression_config(
        &self,
        config: NoiseSuppressionConfig,
    ) -> Result<(), String> {
        *NOISE_SUPPRESSION_CONFIG.write() = config.clone();
        let guard = self.session.lock();
        if let Some(session) = guard.as_ref() {
            session.noise_proc.lock().set_config(config);
        }
        Ok(())
    }

    /// Get current noise suppression config (from session if in call, else stored default).
    pub fn get_noise_suppression_config(&self) -> Result<NoiseSuppressionConfig, String> {
        let guard = self.session.lock();
        Ok(guard
            .as_ref()
            .map(|s| s.noise_proc.lock().config.clone())
            .unwrap_or_else(|| NOISE_SUPPRESSION_CONFIG.read().clone()))
    }

    /// Set per-user volume (0.0 – 2.0) for a specific source ("microphone" or "screenshare_audio").
    pub fn set_participant_volume(&self, identity: &str, volume: f32, source: &str) {
        let guard = self.session.lock();
        if let Some(session) = guard.as_ref() {
            session.audio_state.lock().set_participant_volume(identity, volume, source);
        }
    }

    /// Get the reconnect notify handle for the current session (if any).
    /// Used by the call-member refresh loop to wake up immediately on LiveKit reconnection.
    pub fn membership_heartbeat(&self) -> Option<VoiceMembershipHeartbeat> {
        let guard = self.session.lock();
        guard.as_ref().map(|session| VoiceMembershipHeartbeat {
            room: session.room.clone(),
            reconnected: session.reconnect_notify.clone(),
            audio: session.audio_state.clone(),
        })
    }

    /// Start sharing screen. Returns error if not in a call or capture fails.
    /// For Window mode on Windows, window_handle targets a specific HWND when provided.
    pub async fn start_screen_share(
        &self,
        mode: crate::screen::ScreenShareMode,
        window_title: Option<String>,
        window_handle: Option<String>,
        app_handle: &AppHandle,
    ) -> Result<(), String> {
        let (
            room,
            audio_state,
            room_id,
            local_identity,
            screen_handle,
            abr_shutdown,
            screen_share_generation,
        ) = {
            let guard = self.session.lock();
            let session = guard.as_ref().ok_or("Not in a voice call")?;
            (
                session.room.clone(),
                session.audio_state.clone(),
                session.room_id.clone(),
                session.local_identity.clone(),
                session.screen_handle.clone(),
                session._abr_shutdown.clone(),
                session.screen_share_generation.clone(),
            )
        };
        if screen_handle.lock().is_some() {
            // Ensure replacement semantics: never leave a stale screenshare publication active.
            stop_screen_share_session(
                room.clone(),
                audio_state.clone(),
                screen_handle.clone(),
                abr_shutdown.clone(),
                screen_share_generation.clone(),
                app_handle,
                &room_id,
                &local_identity,
            )
            .await?;
        } else {
            // Also clean up any orphaned screen-share publications (e.g. handle lost after an error).
            let lp = room.local_participant();
            let stale_sids: Vec<_> = lp
                .track_publications()
                .iter()
                .filter(|(_, p)| {
                    let s = p.source();
                    s == TrackSource::Screenshare || s == TrackSource::ScreenshareAudio
                })
                .map(|(sid, _)| sid.clone())
                .collect();
            for sid in stale_sids {
                let _ = lp.unpublish_track(&sid).await;
            }
        }
        log::info!(
            "voice::start_screen_share: mode={:?} window_title={:?} window_handle={:?}",
            mode,
            window_title,
            window_handle
        );
        let handle =
            crate::screen::start_screen_capture(room.clone(), mode, window_title, window_handle.clone())
                .await?;
        // Video is published inside start_screen_capture (after capture is hot)
        if let Some(audio_track) = &handle.audio_track {
            log::info!("Publishing screen share audio track (ScreenshareAudio)");
            room.local_participant()
                .publish_track(
                    LocalTrack::Audio(audio_track.clone()),
                    TrackPublishOptions {
                        source: TrackSource::ScreenshareAudio,
                        ..Default::default()
                    },
                )
                .await
                .map_err(|e| format!("Failed to publish screen audio track: {}", e))?;
        }
        let track_for_abr = handle.track.clone();

        // Apply initial tier parameters (resolution scaling + framerate) immediately.
        // In low bandwidth mode this downscales from native to 720p; in regular mode
        // High tier is native/30fps so this is a no-op.
        apply_bitrate_to_sender(&handle.track, crate::screen::ScreenShareQuality::High).await;

        abr_shutdown.store(false, Ordering::Relaxed);
        tokio::spawn(adaptive_bitrate_monitor(
            track_for_abr,
            abr_shutdown.clone(),
        ));
        let share_generation = screen_share_generation.fetch_add(1, Ordering::Relaxed) + 1;
        {
            let mut handle_slot = screen_handle.lock();
            *handle_slot = Some(handle);
        }
        {
            let mut st = audio_state.lock();
            st.is_local_screen_sharing = true;
        }
        emit_state(
            app_handle,
            &room_id,
            &local_identity,
            &audio_state,
            false,
            true,
            None,
        );

        #[cfg(target_os = "windows")]
        if mode == crate::screen::ScreenShareMode::Window {
            if let Some(raw_window_handle) = window_handle.as_deref() {
                match raw_window_handle.parse::<usize>() {
                    Ok(hwnd) => {
                        spawn_window_share_exit_monitor(
                            hwnd,
                            share_generation,
                            room,
                            audio_state,
                            screen_handle,
                            abr_shutdown,
                            screen_share_generation,
                            room_id,
                            local_identity,
                            app_handle.clone(),
                        );
                    }
                    Err(e) => {
                        log::warn!(
                            "Failed to monitor shared window handle '{}': {}",
                            raw_window_handle,
                            e
                        );
                    }
                }
            }
        }

        Ok(())
    }

    /// Stop sharing screen.
    pub async fn stop_screen_share(&self, app_handle: &AppHandle) -> Result<(), String> {
        let (
            room,
            audio_state,
            room_id,
            local_identity,
            screen_handle,
            abr_shutdown,
            screen_share_generation,
        ) = {
            let guard = self.session.lock();
            let session = guard.as_ref().ok_or("Not in a voice call")?;
            (
                session.room.clone(),
                session.audio_state.clone(),
                session.room_id.clone(),
                session.local_identity.clone(),
                session.screen_handle.clone(),
                session._abr_shutdown.clone(),
                session.screen_share_generation.clone(),
            )
        };
        stop_screen_share_session(
            room,
            audio_state,
            screen_handle,
            abr_shutdown,
            screen_share_generation,
            app_handle,
            &room_id,
            &local_identity,
        )
        .await
    }
}

async fn stop_screen_share_session(
    room: Arc<livekit::Room>,
    audio_state: Arc<Mutex<AudioState>>,
    screen_handle: Arc<Mutex<Option<crate::screen::ScreenShareHandle>>>,
    abr_shutdown: Arc<AtomicBool>,
    screen_share_generation: Arc<AtomicU64>,
    app_handle: &AppHandle,
    room_id: &str,
    local_identity: &str,
) -> Result<(), String> {
    log::info!("voice::stop_screen_share");
    abr_shutdown.store(true, Ordering::Relaxed);
    screen_share_generation.fetch_add(1, Ordering::Relaxed);

    if let Some(mut handle) = screen_handle.lock().take() {
        handle.stop();
    }

    let lp = room.local_participant();
    let sids: Vec<_> = lp
        .track_publications()
        .iter()
        .filter(|(_, p)| {
            let s = p.source();
            s == TrackSource::Screenshare || s == TrackSource::ScreenshareAudio
        })
        .map(|(sid, _)| sid.clone())
        .collect();
    for sid in sids {
        let _ = lp.unpublish_track(&sid).await;
    }

    {
        let mut st = audio_state.lock();
        st.is_local_screen_sharing = false;
    }
    emit_state(
        app_handle,
        room_id,
        local_identity,
        &audio_state,
        false,
        true,
        None,
    );
    Ok(())
}

#[cfg(target_os = "windows")]
fn spawn_window_share_exit_monitor(
    hwnd: usize,
    share_generation: u64,
    room: Arc<livekit::Room>,
    audio_state: Arc<Mutex<AudioState>>,
    screen_handle: Arc<Mutex<Option<crate::screen::ScreenShareHandle>>>,
    abr_shutdown: Arc<AtomicBool>,
    screen_share_generation: Arc<AtomicU64>,
    room_id: String,
    local_identity: String,
    app_handle: AppHandle,
) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(400)).await;

            if screen_share_generation.load(Ordering::Relaxed) != share_generation {
                break;
            }
            if screen_handle.lock().is_none() {
                break;
            }
            if !crate::screen::is_window_handle_valid(hwnd) {
                log::info!(
                    "Shared window 0x{:X} closed; stopping local screen share",
                    hwnd
                );
                if let Err(e) = stop_screen_share_session(
                    room,
                    audio_state,
                    screen_handle,
                    abr_shutdown,
                    screen_share_generation,
                    &app_handle,
                    &room_id,
                    &local_identity,
                )
                .await
                {
                    log::warn!("Failed to stop screen share after window close: {}", e);
                }
                break;
            }
        }
    });
}

// ─── Native overlay helper ──────────────────────────────────────────────────

/// Get the parent HWND for native overlay creation.  The actual child HWND
/// will be created on the video receiver thread to avoid Win32 message pump
/// deadlocks.  Returns `Some(parent_hwnd)` on Windows, `None` elsewhere.
fn get_parent_hwnd_for_overlay(app_handle: &AppHandle) -> Option<isize> {
    if !crate::native_overlay::is_supported() {
        return None;
    }

    #[cfg(target_os = "windows")]
    {
        use tauri::Manager;
        let window = app_handle.get_webview_window("main")?;
        let hwnd = window.hwnd().ok()?.0 as isize;
        Some(hwnd)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = app_handle;
        None
    }
}

#[inline]
fn rms_i16_normalized(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut acc = 0.0f64;
    for &s in samples {
        let x = s as f64 * (1.0 / 32768.0);
        acc += x * x;
    }
    (acc / samples.len() as f64).sqrt() as f32
}

#[inline]
fn ema_speaking_level(prev: f32, instant: f32) -> f32 {
    prev * (1.0 - SPEAKING_LEVEL_EMA) + instant * SPEAKING_LEVEL_EMA
}

fn merge_speaking_from_level(server_active: bool, level_smooth: f32, allow_level: bool) -> bool {
    server_active || (allow_level && level_smooth >= SPEAKING_LEVEL_THRESHOLD)
}

// ─── Mic capture pump ───────────────────────────────────────────────────────
fn start_call_audio(
    audio_state: &Arc<Mutex<AudioState>>,
    source: NativeAudioSource,
    input_device_id: Option<&str>,
    output_device_id: Option<&str>,
) -> Result<(AudioStream, AudioStream, Arc<Mutex<NoiseProcessor>>), String> {
    let (tx, rx) = mpsc::channel(10);
    let noise_proc = Arc::new(Mutex::new(NoiseProcessor::new()));
    noise_proc.lock().set_enabled(audio_state.lock().noise_suppression_enabled);
    let (render_reference, echo) = echo::call_echo();
    let capture = MicCapture {
        noise: noise_proc.clone(),
        echo: Some(echo),
        frames: tx,
    };
    let input = setup_mic_input(audio_state.clone(), capture, input_device_id)
        .map_err(|error| format!("Failed to open microphone: {error}"))?;
    let output = setup_speaker_output(audio_state.clone(), render_reference, output_device_id)
        .map_err(|error| format!("Failed to open speakers: {error}"))?;
    input.play().map_err(|error| format!("Mic stream error: {error}"))?;
    output.play().map_err(|error| format!("Speaker stream error: {error}"))?;
    tokio::spawn(mic_capture_pump(source, rx));
    Ok((input, output, noise_proc))
}

/// Receives completed mic frames from the cpal callback channel and sends them to WebRTC.
/// Zero latency added — frames arrive as soon as cpal has enough samples.
async fn mic_capture_pump(source: NativeAudioSource, mut frame_rx: mpsc::Receiver<Vec<i16>>) {
    while let Some(samples) = frame_rx.recv().await {
        let frame = AudioFrame {
            data: samples.into(),
            sample_rate: SAMPLE_RATE,
            num_channels: NUM_CHANNELS,
            samples_per_channel: SAMPLES_PER_10MS,
        };
        if let Err(e) = source.capture_frame(&frame).await {
            log::error!("Failed to capture mic frame: {}", e);
        }
    }
}

/// Receives audio from one remote track, applies volume, and writes into a per-track buffer.
/// The speaker output callback sums all per-track buffers for the final mix.
async fn handle_remote_audio(
    audio_track: libwebrtc::audio_track::RtcAudioTrack,
    identity: String,
    track_key: String,
    source: TrackSource,
    audio_state: Arc<Mutex<AudioState>>,
) {
    let mut stream = NativeAudioStream::new(
        audio_track,
        SAMPLE_RATE as i32,
        NUM_CHANNELS as i32,
    );
    // Build the volume lookup key: "@user:server::microphone" or "@user:server::screenshare_audio"
    let source_tag = match source {
        TrackSource::Microphone => "microphone".to_owned(),
        TrackSource::ScreenshareAudio => "screenshare_audio".to_owned(),
        other => format!("{other:?}").to_lowercase(),
    };
    let mut vol_key = participant_volume_key(&identity, &source_tag);
    let mut playback = TrackPlayback::new(source);
    while let Some(frame) = stream.next().await {
        let samples: &[i16] = frame.data.as_ref();
        let mut st = audio_state.lock();
        if let Some(names) = &st.rtc_names {
            if let Some(name) = names.read().get(&identity) {
                vol_key = participant_volume_key(name, &source_tag);
            } else { continue; }
        }
        let volume = *st.user_volumes.get(&vol_key).unwrap_or(&1.0);

        let buf = st
            .playback_buffers
            .entry(track_key.clone())
            .or_insert_with(|| VecDeque::with_capacity(SAMPLE_RATE as usize));

        let mic_level = playback.push_frame(samples, volume, buf);
        // Keep at most half a second of decoded audio per track.
        let excess = buf.len().saturating_sub((SAMPLE_RATE / 2) as usize);
        buf.drain(..excess);
        if let Some(level) = mic_level {
            st.remote_mic_level_smooth
                .entry(identity.clone())
                .and_modify(|e| *e = ema_speaking_level(*e, level))
                .or_insert(level);
        }
    }
    // Track ended — clean up its buffer
    audio_state.lock().playback_buffers.remove(&track_key);
}
// ─── Event loop ─────────────────────────────────────────────────────────────
async fn run_event_loop(
    mut events: mpsc::UnboundedReceiver<RoomEvent>,
    audio_state: Arc<Mutex<AudioState>>,
    room: Arc<livekit::Room>,
    room_id: String,
    local_identity: String,
    app_handle: Arc<AppHandle>,
    mut shutdown_rx: mpsc::Receiver<()>,
    reconnect_notify: Arc<tokio::sync::Notify>,
    security: encryption::CallSecurity,
) {
    let encrypted = security.member().is_some();
    let changed = tokio::sync::Notify::new();
    let monitor = security.monitor(&room, &changed);
    tokio::pin!(monitor);
    // Emit initial connected state
    emit_state(
        app_handle.as_ref(),
        &room_id,
        &local_identity,
        &audio_state,
        false,
        true,
        None,
    );
    let mut speaking_tick = interval_at(
        TokioInstant::now() + Duration::from_millis(SPEAKING_UI_TICK_MS),
        Duration::from_millis(SPEAKING_UI_TICK_MS),
    );
    speaking_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let refresh_camera = || {
        let attempt = audio_state.lock().attempt_id.clone();
        let _ = app_handle.emit("voice-camera-refresh", attempt);
    };
    let failure = loop {
        tokio::select! {
            biased;
            _ = shutdown_rx.recv() => return,
            error = &mut monitor => break error,
            _ = speaking_tick.tick() => {
                emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, true, None);
            }
            event = events.recv() => {
                match event {
                    Some(RoomEvent::LocalTrackSubscribed { track }) if track.source() == TrackSource::Camera => {
                        refresh_camera();
                    }
                    Some(RoomEvent::DataReceived { topic: Some(topic), participant: Some(_), payload, .. })
                        if topic == CAMERA_SUBSCRIBED_TOPIC => {
                        let subscribed = room.local_participant().track_publications().into_iter().any(|(sid, track)| {
                            track.source() == TrackSource::Camera && sid.as_str().as_bytes() == payload.as_slice()
                        });
                        if subscribed {
                            refresh_camera();
                        }
                    }
                    Some(RoomEvent::E2eeStateChanged { participant: Participant::Local(_), state })
                        if encrypted && matches!(state, libwebrtc::native::frame_cryptor::EncryptionState::EncryptionFailed
                            | libwebrtc::native::frame_cryptor::EncryptionState::InternalError
                            | libwebrtc::native::frame_cryptor::EncryptionState::MissingKey) => {
                        break "Media encryption failed. Rejoin the call.";
                    }
                    Some(RoomEvent::TrackSubscribed { track, publication, participant }) => {
                        if encrypted && publication.encryption_type() != livekit::e2ee::EncryptionType::Gcm {
                            break "A participant sent unencrypted media. Update Pax on all devices before calling.";
                        }
                        let identity = participant.identity().to_string();
                        let source = publication.source();
                        if let RemoteTrack::Audio(audio_track) = track {
                            {
                                let mut st = audio_state.lock();
                                if !st.remote_participants.contains(&identity) {
                                    st.remote_participants.push(identity.clone());
                                }
                                if source == TrackSource::Microphone {
                                    st.remote_mic_muted.insert(identity.clone(), publication.is_muted());
                                } else {
                                    *st.remote_non_mic_audio_tracks
                                        .entry(identity.clone())
                                        .or_insert(0) += 1;
                                }
                                let deafened = participant
                                    .attributes()
                                    .get("pax.deafened")
                                    .map(|v| v == "true")
                                    .unwrap_or(false);
                                st.remote_deafened.insert(identity.clone(), deafened);
                            }
                            let state_clone = audio_state.clone();
                            let track_key = format!("{}::{:?}", identity, source);
                            tokio::spawn(async move {
                                handle_remote_audio(
                                    audio_track.rtc_track(),
                                    identity,
                                    track_key,
                                    source,
                                    state_clone,
                                )
                                .await;
                            });
                            emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, true, None);
                        } else if let RemoteTrack::Video(video_track) = track {
                            if let Some(source) = CallVideoSource::from_track(source) {
                                let receiver = VideoReceiver::start(identity.clone(), source, publication.sid().to_string(),
                                    publication.is_muted(), video_track.rtc_track(), app_handle.clone());
                                {
                                    let mut st = audio_state.lock();
                                    st.video_receivers.retain(|r| r.video.identity != identity || r.video.source != source);
                                    st.video_receivers.push(receiver);
                                }
                                // LiveKit notifies the publisher of its first subscriber. Confirm subsequent
                                // subscriptions too, including ones that finish well after the participant joined.
                                if source == CallVideoSource::Camera {
                                    let local = room.local_participant();
                                    let packet = DataPacket {
                                        topic: Some(CAMERA_SUBSCRIBED_TOPIC.into()),
                                        destination_identities: vec![participant.identity()],
                                        payload: publication.sid().as_str().as_bytes().to_vec(),
                                        reliable: true,
                                    };
                                    tokio::spawn(async move { let _ = local.publish_data(packet).await; });
                                }
                                emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, true, None);
                            }
                        }
                    }
                    Some(RoomEvent::TrackUnsubscribed { publication, participant, .. }) => {
                        let identity = participant.identity().to_string();
                        let source = publication.source();
                        if publication.kind() == TrackKind::Video {
                            audio_state.lock().video_receivers.retain(|r| r.track_id != publication.sid().as_str());
                            emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, true, None);
                        } else if publication.kind() == TrackKind::Audio {
                            let track_key = format!("{}::{:?}", identity, source);
                            let mut st = audio_state.lock();
                            st.playback_buffers.remove(&track_key);
                            if source == TrackSource::Microphone {
                                st.remote_mic_muted.remove(&identity);
                                st.remote_mic_level_smooth.remove(&identity);
                            } else {
                                let should_remove = if let Some(count) =
                                    st.remote_non_mic_audio_tracks.get_mut(&identity)
                                {
                                    *count = count.saturating_sub(1);
                                    *count == 0
                                } else {
                                    false
                                };
                                if should_remove {
                                    st.remote_non_mic_audio_tracks.remove(&identity);
                                }
                            }
                            drop(st);
                            emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, true, None);
                        }
                    }
                    Some(RoomEvent::TrackMuted { participant, publication }) => {
                        if publication.kind() == TrackKind::Video {
                            if let Some(r) = audio_state.lock().video_receivers.iter_mut().find(|r| r.track_id == publication.sid().as_str()) {
                                r.muted = true;
                            }
                            emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, true, None);
                        }
                        if publication.source() == TrackSource::Microphone {
                            let identity = participant.identity().to_string();
                            let mut st = audio_state.lock();
                            st.remote_mic_muted.insert(identity.clone(), true);
                            st.remote_mic_level_smooth.remove(&identity);
                            drop(st);
                            emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, true, None);
                        }
                    }
                    Some(RoomEvent::TrackUnmuted { participant, publication }) => {
                        if publication.kind() == TrackKind::Video {
                            if let Some(r) = audio_state.lock().video_receivers.iter_mut().find(|r| r.track_id == publication.sid().as_str()) {
                                r.muted = false;
                            }
                            emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, true, None);
                        }
                        if publication.source() == TrackSource::Microphone {
                            let identity = participant.identity().to_string();
                            let mut st = audio_state.lock();
                            st.remote_mic_muted.insert(identity, false);
                            drop(st);
                            emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, true, None);
                        }
                    }
                    Some(RoomEvent::ParticipantConnected(participant)) => {
                        changed.notify_one();
                        refresh_camera();
                        let identity = participant.identity().to_string();
                        log::info!("Participant connected: {}", identity);
                        {
                            let mut st = audio_state.lock();
                            if !st.remote_participants.contains(&identity) {
                                st.remote_participants.push(identity.clone());
                            }
                            let deafened = participant
                                .attributes()
                                .get("pax.deafened")
                                .map(|v| v == "true")
                                .unwrap_or(false);
                            st.remote_deafened.insert(identity.clone(), deafened);
                        }
                        emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, true, None);
                    }
                    Some(RoomEvent::ParticipantAttributesChanged { participant, changed_attributes }) => {
                        let mut changed = false;
                        let identity = participant.identity().to_string();
                        let mut st = audio_state.lock();
                        if let Some(raw) = changed_attributes.get("pax.deafened") {
                            st.remote_deafened.insert(identity.clone(), raw == "true");
                            changed = true;
                        }
                        drop(st);
                        if changed {
                            emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, true, None);
                        }
                    }
                    Some(RoomEvent::ParticipantDisconnected(participant)) => {
                        changed.notify_one();
                        let identity = participant.identity().to_string();
                        log::info!("Participant disconnected: {}", identity);
                        {
                            let mut st = audio_state.lock();
                            st.remote_participants.retain(|id| id != &identity);
                            st.interrupted_participants.remove(&identity);
                            st.remote_mic_muted.remove(&identity);
                            st.remote_non_mic_audio_tracks.remove(&identity);
                            st.remote_deafened.remove(&identity);
                            st.remote_mic_level_smooth.remove(&identity);
                            // Remove all per-track playback buffers for this participant
                            let prefix = format!("{}::", identity);
                            st.playback_buffers.retain(|k, _| !k.starts_with(&prefix));
                            st.video_receivers.retain(|r| r.video.identity != identity);
                        }
                        emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, true, None);
                    }
                    Some(RoomEvent::ConnectionQualityChanged { participant: Participant::Remote(participant), quality }) => {
                        let identity = participant.identity().to_string();
                        let changed = {
                            let mut st = audio_state.lock();
                            if quality == ConnectionQuality::Lost {
                                st.interrupted_participants.insert(identity)
                            } else {
                                st.interrupted_participants.remove(&identity)
                            }
                        };
                        if changed {
                            if quality != ConnectionQuality::Lost {
                                refresh_camera();
                            }
                            emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, true, None);
                        }
                    }
                    Some(RoomEvent::ActiveSpeakersChanged { speakers }) => {
                        let speaker_ids: Vec<String> = speakers
                            .iter()
                            .map(|p| p.identity().to_string())
                            .collect();
                        {
                            let mut st = audio_state.lock();
                            st.active_speakers = speaker_ids;
                        }
                        emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, true, None);
                    }
                    Some(RoomEvent::Disconnected { reason }) => {
                        let (attempt_id, reconnect_after_matrix_loss) = {
                            let mut audio = audio_state.lock();
                            audio.transport_reconnecting = false;
                            (audio.attempt_id.clone(), audio.reconnect_after_matrix_loss)
                        };
                        log::warn!("Permanently disconnected from LiveKit room: {:?}", reason);
                        let repair = reconnect_after_matrix_loss && reason == livekit::DisconnectReason::ClientInitiated;
                        let message = if repair || should_auto_rejoin(reason) {
                            let _ = app_handle.emit("voice-livekit-kicked", crate::types::VoiceSessionEndedPayload {
                                room_id: room_id.clone(), attempt_id, message: "Disconnected from voice".into(),
                            });
                            "Disconnected from voice"
                        } else {
                            let message = "Voice session ended on this device";
                            let _ = app_handle.emit("voice-session-ended", crate::types::VoiceSessionEndedPayload {
                                room_id: room_id.clone(), attempt_id, message: message.into(),
                            });
                            message
                        };
                        emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, false, Some(message.into()));
                        return;
                    }
                    Some(RoomEvent::Reconnecting) => {
                        log::warn!("LiveKit connection lost — reconnecting...");
                        {
                            let mut st = audio_state.lock();
                            st.transport_reconnecting = true;
                            st.interrupted_participants.clear();
                        }
                        emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, true, false, None);
                    }
                    Some(RoomEvent::Reconnected) => {
                        changed.notify_one();
                        log::info!("LiveKit reconnected — signaling immediate call.member refresh");
                        audio_state.lock().transport_reconnecting = false;
                        // Wake up the refresh loop so it re-PUTs call.member immediately
                        reconnect_notify.notify_one();
                        // Re-emit state so the frontend knows we're still connected
                        emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, true, None);
                    }
                    None => {
                        log::info!("LiveKit event channel closed");
                        return;
                    }
                    _ => {}
                }
            }
        }
    };
    let attempt_id = audio_state.lock().attempt_id.clone();
    let _ = room.close().await;
    let _ = app_handle.emit("voice-session-ended", crate::types::VoiceSessionEndedPayload {
        room_id: room_id.clone(), attempt_id, message: failure.into(),
    });
    emit_state(app_handle.as_ref(), &room_id, &local_identity, &audio_state, false, false, Some(failure.into()));
}

// ─── Adaptive bitrate monitor ───────────────────────────────────────────────

/// Polls WebRTC outbound stats on the screen share track and adjusts bitrate
/// based on `quality_limitation_reason`. Only reacts to `Bandwidth` — if the
/// encoder reports `Cpu` limitation, lowering bitrate wouldn't help.
///
/// Step-down is fast (~4s of sustained bandwidth limitation), step-up is slow
/// (~16s of no limitation), Discord-style hysteresis to avoid oscillation.
async fn adaptive_bitrate_monitor(
    track: livekit::track::LocalVideoTrack,
    shutdown: Arc<AtomicBool>,
) {
    use libwebrtc::stats::{QualityLimitationReason, RtcStats};

    log::info!("ABR: adaptive bitrate monitor started");

    // Let the stream stabilize before we start monitoring
    tokio::time::sleep(Duration::from_secs(4)).await;

    let mut consecutive_bw_limited: u32 = 0;
    let mut consecutive_ok: u32 = 0;
    let mut interval = tokio::time::interval(Duration::from_secs(2));

    loop {
        interval.tick().await;
        if shutdown.load(Ordering::Relaxed) {
            break;
        }

        let stats = match track.get_stats().await {
            Ok(s) => s,
            Err(e) => {
                log::debug!("ABR: get_stats failed (track gone?): {}", e);
                break;
            }
        };

        // Find the outbound video RTP stats
        // Find the high-quality outbound video stats (rid="f" for simulcast, empty for single stream)
        let outbound = stats.iter().find_map(|s| match s {
            RtcStats::OutboundRtp(ob) if ob.outbound.rid == "f" || ob.outbound.rid.is_empty() => {
                Some(ob)
            }
            _ => None,
        });
        let Some(ob) = outbound else { continue };

        let current = crate::screen::get_screen_share_quality();

        match ob.outbound.quality_limitation_reason {
            QualityLimitationReason::Bandwidth => {
                consecutive_ok = 0;
                consecutive_bw_limited += 1;
                log::info!(
                    "ABR: bandwidth-limited ({}/2), current={} ({}bps), fps={:.1}, bitrate={:.0}bps",
                    consecutive_bw_limited,
                    current.label(),
                    current.max_bitrate(),
                    ob.outbound.frames_per_second,
                    ob.outbound.target_bitrate,
                );
                // Step down after 2 consecutive polls (~4 seconds)
                if consecutive_bw_limited >= 2 {
                    let new_q = current.step_down();
                    if new_q != current {
                        log::info!(
                            "ABR: stepping DOWN {} -> {} ({}bps -> {}bps)",
                            current.label(),
                            new_q.label(),
                            current.max_bitrate(),
                            new_q.max_bitrate(),
                        );
                        crate::screen::set_screen_share_quality(new_q);
                        apply_bitrate_to_sender(&track, new_q).await;
                    }
                    consecutive_bw_limited = 0;
                }
            }
            QualityLimitationReason::None => {
                consecutive_bw_limited = 0;
                // Step up if below max tier
                if current != crate::screen::ScreenShareQuality::High {
                    consecutive_ok += 1;
                    log::info!(
                        "ABR: no limitation ({}/8), current={} ({}bps)",
                        consecutive_ok,
                        current.label(),
                        current.max_bitrate(),
                    );
                    // Step up after 8 consecutive polls (~16 seconds stable)
                    if consecutive_ok >= 8 {
                        let new_q = current.step_up();
                        if new_q != current {
                            log::info!(
                                "ABR: stepping UP {} -> {} ({}bps -> {}bps)",
                                current.label(),
                                new_q.label(),
                                current.max_bitrate(),
                                new_q.max_bitrate(),
                            );
                            crate::screen::set_screen_share_quality(new_q);
                            apply_bitrate_to_sender(&track, new_q).await;
                        }
                        consecutive_ok = 0;
                    }
                } else {
                    // Already at max tier
                    log::info!(
                        "ABR: no limitation, at max={} ({}bps), fps={:.1}",
                        current.label(),
                        current.max_bitrate(),
                        ob.outbound.frames_per_second,
                    );
                    consecutive_ok = 0;
                }
            }
            reason => {
                // Cpu or Other — don't change bitrate, just reset counters
                log::info!(
                    "ABR: limited by {:?}, current={} ({}bps), fps={:.1}",
                    reason,
                    current.label(),
                    current.max_bitrate(),
                    ob.outbound.frames_per_second,
                );
                consecutive_bw_limited = 0;
                consecutive_ok = 0;
            }
        }
    }
    log::info!("ABR: adaptive bitrate monitor stopped");
}

/// Apply new encoding parameters (bitrate, framerate, resolution) to the
/// track's RTP sender without unpublish/republish.
async fn apply_bitrate_to_sender(
    track: &livekit::track::LocalVideoTrack,
    quality: crate::screen::ScreenShareQuality,
) {
    let Some(transceiver) = track.transceiver() else {
        log::warn!("ABR: track has no transceiver, cannot set_parameters");
        return;
    };
    let sender = transceiver.sender();
    let mut params = sender.parameters();
    if params.encodings.is_empty() {
        log::warn!("ABR: no encodings on sender, cannot set_parameters");
        return;
    }
    // Find the high-quality encoding (rid "f") — with simulcast there are
    // multiple encodings; without simulcast there's one with an empty rid.
    let high_idx = params
        .encodings
        .iter()
        .position(|e| e.rid == "f")
        .unwrap_or(0);
    let rid = params.encodings[high_idx].rid.clone();

    // Apply bitrate + framerate
    let new_bitrate = quality.max_bitrate();
    let new_fps = quality.max_framerate();
    params.encodings[high_idx].max_bitrate = Some(new_bitrate);
    params.encodings[high_idx].max_framerate = Some(new_fps);

    // Apply resolution scaling if the tier specifies a target height.
    // Scale is approximate — computed against a 1080p baseline since
    // all capture functions use that as the signaling hint.
    let res_label;
    if let Some(target_h) = quality.target_height() {
        let scale = 1080.0 / target_h as f64;
        params.encodings[high_idx].scale_resolution_down_by = Some(scale);
        res_label = format!("{}p", target_h);
    } else {
        params.encodings[high_idx].scale_resolution_down_by = Some(1.0);
        res_label = "native".to_string();
    }

    match sender.set_parameters(params) {
        Ok(()) => log::info!(
            "ABR: set_parameters ok — tier={}, {}bps, {}fps, {}, rid={}",
            quality.label(),
            new_bitrate,
            new_fps,
            res_label,
            if rid.is_empty() { "(none)" } else { &rid },
        ),
        Err(e) => log::error!("ABR: set_parameters failed: {}", e),
    }
}

fn emit_state(
    app_handle: &AppHandle,
    room_id: &str,
    local_identity: &str,
    audio_state: &Arc<Mutex<AudioState>>,
    is_connecting: bool,
    is_connected: bool,
    error: Option<String>,
) {
    let mut st = audio_state.lock();
    let is_reconnecting = st.transport_reconnecting;
    let is_connecting = is_connecting || is_reconnecting;
    let is_connected = is_connected && !is_reconnecting;
    let mut participants = Vec::new();
    // Local participant
    if is_connected {
        // ActiveSpeakersChanged is participant-wide, so ignore it while local non-mic
        // stream audio is live and rely on the mic RMS instead.
        let server =
            st.active_speakers.contains(&local_identity.to_string()) && !st.is_local_screen_sharing;
        let level_speaking =
            merge_speaking_from_level(server, st.local_mic_level_smooth, st.mic_enabled);
        participants.push(VoiceParticipantInfo {
            identity: local_identity.to_string(),
            is_speaking: level_speaking,
            is_local: true,
            is_muted: !st.mic_enabled,
            is_deafened: st.deafened,
            connection_interrupted: false,
        });
    }
    let names = st.rtc_names.as_ref().map(|names| names.read());
    let resolved = |id: &String| match &names {
        Some(map) => map.get(id).cloned(),
        None => Some(id.clone()),
    };
    // Remote participants
    for id in &st.remote_participants {
        // LiveKit speaker activity is participant-wide; if this participant has a
        // separate non-mic audio track, use only the decoded mic RMS for the ring.
        let server = st.active_speakers.contains(id)
            && st.remote_non_mic_audio_tracks.get(id).copied().unwrap_or(0) == 0;
        let muted = *st.remote_mic_muted.get(id).unwrap_or(&false);
        let smooth = *st.remote_mic_level_smooth.get(id).unwrap_or(&0.0);
        let level_speaking = merge_speaking_from_level(server, smooth, !muted);
        let connection_interrupted = st.interrupted_participants.contains(id);
        let Some(identity) = resolved(id) else { continue; };
        participants.push(VoiceParticipantInfo {
            identity,
            is_speaking: level_speaking && !connection_interrupted,
            is_local: false,
            is_muted: muted,
            is_deafened: *st.remote_deafened.get(id).unwrap_or(&false),
            connection_interrupted,
        });
    }
    let event = VoiceStateEvent {
        room_id: room_id.to_owned(),
        attempt_id: st.attempt_id.clone(),
        connected_room_id: if is_connected || is_connecting {
            Some(room_id.to_string())
        } else {
            None
        },
        is_connecting,
        is_reconnecting,
        is_mic_enabled: st.mic_enabled,
        is_deafened: st.deafened,
        is_noise_suppressed: st.noise_suppression_enabled,
        remote_video: st.video_receivers.iter().filter(|r| !r.muted).filter_map(|r| {
            let mut video = r.video.clone();
            video.identity = resolved(&video.identity)?;
            Some(video)
        }).collect(),
        is_local_screen_sharing: st.is_local_screen_sharing,
        error,
        participants: if is_connected {
            participants
        } else {
            Vec::new()
        },
    };
    drop(names);
    if st.last_emitted.as_ref() != Some(&event)
        && app_handle.emit("voice-state-changed", &event).is_ok()
    {
        st.last_emitted = Some(event);
    }
}

/// Best-effort: set only the Pax-specific deafen attribute on our LiveKit participant.
/// Mute state is communicated via the standard LiveKit track mute protocol (MuteTrackRequest),
/// which doesn't require any special JWT permissions.
/// Deafen requires canUpdateOwnMetadata in the JWT — log quietly if unavailable.
fn update_local_deafen_attribute(room: Arc<livekit::Room>, deafened: bool) {
    tokio::spawn(async move {
        let lp = room.local_participant();
        let mut attrs = lp.attributes();
        attrs.insert("pax.deafened".to_string(), deafened.to_string());
        // Remove pax.muted — track mute is handled by MuteTrackRequest now
        attrs.remove("pax.muted");
        if let Err(e) = lp.set_attributes(attrs).await {
            log::debug!("Could not set participant attributes (canUpdateOwnMetadata may not be granted): {}", e);
        }
    });
}
// ─── cpal audio setup ───────────────────────────────────────────────────────
/// Tunable noise suppression parameters.
///
/// RNNoise already performs spectral noise suppression via its neural network.
/// These parameters control *optional* post-processing on top of the denoised
/// output.  With `extra_attenuation = 0.0` and `agc_target_rms = 0`, the
/// behaviour matches the original frontend WASM worklet (pure RNNoise).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoiseSuppressionConfig {
    /// Additional soft gating strength applied on top of RNNoise.
    /// 0.0 = pure RNNoise output.
    /// Higher values apply a VAD-probability-weighted gain curve that further
    /// attenuates non-voice frames.  Range 0.0 – 1.0.
    pub extra_attenuation: f32,
    /// Outgoing mic AGC target in i16 sample units. 0 disables capture AGC.
    /// When >0, a gentle automatic gain control normalises voice loudness.
    pub agc_target_rms: f32,
}

impl Default for NoiseSuppressionConfig {
    fn default() -> Self {
        Self {
            // Slightly above pure RNNoise for a cleaner default in noisier rooms.
            extra_attenuation: 0.1,
            // Keep a moderate default to level quieter microphones while
            // still leaving headroom for the limiter.
            agc_target_rms: 6000.0,
        }
    }
}

static NOISE_SUPPRESSION_CONFIG: Lazy<parking_lot::RwLock<NoiseSuppressionConfig>> =
    Lazy::new(|| parking_lot::RwLock::new(NoiseSuppressionConfig::default()));

struct NoiseProcessor {
    enabled: bool,
    warmed_up: bool,
    denoise: Option<Box<DenoiseState<'static>>>,
    in_f32: Vec<f32>,
    out_f32: Vec<f32>,
    /// Smoothed soft-gate gain (only used when extra_attenuation > 0)
    gate_gain: f32,
    /// Smoothed AGC gain (only used when agc_target_rms > 0)
    agc_gain: f32,
    config: NoiseSuppressionConfig,
}

impl NoiseProcessor {
    fn new() -> Self {
        Self {
            enabled: false,
            warmed_up: false,
            denoise: None,
            in_f32: vec![0.0; SAMPLES_PER_10MS as usize],
            out_f32: vec![0.0; SAMPLES_PER_10MS as usize],
            gate_gain: 1.0,
            agc_gain: 1.0,
            config: NOISE_SUPPRESSION_CONFIG.read().clone(),
        }
    }

    fn set_config(&mut self, config: NoiseSuppressionConfig) {
        self.config = config;
    }

    fn set_enabled(&mut self, enabled: bool) {
        if enabled == self.enabled {
            return;
        }
        self.enabled = enabled;
        if enabled {
            self.denoise = Some(DenoiseState::new());
            self.warmed_up = false;
            self.gate_gain = 1.0;
            self.agc_gain = 1.0;
        } else {
            self.denoise = None;
            self.warmed_up = false;
            self.gate_gain = 1.0;
            self.agc_gain = 1.0;
        }
    }

    fn process_i16_in_place(&mut self, samples: &mut [i16]) {
        if !self.enabled {
            return;
        }
        if samples.len() != SAMPLES_PER_10MS as usize {
            return;
        }
        let Some(denoise) = self.denoise.as_mut() else {
            return;
        };

        // nnnoiseless expects f32 samples in i16-scale (not normalised to -1..1)
        for (i, &s) in samples.iter().enumerate() {
            self.in_f32[i] = s as f32;
        }

        let vad_prob = denoise.process_frame(&mut self.out_f32[..], &self.in_f32[..]);

        if !self.warmed_up {
            self.warmed_up = true;
            return;
        }

        // ── Core: RNNoise denoise first ─────────────────────────────────
        // This matches the original frontend WASM worklet behaviour.
        // The neural network has already performed spectral noise suppression;
        // the output in self.out_f32 is the clean signal.

        let mut combined_gain: f32 = 1.0;

        // ── Optional soft VAD gate ──────────────────────────────────────
        // When extra_attenuation > 0, use the continuous VAD probability to
        // gently reduce gain during non-voice frames.  This is a smooth
        // probability-weighted curve — NOT a binary open/close gate.
        let atten = self.config.extra_attenuation.clamp(0.0, 1.0);
        if atten > 0.0 {
            // Map extra_attenuation 0..1 → exponent 1..4 for the VAD curve.
            // Higher exponent = more aggressive suppression of low-probability frames.
            let curve = 1.0 + atten * 3.0;
            let vad_factor = vad_prob.powf(curve);
            let floor = 0.01_f32;
            let target = floor + (1.0 - floor) * vad_factor;

            let coeff = if target > self.gate_gain { 0.6 } else { 0.15 };
            self.gate_gain += (target - self.gate_gain) * coeff;
            combined_gain *= self.gate_gain;
        }

        // ── Sound leveling (AGC) after RNNoise ──────────────────────────
        let agc_target = self.config.agc_target_rms;
        if agc_target > 0.0 && vad_prob > 0.5 {
            const AGC_MIN: f32 = 0.5;
            const AGC_MAX: f32 = 3.0;
            const AGC_SPEED: f32 = 0.05;

            let mut sum_sq = 0.0f32;
            for &s in &self.out_f32 {
                sum_sq += s * s;
            }
            let rms = (sum_sq / self.out_f32.len() as f32).sqrt().max(1.0);
            let desired = (agc_target / rms).clamp(AGC_MIN, AGC_MAX);
            self.agc_gain += (desired - self.agc_gain) * AGC_SPEED;
            combined_gain *= self.agc_gain;
        }

        // ── Limiter ─────────────────────────────────────────────────────
        if combined_gain != 1.0 {
            let mut peak = 0.0f32;
            for &s in &self.out_f32 {
                peak = peak.max((s * combined_gain).abs());
            }
            if peak > i16::MAX as f32 {
                combined_gain *= (i16::MAX as f32) / peak;
            }
        }

        // ── Write output ────────────────────────────────────────────────
        for (i, out) in self.out_f32.iter().enumerate() {
            let scaled = out * combined_gain;
            samples[i] = scaled.clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        }
    }
}

struct MicCapture {
    noise: Arc<Mutex<NoiseProcessor>>,
    echo: Option<echo::EchoCanceller>,
    frames: mpsc::Sender<Vec<i16>>,
}

impl MicCapture {
    fn send_frames(
        &mut self,
        buf: &mut Vec<i16>,
        is_muted: bool,
        suppress_noise: bool,
        audio_state: &Mutex<AudioState>,
        capture_delay: Duration,
    ) {
        let frame_size = SAMPLES_PER_10MS as usize;
        while buf.len() >= frame_size {
            let mut samples: Vec<i16> = buf.drain(..frame_size).collect();
            if let Some(echo) = &mut self.echo {
                echo.process(&mut samples, capture_delay, echo::enabled());
            }
            if is_muted {
                // The adaptive filter can have a tail from the frame before mute.
                samples.fill(0);
            }
            {
                let mut noise = self.noise.lock();
                noise.set_enabled(suppress_noise && !is_muted);
                noise.process_i16_in_place(&mut samples);
            }
            let level = rms_i16_normalized(&samples);
            let mut st = audio_state.lock();
            st.local_mic_level_smooth = ema_speaking_level(st.local_mic_level_smooth, level);
            drop(st);
            let _ = self.frames.try_send(samples);
        }
    }
}

fn setup_mic_input(
    audio_state: Arc<Mutex<AudioState>>,
    capture: MicCapture,
    preferred_device_id: Option<&str>,
) -> Result<AudioStream, String> {
    #[cfg(target_os = "linux")]
    {
        return setup_mic_input_linux(audio_state, capture, preferred_device_id);
    }
    #[cfg(not(target_os = "linux"))]
    {
        setup_mic_input_cpal(audio_state, capture, preferred_device_id)
            .map(AudioStream::Cpal)
    }
}

/// cpal-based mic input (Windows, macOS). Also used as fallback on Linux.
fn setup_mic_input_cpal(
    audio_state: Arc<Mutex<AudioState>>,
    mut capture: MicCapture,
    preferred_device_id: Option<&str>,
) -> Result<cpal::Stream, String> {
    let host = cpal::default_host();
    let device = select_input_device(&host, preferred_device_id)?;
    log::info!("Using input device: {:?}", device.name());
    let default_config = device
        .default_input_config()
        .map_err(|e| format!("Failed to get default input config: {}", e))?;
    let channels = default_config.channels();
    let device_rate = default_config.sample_rate().0;
    let config = cpal::StreamConfig {
        channels,
        sample_rate: default_config.sample_rate(),
        buffer_size: cpal::BufferSize::Default,
    };
    log::info!(
        "Mic config: {}ch @ {}Hz (target {}Hz)",
        channels,
        device_rate,
        SAMPLE_RATE
    );
    let needs_resample = device_rate != SAMPLE_RATE;
    if needs_resample {
        log::info!(
            "Mic resampling enabled: {}Hz → {}Hz",
            device_rate,
            SAMPLE_RATE
        );
    }
    // Pre-resample accumulator (f32 mono at device rate) — only used when resampling
    let raw_buf: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::with_capacity(
        SAMPLES_PER_10MS as usize * 2,
    )));
    // Fractional position tracker for linear interpolation resampling
    let resample_frac: Arc<Mutex<f64>> = Arc::new(Mutex::new(0.0));
    // Post-resample frame accumulator (i16 at 48000 Hz)
    let frame_buf: Arc<Mutex<Vec<i16>>> = Arc::new(Mutex::new(Vec::with_capacity(
        SAMPLES_PER_10MS as usize * 2,
    )));
    let stream = device
        .build_input_stream(
            &config,
            move |data: &[f32], info: &cpal::InputCallbackInfo| {
                let timestamp = info.timestamp();
                let capture_delay = timestamp.callback
                    .duration_since(&timestamp.capture)
                    .unwrap_or_default();
                // Check mute state
                let (is_muted, noise_suppression_enabled) = {
                    let st = audio_state.lock();
                    (!st.mic_enabled, st.noise_suppression_enabled)
                };
                let ch = channels as usize;
                let mut buf = frame_buf.lock();

                if needs_resample {
                    // ── Resampling path: device_rate → 48000 Hz ──
                    let mut raw = raw_buf.lock();
                    // Extract mono (channel 0) as f32
                    for frame in data.chunks(ch) {
                        let sample = if is_muted {
                            0.0
                        } else {
                            frame[0].clamp(-1.0, 1.0)
                        };
                        raw.push(sample);
                    }
                    // Resample accumulated device-rate samples to 48000 Hz via linear interpolation
                    let step = device_rate as f64 / SAMPLE_RATE as f64; // input step per output sample
                    let mut frac = resample_frac.lock();
                    while *frac + step < raw.len() as f64 {
                        let idx = *frac as usize;
                        let t = *frac - idx as f64;
                        let s0 = raw[idx] as f64;
                        let s1 = if idx + 1 < raw.len() {
                            raw[idx + 1] as f64
                        } else {
                            s0
                        };
                        let sample = (s0 * (1.0 - t) + s1 * t) as f32;
                        buf.push((sample * 32767.0) as i16);
                        *frac += step;
                    }
                    // Remove consumed input samples and adjust fractional position
                    let consumed = *frac as usize;
                    if consumed > 0 && consumed <= raw.len() {
                        raw.drain(..consumed);
                        *frac -= consumed as f64;
                    }
                } else {
                    // ── No resampling needed (device already at 48000 Hz) ──
                    for frame in data.chunks(ch) {
                        let sample = if is_muted { 0.0 } else { frame[0] };
                        let clamped = sample.clamp(-1.0, 1.0);
                        buf.push((clamped * 32767.0) as i16);
                    }
                }
                capture.send_frames(
                    &mut buf, is_muted, noise_suppression_enabled, &audio_state, capture_delay,
                );
            },
            move |err| {
                log::error!("Mic input error: {}", err);
            },
            None,
        )
        .map_err(|e| format!("Failed to build input stream: {}", e))?;
    Ok(stream)
}
fn setup_speaker_output(
    audio_state: Arc<Mutex<AudioState>>,
    reference: echo::RenderReference,
    preferred_device_id: Option<&str>,
) -> Result<AudioStream, String> {
    #[cfg(target_os = "linux")]
    {
        return setup_speaker_output_linux(audio_state, reference, preferred_device_id);
    }
    #[cfg(not(target_os = "linux"))]
    {
        setup_speaker_output_cpal(audio_state, reference, preferred_device_id).map(AudioStream::Cpal)
    }
}

/// cpal-based speaker output (Windows, macOS). Also used as fallback on Linux.
fn setup_speaker_output_cpal(
    audio_state: Arc<Mutex<AudioState>>,
    mut reference: echo::RenderReference,
    preferred_device_id: Option<&str>,
) -> Result<cpal::Stream, String> {
    let host = cpal::default_host();
    let device = select_output_device(&host, preferred_device_id)?;
    log::info!("Using output device: {:?}", device.name());
    let default_config = device
        .default_output_config()
        .map_err(|e| format!("Failed to get default output config: {}", e))?;
    let channels = default_config.channels();
    let device_rate = default_config.sample_rate().0;
    let config = cpal::StreamConfig {
        channels,
        sample_rate: default_config.sample_rate(),
        buffer_size: cpal::BufferSize::Default,
    };
    log::info!(
        "Speaker config: {}ch @ {}Hz (buffer at {}Hz)",
        channels,
        device_rate,
        SAMPLE_RATE
    );
    let needs_resample = device_rate != SAMPLE_RATE;
    if needs_resample {
        log::info!(
            "Speaker resampling enabled: {}Hz → {}Hz",
            SAMPLE_RATE,
            device_rate
        );
    }
    let state = audio_state.clone();
    let resample_frac: Arc<Mutex<f64>> = Arc::new(Mutex::new(0.0));
    let prev_sample: Arc<Mutex<f32>> = Arc::new(Mutex::new(0.0));
    let mut limiter = MixLimiter::new(device_rate);

    #[inline]
    fn pop_mixed(buffers: &mut HashMap<String, VecDeque<f32>>) -> f32 {
        let mut sum = 0.0f32;
        for buf in buffers.values_mut() {
            sum += buf.pop_front().unwrap_or(0.0);
        }
        sum
    }

    #[inline]
    fn peek_mixed(buffers: &HashMap<String, VecDeque<f32>>) -> f32 {
        let mut sum = 0.0f32;
        for buf in buffers.values() {
            sum += buf.front().copied().unwrap_or(0.0);
        }
        sum
    }

    let stream = device
        .build_output_stream(
            &config,
            move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                let timestamp = info.timestamp();
                let playback = timestamp.playback
                    .duration_since(&timestamp.callback)
                    .and_then(|delay| std::time::Instant::now().checked_add(delay));
                let mut st = state.lock();
                let ch = channels as usize;
                if needs_resample {
                    let step = SAMPLE_RATE as f64 / device_rate as f64;
                    let mut frac = resample_frac.lock();
                    let mut prev = prev_sample.lock();
                    for frame in data.chunks_mut(ch) {
                        if st.deafened {
                            *frac += step;
                            while *frac >= 1.0 {
                                let _ = pop_mixed(&mut st.playback_buffers);
                                *frac -= 1.0;
                            }
                            for s in frame.iter_mut() {
                                *s = 0.0;
                            }
                        } else {
                            *frac += step;
                            while *frac >= 1.0 {
                                *prev = pop_mixed(&mut st.playback_buffers);
                                *frac -= 1.0;
                            }
                            let next = peek_mixed(&st.playback_buffers);
                            let t = *frac as f32;
                            let sample = limiter.process(*prev * (1.0 - t) + next * t);
                            for s in frame.iter_mut() {
                                *s = sample;
                            }
                        }
                    }
                } else {
                    for frame in data.chunks_mut(ch) {
                        let sample = if st.deafened {
                            let _ = pop_mixed(&mut st.playback_buffers);
                            0.0
                        } else {
                            limiter.process(pop_mixed(&mut st.playback_buffers))
                        };
                        for s in frame.iter_mut() {
                            *s = sample;
                        }
                    }
                }
                drop(st);
                reference.write(data, ch, device_rate, playback);
            },
            move |err| {
                log::error!("Speaker output error: {}", err);
            },
            None,
        )
        .map_err(|e| format!("Failed to build output stream: {}", e))?;
    Ok(stream)
}

fn device_name(device: &cpal::Device) -> String {
    device.name().unwrap_or_else(|err| {
        log::warn!("Failed to read audio device name: {}", err);
        "Unknown device".to_string()
    })
}

fn device_id(name: &str, occurrence: usize) -> String {
    format!("{}::{}", name, occurrence)
}

fn sorted_named_devices<I>(devices: I) -> Vec<(String, cpal::Device)>
where
    I: Iterator<Item = cpal::Device>,
{
    let mut entries: Vec<(String, cpal::Device)> = devices
        .map(|device| (device_name(&device), device))
        .collect();
    entries.sort_by(|a, b| {
        a.0.to_lowercase()
            .cmp(&b.0.to_lowercase())
            .then_with(|| a.0.cmp(&b.0))
    });
    entries
}

#[cfg(not(target_os = "linux"))]
fn build_audio_device_infos(
    entries: &[(String, cpal::Device)],
    default_name: Option<&str>,
) -> Vec<AudioDeviceInfo> {
    let mut seen_names: HashMap<String, usize> = HashMap::new();
    let mut default_marked = false;
    let mut devices = Vec::with_capacity(entries.len());

    for (name, _) in entries {
        let occurrence = seen_names.entry(name.clone()).or_insert(0);
        let suffix = if *occurrence == 0 {
            String::new()
        } else {
            format!(" ({})", *occurrence + 1)
        };
        let is_default = !default_marked
            && default_name
                .map(|default| default == name.as_str())
                .unwrap_or(false);
        if is_default {
            default_marked = true;
        }
        devices.push(AudioDeviceInfo {
            id: device_id(name, *occurrence),
            name: format!("{}{}", name, suffix),
            is_default,
        });
        *occurrence += 1;
    }

    devices
}

fn find_device_by_id(
    entries: Vec<(String, cpal::Device)>,
    preferred_id: &str,
) -> Option<cpal::Device> {
    let mut seen_names: HashMap<String, usize> = HashMap::new();

    for (name, device) in entries {
        let occurrence = seen_names.entry(name.clone()).or_insert(0);
        let current_id = device_id(&name, *occurrence);
        *occurrence += 1;
        if current_id == preferred_id {
            return Some(device);
        }
    }

    None
}

fn select_input_device(
    host: &cpal::Host,
    preferred_id: Option<&str>,
) -> Result<cpal::Device, String> {
    if let Some(preferred_id) = preferred_id {
        let devices = host
            .input_devices()
            .map_err(|e| format!("Failed to enumerate input devices: {}", e))?;
        if let Some(device) = find_device_by_id(sorted_named_devices(devices), preferred_id) {
            log::info!("Using preferred input device id={}", preferred_id);
            return Ok(device);
        }
        log::warn!(
            "Preferred input device id={} was not found, falling back to system default",
            preferred_id
        );
    }

    host.default_input_device()
        .ok_or_else(|| "No microphone found".to_string())
}

fn select_output_device(
    host: &cpal::Host,
    preferred_id: Option<&str>,
) -> Result<cpal::Device, String> {
    if let Some(preferred_id) = preferred_id {
        let devices = host
            .output_devices()
            .map_err(|e| format!("Failed to enumerate output devices: {}", e))?;
        if let Some(device) = find_device_by_id(sorted_named_devices(devices), preferred_id) {
            log::info!("Using preferred output device id={}", preferred_id);
            return Ok(device);
        }
        log::warn!(
            "Preferred output device id={} was not found, falling back to system default",
            preferred_id
        );
    }

    host.default_output_device()
        .ok_or_else(|| "No audio output found".to_string())
}

pub fn list_audio_devices() -> Result<AudioDeviceList, String> {
    #[cfg(target_os = "linux")]
    {
        return list_audio_devices_linux();
    }
    #[cfg(not(target_os = "linux"))]
    {
        list_audio_devices_cpal()
    }
}

/// cpal-based device enumeration (Windows, macOS).
#[cfg(not(target_os = "linux"))]
fn list_audio_devices_cpal() -> Result<AudioDeviceList, String> {
    let host = cpal::default_host();

    let default_input_name = host
        .default_input_device()
        .map(|device| device_name(&device));
    let input_entries = sorted_named_devices(
        host.input_devices()
            .map_err(|e| format!("Failed to enumerate input devices: {}", e))?,
    );

    let default_output_name = host
        .default_output_device()
        .map(|device| device_name(&device));
    let output_entries = sorted_named_devices(
        host.output_devices()
            .map_err(|e| format!("Failed to enumerate output devices: {}", e))?,
    );

    Ok(AudioDeviceList {
        input: build_audio_device_infos(&input_entries, default_input_name.as_deref()),
        output: build_audio_device_infos(&output_entries, default_output_name.as_deref()),
    })
}

// ─── Linux: PulseAudio/PipeWire-native device enumeration ───────────────────
//
// cpal's ALSA backend on PipeWire shows virtual PCM names ("default",
// "pipewire", "pulse") instead of real device names.  All of these route
// through PipeWire's default device.  We use `pactl` to enumerate real
// sources/sinks and GStreamer `pulsesrc`/`pulsesink` to target specific
// PulseAudio/PipeWire devices by name — matching what Discord/Firefox do.

#[cfg(target_os = "linux")]
fn pactl_info_field(info: &str, key: &str) -> String {
    info.lines()
        .find(|l| l.trim().starts_with(key))
        .and_then(|l| l.trim().strip_prefix(key))
        .map(|v| v.trim().to_string())
        .unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn parse_pactl_devices(
    pactl_output: &str,
    default_name: &str,
    exclude_monitors: bool,
) -> Vec<AudioDeviceInfo> {
    let mut devices = Vec::new();
    let mut current_name = String::new();
    let mut current_desc = String::new();

    for line in pactl_output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Name:") {
            flush_pactl_device(
                &current_name,
                &current_desc,
                default_name,
                exclude_monitors,
                &mut devices,
            );
            current_name = trimmed.trim_start_matches("Name:").trim().to_string();
            current_desc.clear();
        } else if trimmed.starts_with("Description:") {
            current_desc = trimmed
                .trim_start_matches("Description:")
                .trim()
                .to_string();
        }
    }
    flush_pactl_device(
        &current_name,
        &current_desc,
        default_name,
        exclude_monitors,
        &mut devices,
    );

    devices
}

#[cfg(target_os = "linux")]
fn flush_pactl_device(
    name: &str,
    desc: &str,
    default_name: &str,
    exclude_monitors: bool,
    out: &mut Vec<AudioDeviceInfo>,
) {
    if name.is_empty() {
        return;
    }
    if exclude_monitors && name.ends_with(".monitor") {
        return;
    }
    out.push(AudioDeviceInfo {
        id: name.to_string(),
        name: if desc.is_empty() {
            name.to_string()
        } else {
            desc.to_string()
        },
        is_default: name == default_name,
    });
}

#[cfg(target_os = "linux")]
fn list_audio_devices_linux() -> Result<AudioDeviceList, String> {
    use std::process::Command;

    let info = Command::new("pactl")
        .args(["info"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .unwrap_or_default();

    let default_source = pactl_info_field(&info, "Default Source:");
    let sources_output = Command::new("pactl")
        .args(["list", "sources"])
        .output()
        .map_err(|e| format!("pactl list sources failed: {}", e))?;
    let input_devices = parse_pactl_devices(
        &String::from_utf8_lossy(&sources_output.stdout),
        &default_source,
        true,
    );

    let default_sink = pactl_info_field(&info, "Default Sink:");
    let sinks_output = Command::new("pactl")
        .args(["list", "sinks"])
        .output()
        .map_err(|e| format!("pactl list sinks failed: {}", e))?;
    let output_devices = parse_pactl_devices(
        &String::from_utf8_lossy(&sinks_output.stdout),
        &default_sink,
        false,
    );

    log::info!(
        "Linux audio devices: {} inputs (filtered monitors), {} outputs",
        input_devices.len(),
        output_devices.len()
    );
    Ok(AudioDeviceList {
        input: input_devices,
        output: output_devices,
    })
}

// ─── Linux: GStreamer audio I/O ─────────────────────────────────────────────

/// Linux speaker output using GStreamer `pulsesink`.
#[cfg(target_os = "linux")]
fn setup_speaker_output_linux(
    audio_state: Arc<Mutex<AudioState>>,
    mut reference: echo::RenderReference,
    preferred_device_id: Option<&str>,
) -> Result<AudioStream, String> {
    use gstreamer::prelude::*;
    use gstreamer_app::gst_base::{prelude::BaseSinkExt, BaseSink};

    if let Err(e) = gstreamer::init() {
        log::warn!("GStreamer init failed ({}), falling back to cpal", e);
        return setup_speaker_output_cpal(audio_state, reference, preferred_device_id)
            .map(AudioStream::Cpal);
    }

    let device_prop = match preferred_device_id {
        Some(id) if !id.is_empty() => {
            log::info!("Linux speaker: using user-selected sink '{}'", id);
            format!(" device=\"{}\"", id)
        }
        _ => {
            log::info!("Linux speaker: using PulseAudio default sink");
            String::new()
        }
    };

    let pipeline_str = format!(
        "appsrc name=spksrc is-live=true format=time do-timestamp=true \
         caps=audio/x-raw,format=F32LE,rate={rate},channels={ch},layout=interleaved \
         ! audioconvert \
         ! audioresample \
         ! pulsesink name=paxspk{device_prop} sync=true",
        rate = SAMPLE_RATE,
        ch = NUM_CHANNELS,
        device_prop = device_prop,
    );
    log::info!("Linux speaker pipeline: {}", pipeline_str);

    let pipeline = match gstreamer::parse::launch(&pipeline_str) {
        Ok(p) => p,
        Err(e) => {
            log::warn!(
                "GStreamer speaker pipeline failed ({}), falling back to cpal",
                e
            );
            return setup_speaker_output_cpal(audio_state, reference, preferred_device_id)
                .map(AudioStream::Cpal);
        }
    };
    let pipeline = pipeline
        .downcast::<gstreamer::Pipeline>()
        .map_err(|_| "Failed to cast speaker pipeline")?;

    let appsrc = pipeline
        .by_name("spksrc")
        .ok_or("spksrc not found in pipeline")?
        .downcast::<gstreamer_app::AppSrc>()
        .map_err(|_| "Failed to cast to AppSrc")?;
    let sink = pipeline.by_name("paxspk").and_then(|sink| sink.downcast::<BaseSink>().ok());

    if let Err(e) = pipeline.set_state(gstreamer::State::Playing) {
        log::warn!(
            "Speaker pipeline start failed ({:?}), falling back to cpal",
            e
        );
        return setup_speaker_output_cpal(audio_state, reference, preferred_device_id)
            .map(AudioStream::Cpal);
    }

    log::info!("Linux speaker: GStreamer pulsesink pipeline started");

    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_flag = shutdown.clone();
    let state = audio_state;

    let thread = std::thread::Builder::new()
        .name("gst-speaker-push".into())
        .spawn(move || {
            let chunk_samples = SAMPLES_PER_10MS as usize;
            let mut limiter = MixLimiter::new(SAMPLE_RATE);

            while !shutdown_flag.load(Ordering::Relaxed) {
                let mut samples = vec![0.0f32; chunk_samples];
                {
                    let mut st = state.lock();
                    for sample in samples.iter_mut() {
                        let mut sum = 0.0f32;
                        for buf in st.playback_buffers.values_mut() {
                            sum += buf.pop_front().unwrap_or(0.0);
                        }
                        *sample = if st.deafened {
                            0.0
                        } else {
                            limiter.process(sum)
                        };
                    }
                }

                let byte_data: Vec<u8> = samples
                    .iter()
                    .flat_map(|s| s.to_le_bytes())
                    .collect();

                let gst_buf = gstreamer::Buffer::from_mut_slice(byte_data);

                // appsrc timestamps this buffer on submission. The synchronized
                // sink adds the pipeline's negotiated latency before playout.
                let playback = sink.as_ref().and_then(|sink| {
                    std::time::Instant::now().checked_add(sink.latency().into())
                });
                if appsrc.push_buffer(gst_buf).is_err() {
                    if !shutdown_flag.load(Ordering::Relaxed) {
                        log::warn!("Speaker appsrc push failed, stopping");
                    }
                    break;
                }

                reference.write(&samples, NUM_CHANNELS as usize, SAMPLE_RATE, playback);
                std::thread::sleep(Duration::from_millis(10));
            }
        })
        .map_err(|e| format!("Speaker push thread spawn failed: {}", e))?;

    Ok(AudioStream::Gst {
        pipeline,
        shutdown,
        _thread: Some(thread),
    })
}

// ─── Linux: GStreamer pulsesrc mic capture ───────────────────────────────────

/// Find a real microphone source when the default is a `.monitor` loopback.
/// Returns the PulseAudio source name to use, or None to let pulsesrc pick.
#[cfg(target_os = "linux")]
fn find_best_default_source() -> Option<String> {
    use std::process::Command;

    let info = Command::new("pactl")
        .args(["info"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())?;
    let current = info
        .lines()
        .find(|l| l.trim().starts_with("Default Source:"))?
        .trim()
        .strip_prefix("Default Source:")?
        .trim();

    if !current.ends_with(".monitor") {
        return None;
    }

    let list = Command::new("pactl")
        .args(["list", "sources", "short"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())?;

    for line in list.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 && !parts[1].ends_with(".monitor") {
            log::info!(
                "Linux mic: default source '{}' is a monitor, using '{}' instead",
                current,
                parts[1]
            );
            return Some(parts[1].to_string());
        }
    }

    log::warn!(
        "Linux mic: default source '{}' is a monitor but no real mic found",
        current
    );
    None
}

/// Check whether the PulseAudio default source is a Bluetooth device.
#[cfg(target_os = "linux")]
fn is_default_source_bluetooth() -> bool {
    use std::process::Command;

    Command::new("pactl")
        .args(["info"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|info| {
            info.lines()
                .find(|l| l.trim().starts_with("Default Source:"))
                .map(|l| l.trim().trim_start_matches("Default Source:").trim().starts_with("bluez_"))
        })
        .unwrap_or(false)
}

/// Snapshot current Bluetooth card profiles so we can restore them after
/// PipeWire's bluetooth-policy auto-switches to HSP/HFP.
#[cfg(target_os = "linux")]
fn snapshot_bluetooth_profiles() -> Vec<(String, String)> {
    use std::process::Command;

    let output = Command::new("pactl")
        .args(["list", "cards"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .unwrap_or_default();

    let mut result = Vec::new();
    let mut current_card: Option<String> = None;

    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(name) = trimmed.strip_prefix("Name: ") {
            if name.starts_with("bluez_card.") {
                current_card = Some(name.to_string());
            } else {
                current_card = None;
            }
        } else if let Some(profile) = trimmed.strip_prefix("Active Profile: ") {
            if let Some(card) = current_card.take() {
                result.push((card, profile.to_string()));
            }
        }
    }

    result
}

/// Restore Bluetooth card profiles that were saved before a recording stream
/// was created. PipeWire's bluetooth-policy auto-switches BT devices to
/// HSP/HFP when any recording stream appears; this undoes that switch.
#[cfg(target_os = "linux")]
fn restore_bluetooth_profiles(saved: Vec<(String, String)>) {
    use std::process::Command;

    for (card, profile) in &saved {
        log::info!(
            "Restoring Bluetooth card '{}' to profile '{}'",
            card,
            profile
        );
        let _ = Command::new("pactl")
            .args(["set-card-profile", card, profile])
            .output();
    }
}

/// Linux mic capture using GStreamer `pulsesrc`.
///
/// This replaces cpal for mic input on Linux because cpal's ALSA backend
/// cannot target specific PipeWire/PulseAudio sources — all ALSA virtual
/// devices route through the default source, which may be a monitor.
///
/// `pulsesrc device="<source_name>"` lets us pick the exact source, matching
/// how the screen share audio already captures desktop audio on Linux.
#[cfg(target_os = "linux")]
fn setup_mic_input_linux(
    audio_state: Arc<Mutex<AudioState>>,
    mut capture: MicCapture,
    preferred_device_id: Option<&str>,
) -> Result<AudioStream, String> {
    use gstreamer::prelude::*;

    if let Err(e) = gstreamer::init() {
        log::warn!("GStreamer init failed ({}), falling back to cpal", e);
        return setup_mic_input_cpal(audio_state, capture, preferred_device_id)
            .map(AudioStream::Cpal);
    }

    // Determine which PulseAudio source to use
    let (device_prop, using_bt_source) = match preferred_device_id {
        Some(id) if !id.is_empty() => {
            log::info!("Linux mic: using user-selected source '{}'", id);
            let is_bt = id.starts_with("bluez_");
            (format!(" device=\"{}\"", id), is_bt)
        }
        _ => {
            match find_best_default_source() {
                Some(source) => {
                    log::info!(
                        "Linux mic: auto-selected source '{}'",
                        source
                    );
                    let is_bt = source.starts_with("bluez_");
                    (format!(" device=\"{}\"", source), is_bt)
                }
                None => {
                    let is_bt = is_default_source_bluetooth();
                    log::info!("Linux mic: using PulseAudio default source");
                    (String::new(), is_bt)
                }
            }
        }
    };

    let saved_bt_profiles = if using_bt_source {
        Vec::new()
    } else {
        snapshot_bluetooth_profiles()
    };

    let pipeline_str = format!(
        "pulsesrc name=paxsrc{device_prop} \
         ! audioconvert \
         ! audioresample \
         ! audio/x-raw,format=S16LE,rate={rate},channels={ch} \
         ! appsink name=micsink emit-signals=false max-buffers=10 drop=true sync=false",
        device_prop = device_prop,
        rate = SAMPLE_RATE,
        ch = NUM_CHANNELS,
    );
    log::info!("Linux mic pipeline: {}", pipeline_str);

    let pipeline = match gstreamer::parse::launch(&pipeline_str) {
        Ok(p) => p,
        Err(e) => {
            log::warn!(
                "GStreamer mic pipeline failed ({}), falling back to cpal",
                e
            );
            return setup_mic_input_cpal(audio_state, capture, preferred_device_id)
                .map(AudioStream::Cpal);
        }
    };
    let pipeline = pipeline
        .downcast::<gstreamer::Pipeline>()
        .map_err(|_| "Failed to cast mic pipeline")?;

    // When recording from a non-BT source, prevent PipeWire from auto-switching
    // Bluetooth headphones to HSP/HFP. media.role=game is not in the default
    // autoswitch-roles list, so bluetooth-policy leaves A2DP alone.
    // When recording FROM a BT source, let the HSP/HFP switch happen — the mic needs it.
    if !using_bt_source {
        if let Some(pulsesrc) = pipeline.by_name("paxsrc") {
            let props = gstreamer::Structure::builder("props")
                .field("media.role", "game")
                .build();
            pulsesrc.set_property("stream-properties", &props);
        }
    }

    let appsink = pipeline
        .by_name("micsink")
        .ok_or("micsink not found in pipeline")?
        .downcast::<gstreamer_app::AppSink>()
        .map_err(|_| "Failed to cast micsink to AppSink")?;

    if let Err(e) = pipeline.set_state(gstreamer::State::Playing) {
        log::warn!("Mic pipeline start failed ({:?}), falling back to cpal", e);
        return setup_mic_input_cpal(audio_state, capture, preferred_device_id)
            .map(AudioStream::Cpal);
    }

    log::info!("Linux mic: GStreamer pulsesrc pipeline started");

    // PipeWire's bluetooth-policy auto-switches BT devices to HSP/HFP when any
    // recording stream appears. Restore the original A2DP profiles in background.
    if !saved_bt_profiles.is_empty() {
        std::thread::Builder::new()
            .name("bt-profile-restore".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                restore_bluetooth_profiles(saved_bt_profiles);
            })
            .ok();
    }

    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_thread = shutdown.clone();
    let pipeline_thread = pipeline.clone();

    let thread = std::thread::Builder::new()
        .name("gst-mic-capture".into())
        .spawn(move || {
            let frame_size = SAMPLES_PER_10MS as usize;
            let mut buf: Vec<i16> = Vec::with_capacity(frame_size * 2);

            while !shutdown_thread.load(Ordering::Relaxed) {
                let sample = appsink.try_pull_sample(gstreamer::ClockTime::from_mseconds(100));
                let Some(sample) = sample else {
                    if appsink.is_eos() {
                        log::info!("Linux mic: appsink EOS");
                        break;
                    }
                    continue;
                };

                let buffer = match sample.buffer() {
                    Some(b) => b,
                    None => continue,
                };
                let map = match buffer.map_readable() {
                    Ok(m) => m,
                    Err(_) => continue,
                };

                let data = map.as_slice();
                let samples = unsafe {
                    std::slice::from_raw_parts(
                        data.as_ptr() as *const i16,
                        data.len() / std::mem::size_of::<i16>(),
                    )
                };

                let (is_muted, ns_enabled) = {
                    let st = audio_state.lock();
                    (!st.mic_enabled, st.noise_suppression_enabled)
                };

                if is_muted {
                    buf.extend(std::iter::repeat(0i16).take(samples.len()));
                } else {
                    buf.extend_from_slice(samples);
                }

                // Drain completed 480-sample frames — same logic as cpal path
                let capture_delay = pipeline_thread.current_running_time()
                    .zip(buffer.pts())
                    .map(|(now, pts)| Duration::from_nanos(now.nseconds().saturating_sub(pts.nseconds())))
                    .unwrap_or_default();
                capture.send_frames(&mut buf, is_muted, ns_enabled, &audio_state, capture_delay);
            }

            use gstreamer::prelude::*;
            let _ = pipeline_thread.set_state(gstreamer::State::Null);
            log::info!("Linux mic: GStreamer capture thread exited");
        })
        .map_err(|e| format!("Mic capture thread spawn failed: {}", e))?;

    Ok(AudioStream::Gst {
        pipeline,
        shutdown,
        _thread: Some(thread),
    })
}

#[cfg(test)]
mod voice_disconnect_tests {
    use super::should_auto_rejoin;
    use livekit::DisconnectReason;

    #[test]
    fn deliberate_removal_and_duplicate_sessions_never_auto_rejoin() {
        for reason in [DisconnectReason::ParticipantRemoved, DisconnectReason::DuplicateIdentity,
            DisconnectReason::RoomDeleted, DisconnectReason::RoomClosed, DisconnectReason::UserRejected,
            DisconnectReason::ClientInitiated] {
            assert!(!should_auto_rejoin(reason));
        }
    }

    #[test]
    fn transport_failures_still_allow_recovery() {
        for reason in [DisconnectReason::UnknownReason, DisconnectReason::ServerShutdown,
            DisconnectReason::ConnectionTimeout, DisconnectReason::MediaFailure,
            DisconnectReason::SignalClose] {
            assert!(should_auto_rejoin(reason));
        }
    }
}
