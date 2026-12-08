//! WASAPI loopback capture of the default render endpoint, via `cpal`.
//!
//! cpal's WASAPI host switches a *render* device into loopback mode when
//! you open an input stream on it (documented on `cpal::platform::wasapi::Host`),
//! so no virtual cable and no kernel driver is needed — that is the whole
//! point of the chosen stack (see `docs/RESEARCH.md`).
//!
//! The OS hands us the endpoint mix format (typically 48 kHz float
//! stereo). We convert it to f32 and feed [`Chunker`], which resamples to
//! 44.1 kHz and emits 352-frame chunks on the channel given at start-up.

use crate::{AudioFormat, Capture, CaptureError, CaptureSource, Chunker, PcmChunk};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use std::sync::mpsc::Sender;
use std::time::Duration;

pub struct WasapiLoopbackCapture {
    /// Dropping the stream stops capture; it must outlive the callback.
    _stream: Stream,
    /// The endpoint's native format (what WASAPI mixes at).
    native: AudioFormat,
    device_name: String,
}

impl WasapiLoopbackCapture {
    /// Open the default render endpoint in loopback mode.
    pub fn start(tx: Sender<PcmChunk>) -> Result<WasapiLoopbackCapture, CaptureError> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or(CaptureError::NoEndpoint)?;
        let device_name = device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| "<unnamed>".to_string());

        let supported = device
            .default_output_config()
            .map_err(|e| CaptureError::Platform(format!("no default output config: {e}")))?;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.config();
        let native = AudioFormat {
            sample_rate: config.sample_rate,
            channels: config.channels,
        };

        let in_channels = native.channels as usize;
        let err_name = device_name.clone();
        let err_fn = move |e: cpal::Error| {
            // WASAPI reports transient underruns on a loopback stream at
            // start-up and whenever the render buffer is re-negotiated;
            // capture keeps running, so say what it is instead of alarming.
            eprintln!("loopback stream event on \"{err_name}\" (continuing): {e}");
        };

        // One Chunker per stream, moved into the callback.
        let mut chunker = Chunker::new(native.sample_rate);
        let mut push_f32 = move |data: &[f32], emit: &mut dyn FnMut(PcmChunk)| {
            let mut chunks = Vec::new();
            chunker.push(data, in_channels, &mut chunks);
            for c in chunks {
                emit(c);
            }
        };

        let stream = match sample_format {
            SampleFormat::F32 => {
                let tx = tx.clone();
                device.build_input_stream(
                    config,
                    move |data: &[f32], _: &cpal::InputCallbackInfo| {
                        push_f32(data, &mut |c| {
                            let _ = tx.send(c);
                        });
                    },
                    err_fn,
                    Some(Duration::from_millis(500)),
                )
            }
            SampleFormat::I16 => {
                let tx = tx.clone();
                let mut scratch: Vec<f32> = Vec::new();
                device.build_input_stream(
                    config,
                    move |data: &[i16], _: &cpal::InputCallbackInfo| {
                        scratch.clear();
                        scratch.extend(data.iter().map(|s| *s as f32 / 32_768.0));
                        push_f32(&scratch, &mut |c| {
                            let _ = tx.send(c);
                        });
                    },
                    err_fn,
                    Some(Duration::from_millis(500)),
                )
            }
            SampleFormat::U16 => {
                let tx = tx.clone();
                let mut scratch: Vec<f32> = Vec::new();
                device.build_input_stream(
                    config,
                    move |data: &[u16], _: &cpal::InputCallbackInfo| {
                        scratch.clear();
                        scratch.extend(
                            data.iter()
                                .map(|s| (*s as f32 - 32_768.0) / 32_768.0),
                        );
                        push_f32(&scratch, &mut |c| {
                            let _ = tx.send(c);
                        });
                    },
                    err_fn,
                    Some(Duration::from_millis(500)),
                )
            }
            other => {
                return Err(CaptureError::Platform(format!(
                    "unsupported endpoint sample format {other:?} (expected f32/i16/u16)"
                )))
            }
        }
        .map_err(|e| {
            CaptureError::Platform(format!(
                "could not open loopback stream on \"{device_name}\": {e}"
            ))
        })?;

        stream
            .play()
            .map_err(|e| CaptureError::Platform(format!("could not start loopback stream: {e}")))?;

        Ok(WasapiLoopbackCapture {
            _stream: stream,
            native,
            device_name,
        })
    }

    /// The default render endpoint's name, for logs and the popup.
    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    /// The endpoint's native mix format before resampling.
    pub fn native_format(&self) -> AudioFormat {
        self.native
    }
}

impl Capture for WasapiLoopbackCapture {
    fn source(&self) -> CaptureSource {
        CaptureSource::SystemMix
    }
    fn format(&self) -> AudioFormat {
        AudioFormat::AIRPLAY_REALTIME
    }
    fn description(&self) -> String {
        format!(
            "{} (WASAPI loopback, native {} Hz / {} ch -> 44100 Hz stereo)",
            self.device_name, self.native.sample_rate, self.native.channels
        )
    }
}
