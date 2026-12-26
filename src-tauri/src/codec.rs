//! Video codec selection for screen share publishing.
//!
//! Windows builds use cuda.h at compile time and probe the installed driver
//! at runtime. Auto selects H.264 when WebRTC can open an NVENC session and
//! software VP9 otherwise. Other platforms use the adapter and build flags.
//!
//! Compile-time cfg flags from build.rs:
//!   has_nvenc         — NVIDIA NVENC encoder compiled in
//!   has_vaapi         — VA-API encoder compiled in (Linux x86)
//!   has_videotoolbox  — Apple VideoToolbox (macOS/iOS, always available)

use livekit::options::VideoCodec;
use once_cell::sync::Lazy;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

/// User-facing codec preference.  Maps to `livekit::options::VideoCodec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodecPreference {
    Auto,
    H264,
    VP9,
    AV1,
    VP8,
}

impl Default for CodecPreference {
    fn default() -> Self {
        Self::Auto
    }
}

impl std::fmt::Display for CodecPreference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auto => write!(f, "auto"),
            Self::H264 => write!(f, "h264"),
            Self::VP9 => write!(f, "vp9"),
            Self::AV1 => write!(f, "av1"),
            Self::VP8 => write!(f, "vp8"),
        }
    }
}

/// Global codec preference.  Set by auto-detection or user override.
static CODEC_PREFERENCE: Lazy<RwLock<CodecPreference>> =
    Lazy::new(|| RwLock::new(CodecPreference::default()));

/// Cached auto-detected codec (computed once, reused).
static DETECTED_CODEC: Lazy<RwLock<Option<VideoCodec>>> = Lazy::new(|| RwLock::new(None));

pub fn get_codec_preference() -> CodecPreference {
    *CODEC_PREFERENCE.read()
}

pub fn set_codec_preference(pref: CodecPreference) {
    *CODEC_PREFERENCE.write() = pref;
    eprintln!("[Pax Codec] Preference set to: {}", pref);
}

/// Resolve the current preference to a concrete `VideoCodec`.
/// If `Auto`, returns the auto-detected codec (or VP9 as a safe default
/// if detection hasn't run yet — VP9 libvpx always works).
pub fn resolve_codec() -> VideoCodec {
    let pref = *CODEC_PREFERENCE.read();
    match pref {
        CodecPreference::H264 => VideoCodec::H264,
        CodecPreference::VP9 => VideoCodec::VP9,
        CodecPreference::AV1 => VideoCodec::AV1,
        CodecPreference::VP8 => VideoCodec::VP8,
        CodecPreference::Auto => {
            DETECTED_CODEC.read().unwrap_or(VideoCodec::VP9) // safe default — libvpx always works
        }
    }
}

// ── Hardware encoder availability ──────────────────────────────────────

/// The Windows WebRTC factory caches a real H.264 encode session probe.
#[cfg(all(target_os = "windows", has_nvenc))]
fn has_hw_h264_nvidia() -> bool {
    unsafe extern "C" {
        fn pax_nvenc_available() -> bool;
    }
    // SAFETY: no arguments or shared Rust data. The native probe is thread-safe.
    unsafe { pax_nvenc_available() }
}

#[cfg(not(all(target_os = "windows", has_nvenc)))]
fn has_hw_h264_nvidia() -> bool {
    cfg!(has_nvenc)
}

/// Returns true if this build has a hardware H264 encoder via VA-API
/// (covers AMD and Intel on Linux).
fn has_hw_h264_vaapi() -> bool {
    cfg!(has_vaapi)
}

/// Returns true if this build has VideoToolbox (Apple platforms).
fn has_hw_videotoolbox() -> bool {
    cfg!(has_videotoolbox)
}

/// Returns true if a hardware video encoder is available.
/// Used by screen share to decide whether simulcast is safe (hardware encoders
/// handle multiple layers cheaply; software encoders starve).
pub fn has_hw_encoder() -> bool {
    has_hw_h264_nvidia() || has_hw_h264_vaapi() || has_hw_videotoolbox()
}

/// Returns true if the *resolved* codec will use a hardware encoder.
/// This is stricter than `has_hw_encoder()` — it checks that the specific
/// codec selected by auto-detection has a hardware path on this GPU.
///
/// Example: NVIDIA + has_vaapi (Linux x86) → vaapi exists but NVIDIA won't
/// use it, and without has_nvenc the resolved codec is VP9 (software).
/// Simulcast should be OFF in that case.
pub fn resolved_codec_is_hw_accelerated() -> bool {
    let codec = resolve_codec();
    match codec {
        VideoCodec::H264 => has_hw_h264_nvidia() || has_hw_h264_vaapi() || has_hw_videotoolbox(),
        VideoCodec::AV1 => {
            // The Windows NVIDIA factory only implements H264 and HEVC.
            !cfg!(target_os = "windows") && (has_hw_h264_nvidia() || has_hw_h264_vaapi())
        }
        // VP8 / VP9 are always software (libvpx)
        _ => false,
    }
}

/// Detect the best codec based on GPU adapter name AND what encoders
/// were actually compiled into this build.
///
/// Call this once at startup (after the wgpu adapter probe).
/// The result is cached and used when the preference is `Auto`.
///
/// Cascade per GPU vendor:
///
///   Windows → H264 if the NVENC session probe succeeds, otherwise VP9.
///   NVIDIA + has_nvenc on Linux:
///     RTX 40xx/50xx → AV1 (NVENC AV1)
///     Anything else → H264 (NVENC H264)
///   NVIDIA without has_nvenc + Linux → VP9 (NVENC not compiled; install cuda & rebuild)
///
///   AMD + has_vaapi (Linux):
///     RX 7000+/9000+ → AV1 (if supported)
///     Anything else → H264 (VA-API H264)
///   AMD without has_vaapi (Windows) → VP9
///
///   Intel + has_vaapi (Linux):
///     Arc → AV1
///     Anything else → H264 (VA-API H264)
///   Intel without has_vaapi → VP9
///
///   Apple (has_videotoolbox) → H264 (VideoToolbox)
///
///   Unknown → VP9 (safe software fallback)
pub fn detect_best_codec(adapter_name: &str) {
    let name = adapter_name.to_uppercase();

    // On hybrid laptops the display adapter can be Intel or AMD even when
    // a separate NVIDIA GPU can encode the share.
    let codec = if cfg!(target_os = "windows") {
        if has_hw_h264_nvidia() {
            VideoCodec::H264
        } else {
            VideoCodec::VP9
        }
    } else if name.contains("NVIDIA") || name.contains("GEFORCE") {
        if has_hw_h264_nvidia() {
            if has_nvidia_av1_support(&name) {
                eprintln!("[Pax Codec] NVIDIA with AV1 (NVENC AV1)");
                VideoCodec::AV1
            } else {
                eprintln!("[Pax Codec] NVIDIA → H264 (NVENC)");
                VideoCodec::H264
            }
        } else if cfg!(target_os = "linux") {
            // CUDA headers weren't found at build time, so NVENC is NOT compiled in.
            // H264 will use OpenH264 (software) — prefer VP9 (libvpx) which handles
            // high resolutions better in software and avoids simulcast starvation.
            eprintln!("[Pax Codec] NVIDIA on Linux but NVENC not compiled (install cuda package & rebuild) — using VP9");
            VideoCodec::VP9
        } else {
            eprintln!(
                "[Pax Codec] NVIDIA detected but NVENC not compiled in — falling back to VP9"
            );
            VideoCodec::VP9
        }
    } else if name.contains("AMD") || name.contains("RADEON") {
        if has_hw_h264_vaapi() {
            if has_amd_av1_support(&name) {
                eprintln!("[Pax Codec] AMD with AV1 (VA-API)");
                VideoCodec::AV1
            } else {
                eprintln!("[Pax Codec] AMD → H264 (VA-API)");
                VideoCodec::H264
            }
        } else {
            eprintln!("[Pax Codec] AMD detected but no HW encoder available — using VP9 (libvpx)");
            VideoCodec::VP9
        }
    } else if name.contains("INTEL") {
        if has_hw_videotoolbox() {
            // Intel Mac (unlikely these days, but handle it)
            eprintln!("[Pax Codec] Intel (macOS) → H264 (VideoToolbox)");
            VideoCodec::H264
        } else if has_hw_h264_vaapi() {
            if name.contains("ARC") {
                eprintln!("[Pax Codec] Intel Arc → AV1 (VA-API)");
                VideoCodec::AV1
            } else {
                eprintln!("[Pax Codec] Intel → H264 (VA-API)");
                VideoCodec::H264
            }
        } else {
            eprintln!(
                "[Pax Codec] Intel detected but no HW encoder available — using VP9 (libvpx)"
            );
            VideoCodec::VP9
        }
    } else if has_hw_videotoolbox() {
        // Apple Silicon or other Apple GPU
        eprintln!("[Pax Codec] Apple GPU → H264 (VideoToolbox)");
        VideoCodec::H264
    } else {
        eprintln!(
            "[Pax Codec] Unknown GPU '{}' — using VP9 (libvpx software)",
            adapter_name
        );
        VideoCodec::VP9
    };

    *DETECTED_CODEC.write() = Some(codec);
    eprintln!(
        "[Pax Codec] Auto-detected: {:?} for '{}'",
        codec, adapter_name
    );
}

/// Check if an NVIDIA GPU supports AV1 hardware encode.
/// AV1 NVENC was introduced with Ada Lovelace (RTX 40 series).
fn has_nvidia_av1_support(name: &str) -> bool {
    for prefix in ["RTX 40", "RTX 50", "RTX 60"] {
        if name.contains(prefix) {
            return true;
        }
    }
    if name.contains("L40") || name.contains("L20") || name.contains("ADA") {
        return true;
    }
    false
}

/// Check if an AMD GPU supports AV1 hardware encode.
/// AV1 AMF was introduced with RDNA 3 (RX 7000 series).
fn has_amd_av1_support(name: &str) -> bool {
    for prefix in ["RX 7", "RX 8", "RX 9"] {
        if name.contains(prefix) {
            return true;
        }
    }
    false
}

/// Resolve the codec for screen sharing.
///
/// This is identical to `resolve_codec()` now that detection is honest
/// about hardware availability.  Kept as a separate function so screen-share
/// specific overrides can be added later (e.g. preferring screen-content
/// optimised codecs) without touching the general path.
pub fn resolve_screen_share_codec() -> VideoCodec {
    resolve_codec()
}

/// Get a human-readable label for the currently resolved codec.
pub fn resolved_codec_label() -> &'static str {
    match resolve_codec() {
        VideoCodec::H264 => "H264",
        VideoCodec::VP9 => "VP9",
        VideoCodec::AV1 => "AV1",
        VideoCodec::VP8 => "VP8",
        _ => "Unknown",
    }
}

#[cfg(all(test, target_os = "windows"))]
#[test]
fn windows_auto_uses_encoder_availability_independent_of_display_adapter() {
    let available = has_hw_h264_nvidia();
    for adapter in ["Intel UHD Graphics", "NVIDIA GeForce RTX 4090", "unknown"] {
        detect_best_codec(adapter);
        assert_eq!(resolved_codec_label(), if available { "H264" } else { "VP9" });
        assert_eq!(resolved_codec_is_hw_accelerated(), available);
    }
}
