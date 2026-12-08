//! audio-capture — where the PC's system audio enters the app.
//!
//! V1 captures the **whole system mix** and nothing else: WASAPI loopback
//! on the default render endpoint. On Windows that is a `cpal` input
//! stream opened on the default *output* device — cpal switches the WASAPI
//! client into loopback mode for us (see `cpal::platform::wasapi::Host`).
//!
//! Everything that is not the OS stream — the frame format contract, the
//! PCM queue, and the 48 kHz → 44.1 kHz / 352-frame re-chunker — is plain
//! Rust in this crate and is unit-tested on every OS. The capture path is
//! additionally isolated behind the [`Capture`] trait, so `engine` and the
//! UI never see WASAPI.

use std::sync::mpsc::{Receiver, Sender};

pub mod chunker;
pub use chunker::Chunker;

#[cfg(windows)]
mod wasapi_loopback;
#[cfg(windows)]
pub use wasapi_loopback::WasapiLoopbackCapture;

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
    /// Platform capture not available in this build (non-Windows).
    NotImplemented(&'static str),
    /// The requested endpoint disappeared / never existed.
    NoEndpoint,
    /// The OS audio stack refused the stream (format, busy device, …).
    Platform(String),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureError::NotImplemented(what) => write!(f, "not implemented yet: {what}"),
            CaptureError::NoEndpoint => write!(f, "no render endpoint available"),
            CaptureError::Platform(m) => write!(f, "{m}"),
        }
    }
}
impl std::error::Error for CaptureError {}

/// A running capture. Implementations own the OS stream; dropping stops it.
pub trait Capture {
    fn source(&self) -> CaptureSource;
    fn format(&self) -> AudioFormat;

    /// One-line human description for logs / the popup's debug line.
    fn description(&self) -> String {
        "system mix".to_string()
    }
}

/// Start capturing the system mix, delivering chunks on `tx`.
///
/// Windows opens the default render endpoint in WASAPI loopback mode via
/// `cpal` and re-chunks to 44.1 kHz / 352 frames. Other platforms get the
/// honest answer — the product is Windows-only.
pub fn start_system_mix(tx: Sender<PcmChunk>) -> Result<Box<dyn Capture>, CaptureError> {
    #[cfg(windows)]
    {
        Ok(Box::new(WasapiLoopbackCapture::start(tx)?))
    }
    #[cfg(not(windows))]
    {
        let _ = tx;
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

    #[cfg(not(windows))]
    #[test]
    fn system_mix_is_windows_only() {
        let (tx, _rx) = channel();
        assert!(matches!(
            start_system_mix(tx),
            Err(CaptureError::NotImplemented(_))
        ));
    }
}
