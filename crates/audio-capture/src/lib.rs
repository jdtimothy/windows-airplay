//! audio-capture — where the PC's system audio enters the app.
//!
//! V1 captures the **whole system mix** and nothing else: WASAPI loopback
//! on the default render endpoint. The real WASAPI implementation (via
//! `cpal`, opening the render endpoint as an input stream) lands behind
//! the [`Capture`] trait in the next milestones; this scaffold defines
//! the format contract and a chunk queue, and ships a silence source so
//! the pipeline can be exercised end-to-end without hardware.

use std::sync::mpsc::{Receiver, Sender};

/// AirPlay realtime audio is packetised in 352-frame chunks at
/// 44.1 kHz — the frame size the whole pipeline is built around.
pub const FRAMES_PER_CHUNK: usize = 352;

/// The one and only capture source v1 offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSource {
    /// WASAPI loopback of the default render endpoint (the system mix).
    SystemMix,
}

/// PCM format travelling through the pipeline before ALAC encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

impl AudioFormat {
    /// The format HomePod realtime streams use.
    pub const AIRPLAY_REALTIME: AudioFormat = AudioFormat {
        sample_rate: 44_100,
        channels: 2,
    };
}

/// One chunk of interleaved f32 PCM, exactly [`FRAMES_PER_CHUNK`] frames.
#[derive(Debug, Clone, PartialEq)]
pub struct PcmChunk {
    pub samples: Vec<f32>,
    pub format: AudioFormat,
}

impl PcmChunk {
    pub fn silence(format: AudioFormat) -> PcmChunk {
        PcmChunk {
            samples: vec![0.0; FRAMES_PER_CHUNK * format.channels as usize],
            format,
        }
    }

    pub fn frames(&self) -> usize {
        if self.format.channels == 0 {
            0
        } else {
            self.samples.len() / self.format.channels as usize
        }
    }

    /// Peak absolute sample, 0.0–1.0 — drives the popup's level sanity
    /// checks and later the "is anything playing?" indicator.
    pub fn peak(&self) -> f32 {
        self.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()))
    }
}

#[derive(Debug)]
pub enum CaptureError {
    /// Platform capture not implemented in this build yet.
    NotImplemented(&'static str),
    /// The requested endpoint disappeared / never existed.
    NoEndpoint,
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureError::NotImplemented(what) => write!(f, "not implemented yet: {what}"),
            CaptureError::NoEndpoint => write!(f, "no render endpoint available"),
        }
    }
}
impl std::error::Error for CaptureError {}

/// A running capture. Implementations own the OS stream; dropping stops it.
pub trait Capture {
    fn source(&self) -> CaptureSource;
    fn format(&self) -> AudioFormat;
}

/// Start capturing the system mix, delivering chunks on `tx`.
///
/// On Windows this will open the default render endpoint in WASAPI
/// loopback mode via `cpal`. Until that milestone lands, every platform
/// gets the honest scaffold answer.
pub fn start_system_mix(_tx: Sender<PcmChunk>) -> Result<Box<dyn Capture>, CaptureError> {
    #[cfg(windows)]
    {
        Err(CaptureError::NotImplemented(
            "WASAPI loopback (cpal) — milestone 3, see README \"Next 3 build steps\"",
        ))
    }
    #[cfg(not(windows))]
    {
        Err(CaptureError::NotImplemented(
            "system-mix capture is Windows-only (WASAPI loopback)",
        ))
    }
}

/// A capture that emits silence — for pipeline tests and demos on any OS.
pub struct SilenceCapture {
    format: AudioFormat,
}

impl SilenceCapture {
    pub fn new(format: AudioFormat) -> SilenceCapture {
        SilenceCapture { format }
    }

    /// Push `n` silent chunks into `tx`.
    pub fn pump(&self, tx: &Sender<PcmChunk>, n: usize) {
        for _ in 0..n {
            if tx.send(PcmChunk::silence(self.format)).is_err() {
                break;
            }
        }
    }
}

impl Capture for SilenceCapture {
    fn source(&self) -> CaptureSource {
        CaptureSource::SystemMix
    }
    fn format(&self) -> AudioFormat {
        self.format
    }
}

/// Drain up to `max` chunks currently waiting on a capture channel.
pub fn drain(rx: &Receiver<PcmChunk>, max: usize) -> Vec<PcmChunk> {
    let mut out = Vec::new();
    while out.len() < max {
        match rx.try_recv() {
            Ok(c) => out.push(c),
            Err(_) => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn silence_chunk_shape_and_peak() {
        let c = PcmChunk::silence(AudioFormat::AIRPLAY_REALTIME);
        assert_eq!(c.frames(), FRAMES_PER_CHUNK);
        assert_eq!(c.peak(), 0.0);
    }

    #[test]
    fn peak_finds_loudest_sample() {
        let mut c = PcmChunk::silence(AudioFormat::AIRPLAY_REALTIME);
        c.samples[3] = -0.75;
        assert_eq!(c.peak(), 0.75);
    }

    #[test]
    fn silence_capture_pumps_through_channel() {
        let (tx, rx) = channel();
        let cap = SilenceCapture::new(AudioFormat::AIRPLAY_REALTIME);
        assert_eq!(cap.source(), CaptureSource::SystemMix);
        cap.pump(&tx, 4);
        drop(tx);
        assert_eq!(drain(&rx, 10).len(), 4);
    }

    #[test]
    fn system_mix_is_not_implemented_yet_anywhere() {
        let (tx, _rx) = channel();
        assert!(start_system_mix(tx).is_err());
    }
}
