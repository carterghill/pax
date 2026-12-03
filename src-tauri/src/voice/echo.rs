use super::{SAMPLES_PER_10MS, SAMPLE_RATE};
use libwebrtc::native::apm::AudioProcessingModule;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

static ENABLED: AtomicBool = AtomicBool::new(true);

pub(super) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

#[tauri::command]
pub(crate) fn set_echo_cancellation(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

const FRAME_LEN: usize = SAMPLES_PER_10MS as usize;
type Frame = [i16; FRAME_LEN];

struct RenderFrame {
    samples: Frame,
    playback_time: Option<Instant>,
}

// The speaker callback only copies samples. The mic owns WebRTC's adaptive
// filter and drains the bounded reference queue before processing each frame.
pub(super) struct RenderReference {
    tx: mpsc::Sender<RenderFrame>,
    frame: Frame,
    filled: usize,
    phase: u32,
    previous: f32,
}

pub(super) struct EchoCanceller {
    rx: mpsc::Receiver<RenderFrame>,
    apm: Option<AudioProcessingModule>,
    render_delay: Duration,
}

fn new_apm() -> AudioProcessingModule {
    AudioProcessingModule::new(true, false, false, false)
}

pub(super) fn call_echo() -> (RenderReference, EchoCanceller) {
    let (tx, rx) = mpsc::channel(32);
    (
        RenderReference {
            tx,
            frame: [0; FRAME_LEN],
            filled: 0,
            phase: 0,
            previous: 0.0,
        },
        EchoCanceller {
            rx,
            apm: enabled().then(new_apm),
            render_delay: Duration::ZERO,
        },
    )
}

impl RenderReference {
    /// Pax plays the same mono mix on every output channel. Resample the actual
    /// limited speaker output to the 48 kHz mic clock across callback boundaries.
    pub(super) fn write(
        &mut self,
        output: &[f32],
        channels: usize,
        rate: u32,
        first_playback: Option<Instant>,
    ) {
        if !enabled() {
            self.filled = 0;
            self.phase = 0;
            self.previous = 0.0;
            return;
        }
        for (i, frame) in output.chunks_exact(channels).enumerate() {
            let sample = frame[0];
            self.phase += SAMPLE_RATE;
            while self.phase >= rate {
                self.phase -= rate;
                let fraction = self.phase as f32 / SAMPLE_RATE as f32;
                let value = sample + (self.previous - sample) * fraction;
                self.frame[self.filled] = (value.clamp(-1.0, 1.0) * 32767.0) as i16;
                self.filled += 1;
                if self.filled == FRAME_LEN {
                    // Timestamp the first sample of this completed 10 ms frame.
                    let playback_time = first_playback.map(|start| {
                        start + Duration::from_secs_f64((i + 1) as f64 / f64::from(rate))
                            - Duration::from_millis(10)
                    });
                    let _ = self.tx.try_send(RenderFrame {
                        samples: self.frame,
                        playback_time,
                    });
                    self.filled = 0;
                }
            }
            self.previous = sample;
        }
    }
}

impl EchoCanceller {
    pub(super) fn process(&mut self, mic: &mut [i16], capture_delay: Duration, enabled: bool) {
        if !enabled {
            self.apm = None;
            self.render_delay = Duration::ZERO;
            while self.rx.try_recv().is_ok() {}
            return;
        }
        let apm = self.apm.get_or_insert_with(new_apm);
        while let Ok(mut frame) = self.rx.try_recv() {
            if let Err(error) =
                apm.process_reverse_stream(&mut frame.samples, SAMPLE_RATE as i32, 1)
            {
                log::warn!("Could not process call playback for echo cancellation: {error}");
                return;
            }
            self.render_delay = frame
                .playback_time
                .map(|time| time.saturating_duration_since(Instant::now()))
                .unwrap_or_default();
        }
        // WebRTC also estimates the acoustic delay from the signals themselves.
        let delay = (self.render_delay + capture_delay).as_millis().min(500) as i32;
        if let Err(error) = apm
            .set_stream_delay_ms(delay)
            .and_then(|()| apm.process_stream(mic, SAMPLE_RATE as i32, 1))
        {
            log::warn!("Could not cancel microphone echo: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn stereo_reference_at_44100_hz_spans_uneven_callbacks() {
        let (mut render, mut capture) = call_echo();
        let mut input = Vec::new();
        for i in 0..882 {
            input.extend([i as f32 / 1000.0, i as f32 / 1000.0]);
        }
        for part in input.chunks(128 * 2) {
            render.write(part, 2, 44100, None);
        }
        let mut samples = Vec::new();
        while let Ok(frame) = capture.rx.try_recv() {
            samples.extend(frame.samples);
        }
        assert_eq!(samples.len(), 2 * FRAME_LEN);
        for (i, sample) in samples.into_iter().enumerate() {
            let source_index = ((i + 1) as f32 * 44100.0 / 48000.0 - 1.0).max(0.0);
            assert!((f32::from(sample) - source_index * 32.767).abs() < 2.0);
        }
    }

    #[test]
    fn cancels_delayed_playback_and_bypasses_when_disabled() {
        let (mut render, mut capture) = call_echo();
        let mut history = VecDeque::from([[0i16; FRAME_LEN]; 5]);
        let mut seed = 92347u32;
        let mut previous = 0.0;
        let mut echo_energy = 0.0;
        let mut cleaned_energy = 0.0;
        let mut local_tone_amplitude = 0.0;
        let radians_per_sample = std::f64::consts::TAU * 700.0 / f64::from(SAMPLE_RATE);
        for index in 0..750 {
            let mut played = [0.0; FRAME_LEN];
            for sample in &mut played {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                previous = 0.75 * previous + 0.12 * (seed as i32 as f32 / i32::MAX as f32);
                *sample = previous;
            }
            // The room mic hears an attenuated copy of playback 50 ms later.
            history.push_back(played.map(|v| (v * 16000.0) as i16));
            let original = history.pop_front().unwrap();
            let mut mic = original;
            // Add an independent local voice-band tone during the last second.
            if index >= 650 {
                for (i, sample) in mic.iter_mut().enumerate() {
                    *sample += (8000.0 * (i as f64 * radians_per_sample).sin()) as i16;
                }
            }
            render.write(&played, 1, SAMPLE_RATE, None);
            let enabled = !(300..350).contains(&index);
            capture.process(&mut mic, Duration::ZERO, enabled);
            if !enabled {
                assert_eq!(mic, original);
            }
            if (200..300).contains(&index) || (550..650).contains(&index) {
                echo_energy += original.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>();
                cleaned_energy += mic.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>();
            }
            if index >= 700 {
                let (mut sin, mut cos) = (0.0, 0.0);
                for (i, &sample) in mic.iter().enumerate() {
                    let phase = i as f64 * radians_per_sample;
                    sin += f64::from(sample) * phase.sin();
                    cos += f64::from(sample) * phase.cos();
                }
                local_tone_amplitude += 2.0 * sin.hypot(cos) / FRAME_LEN as f64;
            }
        }
        assert!(
            local_tone_amplitude / 50.0 > 4000.0,
            "local speech band was suppressed"
        );
        assert!(
            cleaned_energy < echo_energy * 0.1,
            "expected at least 10 dB echo reduction"
        );
    }

    #[test]
    fn muted_capture_sends_silence_while_echo_cancellation_is_active() {
        use crate::voice::{AudioState, MicCapture, NoiseProcessor};
        use parking_lot::Mutex;
        use std::sync::Arc;

        let (_render, echo) = call_echo();
        let (frames, mut output) = mpsc::channel(1);
        let mut capture = MicCapture {
            echo: Some(echo),
            noise: Arc::new(Mutex::new(NoiseProcessor::new())),
            frames,
        };
        // A partially collected frame can contain samples from before mute.
        let mut samples = vec![7000; FRAME_LEN];
        capture.send_frames(
            &mut samples,
            true,
            false,
            &Mutex::new(AudioState::default()),
            Duration::ZERO,
        );
        assert_eq!(output.try_recv().unwrap(), [0; FRAME_LEN]);
    }
}
