//! Resample the endpoint's native format into the AirPlay realtime
//! contract: 44.1 kHz, stereo, 352-frame chunks.
//!
//! Registry sources are usually 48 kHz float stereo on Windows, so the
//! pipeline needs a resampler before ALAC/RTP exists at all. This is a
//! plain linear interpolator: good enough to prove capture and streaming
//! end-to-end, with the quality upgrade (windowed-sinc / `rubato`) left
//! as a later, measurable change. No external dependencies, unit-tested
//! on every OS.

use crate::{AudioFormat, PcmChunk, FRAMES_PER_CHUNK};

/// Re-chunks an arbitrary-rate, arbitrary-channel interleaved stereo
/// stream into [`AIRPLAY_REALTIME`](AudioFormat::AIRPLAY_REALTIME)
/// chunks.
#[derive(Debug, Clone)]
pub struct Chunker {
    /// Input frames consumed per output frame (in_rate / 44100).
    step: f64,
    /// Fractional read position between `prev` and the current frame.
    pos: f64,
    /// Last input frame, held for interpolation.
    prev: [f32; 2],
    started: bool,
    /// Interleaved 44.1 kHz stereo samples that do not fill a chunk yet.
    pending: Vec<f32>,
    /// Total output frames produced (test/debug aid).
    produced_frames: u64,
}

impl Chunker {
    pub fn new(in_rate: u32) -> Chunker {
        let step = if in_rate == 0 {
            1.0
        } else {
            in_rate as f64 / AudioFormat::AIRPLAY_REALTIME.sample_rate as f64
        };
        Chunker {
            step,
            pos: 0.0,
            prev: [0.0, 0.0],
            started: false,
            pending: Vec::with_capacity(FRAMES_PER_CHUNK * 4),
            produced_frames: 0,
        }
    }

    pub fn produced_frames(&self) -> u64 {
        self.produced_frames
    }

    /// Frames currently buffered but not yet emitted as a full chunk.
    pub fn pending_frames(&self) -> usize {
        self.pending.len() / 2
    }

    /// Consume interleaved `input` (any channel count >= 1) at the input
    /// rate and append every completed 352-frame chunk to `out`.
    ///
    /// Channel handling: mono is duplicated to both sides; anything above
    /// stereo keeps the first two channels (the system mix's front pair).
    pub fn push(&mut self, input: &[f32], in_channels: usize, out: &mut Vec<PcmChunk>) {
        if in_channels == 0 {
            return;
        }
        let frames = input.len() / in_channels;
        for f in 0..frames {
            let base = f * in_channels;
            let cur = if in_channels == 1 {
                [input[base], input[base]]
            } else {
                [input[base], input[base + 1]]
            };
            if !self.started {
                // Prime the interpolator so the first frame is emitted as-is.
                self.prev = cur;
                self.started = true;
            }

            // Emit every output frame that falls inside [prev, cur).
            while self.pos < 1.0 {
                let t = self.pos as f32;
                self.pending.push(self.prev[0] + (cur[0] - self.prev[0]) * t);
                self.pending.push(self.prev[1] + (cur[1] - self.prev[1]) * t);
                self.pos += self.step;
            }
            self.pos -= 1.0;
            self.prev = cur;

            while self.pending.len() >= FRAMES_PER_CHUNK * 2 {
                let rest = self.pending.split_off(FRAMES_PER_CHUNK * 2);
                let samples = std::mem::replace(&mut self.pending, rest);
                self.produced_frames += FRAMES_PER_CHUNK as u64;
                out.push(PcmChunk {
                    samples,
                    format: AudioFormat::AIRPLAY_REALTIME,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, seconds: f32, channels: usize) -> Vec<f32> {
        let n = (rate as f32 * seconds) as usize;
        let mut v = Vec::with_capacity(n * channels);
        for i in 0..n {
            let s = (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / rate as f32).sin() * 0.5;
            for _ in 0..channels {
                v.push(s);
            }
        }
        v
    }

    #[test]
    fn forty_four_one_passes_through_frame_for_frame() {
        let mut c = Chunker::new(44_100);
        let mut out = Vec::new();
        c.push(&sine(44_100, 1.0, 2), 2, &mut out);
        assert_eq!(c.produced_frames(), (FRAMES_PER_CHUNK as u64) * out.len() as u64);
        assert_eq!(out.len(), 125); // 125 * 352 = 44000
        assert_eq!(c.pending_frames(), 100);
        assert!(out.iter().all(|ch| ch.frames() == FRAMES_PER_CHUNK));
    }

    #[test]
    fn forty_eight_k_is_resampled_to_one_second_of_44k() {
        let mut c = Chunker::new(48_000);
        let mut out = Vec::new();
        c.push(&sine(48_000, 1.0, 2), 2, &mut out);
        let total = c.produced_frames() + c.pending_frames() as u64;
        assert!(
            (44_099..=44_101).contains(&total),
            "expected ~44100 output frames, got {total}"
        );
        assert_eq!(out.len(), 125);
    }

    #[test]
    fn mono_is_duplicated_and_level_is_preserved() {
        let mut c = Chunker::new(44_100);
        let mut out = Vec::new();
        c.push(&sine(44_100, 0.5, 1), 1, &mut out);
        assert!(!out.is_empty());
        for ch in &out {
            // Both channels carry the same signal.
            for f in 0..FRAMES_PER_CHUNK {
                assert_eq!(ch.samples[f * 2], ch.samples[f * 2 + 1]);
            }
            assert!(ch.peak() > 0.4 && ch.peak() <= 0.5 + 1e-6);
        }
    }

    #[test]
    fn zero_rate_does_not_hang() {
        let mut c = Chunker::new(0);
        let mut out = Vec::new();
        c.push(&[0.1, 0.1, 0.2, 0.2], 2, &mut out);
        assert!(c.produced_frames() == 0 && c.pending_frames() == 2);
    }

    #[test]
    fn silence_stays_silent() {
        let mut c = Chunker::new(48_000);
        let mut out = Vec::new();
        c.push(&vec![0.0; 96_000], 2, &mut out);
        assert!(out.iter().all(|ch| ch.peak() == 0.0));
    }
}
