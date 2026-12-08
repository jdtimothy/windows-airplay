//! raop — an AirPlay 1 (RAOP) sender.
//!
//! Everything here follows the wire format documented by pyatv (MIT); the
//! code is original Rust. Why RAOP and not AirPlay 2 in v1: the Kitchen
//! HomePod mini on HomePod OS 27.2.1 still renders RAOP audio (verified
//! 2026-12-08 by streaming a tone through pyatv and hearing it), and it
//! advertises `et=0` (no encryption) and `cn=0` (PCM), so a sender needs
//! no HAP pairing, no SRP, no FairPlay and no codec — just RTSP plus L16
//! PCM over RTP.
//!
//! The engine keeps its own state machine; this crate is the transport
//! that `engine` will drive once the tray app lands.

pub mod browse;
pub mod packet;
pub mod rtsp;

use browse::Receiver;
use packet::{audio_header, ntp_now, ntp_parts, pcm_to_l16, sync_packet, FRAMES_PER_PACKET};
use std::io;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// Receiver-side buffering the sender asks for, in samples. pyatv uses
/// `22050 + sample_rate` (1.5 s at 44.1 kHz); the same keeps HomePods
/// glitch-free without a PTP clock.
fn latency_samples(sample_rate: u32) -> u32 {
    22_050 + sample_rate
}

#[derive(Debug)]
pub enum RaopError {
    Io(io::Error),
    /// The receiver said no (non-2xx RTSP status).
    Rejected { method: &'static str, status: u16 },
    /// A capability this sender does not implement (encryption, no PCM).
    Unsupported(String),
}

impl std::fmt::Display for RaopError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RaopError::Io(e) => write!(f, "{e}"),
            RaopError::Rejected { method, status } => {
                write!(f, "receiver rejected {method} with RTSP {status}")
            }
            RaopError::Unsupported(m) => write!(f, "{m}"),
        }
    }
}
impl std::error::Error for RaopError {}
impl From<io::Error> for RaopError {
    fn from(e: io::Error) -> Self {
        RaopError::Io(e)
    }
}

/// One live RAOP stream to one receiver.
pub struct Session {
    rtsp: rtsp::RtspClient,
    audio: UdpSocket,
    control: UdpSocket,
    /// Receiver's RTP port (from the SETUP response).
    server_port: u16,
    /// Receiver's control port (where sync packets go).
    control_port: u16,
    rtsp_session: String,
    seq: u16,
    rtptime: u32,
    ssrc: u32,
    /// Leftover L16 bytes that do not fill a packet yet.
    pending: Vec<u8>,
    sample_rate: u32,
    channels: u16,
    last_sync: Instant,
    sync_count: u32,
    timing_stop: Arc<AtomicBool>,
    timing_thread: Option<thread::JoinHandle<()>>,
}

fn sdp_body(session_id: u32, local_ip: &str, remote_ip: &str, channels: u16, sample_rate: u32, bits: u8) -> String {
    format!(
        "v=0\r\n\
         o=iTunes {session_id} 0 IN IP4 {local_ip}\r\n\
         s=iTunes\r\n\
         c=IN IP4 {remote_ip}\r\n\
         t=0 0\r\n\
         m=audio 0 RTP/AVP 96\r\n\
         a=rtpmap:96 L16/{sample_rate}/{channels}\r\n\
         a=fmtp:96 {FRAMES_PER_PACKET} 0 {bits} 40 10 14 {channels} 255 0 0 {sample_rate}\r\n"
    )
}

/// `RTP/AVP/UDP;unicast;interleaved=0-1;mode=record;control_port=…;timing_port=…`
fn transport_header(control_port: u16, timing_port: u16) -> String {
    format!(
        "RTP/AVP/UDP;unicast;interleaved=0-1;mode=record;\
         control_port={control_port};timing_port={timing_port}"
    )
}

fn parse_transport(h: &str) -> Vec<(String, String)> {
    h.split(';')
        .filter_map(|part| part.split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect()
}

impl Session {
    /// ANNOUNCE → SETUP → RECORD → flush, against `receiver`.
    pub fn open(receiver: &Receiver) -> Result<Session, RaopError> {
        if !receiver.accepts_unencrypted() {
            return Err(RaopError::Unsupported(format!(
                "{} only advertises encrypted audio (et={:?}); v1 sends plain L16",
                receiver.name, receiver.encryption
            )));
        }
        if !receiver.supports_pcm() {
            return Err(RaopError::Unsupported(format!(
                "{} does not advertise PCM (cn={:?})",
                receiver.name, receiver.codecs
            )));
        }

        let mut client = rtsp::RtspClient::connect(&receiver.addr, receiver.port)?;
        let local_ip = client.local_ip.clone();
        let session_id = client.session_id();
        let sample_rate = receiver.sample_rate;
        let channels = receiver.channels;

        // 1. ANNOUNCE (the SDP declares the audio format).
        let body = sdp_body(
            session_id,
            &local_ip,
            &receiver.addr,
            channels,
            sample_rate,
            receiver.sample_size,
        );
        let resp = client.request(
            "ANNOUNCE",
            &[],
            Some("application/sdp"),
            Some(body.as_bytes()),
        )?;
        if !(200..300).contains(&resp.status) {
            return Err(RaopError::Rejected {
                method: "ANNOUNCE",
                status: resp.status,
            });
        }

        // 2. Client-side sockets: audio, control (sync) and timing.
        let audio = UdpSocket::bind("0.0.0.0:0")?;
        let control = UdpSocket::bind("0.0.0.0:0")?;
        let timing = UdpSocket::bind("0.0.0.0:0")?;
        timing.set_read_timeout(Some(Duration::from_millis(250)))?;
        let control_port = control.local_addr()?.port();
        let timing_port = timing.local_addr()?.port();

        // 3. SETUP: tell the receiver where to send timing/control traffic.
        //
        // HomePod OS 27 accepts ANNOUNCE but never answers a UDP SETUP (and
        // returns `456 Header Field Not Valid` for TCP interleaved), i.e. it
        // no longer streams AirPlay 1 audio — verified 2026-12-08 against
        // Kitchen (AudioAccessory5,1, tvOS 27.2.1). Report that instead of
        // hanging on a read timeout.
        let resp = client
            .request(
                "SETUP",
                &[("Transport", transport_header(control_port, timing_port))],
                None,
                None,
            )
            .map_err(|e| match e.kind() {
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => RaopError::Unsupported(
                    "receiver did not answer SETUP — AirPlay 1 streaming is refused \
                     (HomePod OS 27 requires AirPlay 2; see README)"
                        .into(),
                ),
                _ => RaopError::Io(e),
            })?;
        if !(200..300).contains(&resp.status) {
            return Err(RaopError::Rejected {
                method: "SETUP",
                status: resp.status,
            });
        }
        let transport = resp
            .header("Transport")
            .ok_or_else(|| RaopError::Unsupported("SETUP returned no Transport".into()))?;
        let opts = parse_transport(transport);
        let get = |k: &str| {
            opts.iter()
                .find(|(kk, _)| kk == k)
                .map(|(_, v)| v.clone())
        };
        let server_port: u16 = get("server_port")
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| RaopError::Unsupported("SETUP returned no server_port".into()))?;
        let control_rx_port: u16 = get("control_port")
            .and_then(|v| v.parse().ok())
            .unwrap_or(server_port);
        let rtsp_session = resp
            .header("Session")
            .map(|s| s.split(';').next().unwrap_or(s).to_string())
            .ok_or_else(|| RaopError::Unsupported("SETUP returned no Session".into()))?;

        // 4. Timing responder: the receiver may ask us for clock info.
        let stop = Arc::new(AtomicBool::new(false));
        let timing_thread = {
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                let mut buf = [0u8; 128];
                while !stop.load(Ordering::Relaxed) {
                    match timing.recv_from(&mut buf) {
                        Ok((n, peer)) => {
                            let now = ntp_parts(ntp_now());
                            if let Some(reply) = packet::timing_reply(&buf[..n], now, now) {
                                let _ = timing.send_to(&reply, peer);
                            }
                        }
                        Err(_) => continue, // read timeout / transient
                    }
                }
            })
        };

        // 5. RECORD, then flush so playback starts at the head of the stream.
        let latency = latency_samples(sample_rate);
        let seq: u16 = (ntp_now() & 0xFFFF) as u16;
        let rtptime = latency;
        let ssrc = (ntp_now() >> 16) as u32;

        let resp = client.request(
            "RECORD",
            &[("Session", rtsp_session.clone()), ("RTP-Info", format!("seq={seq};rtptime={rtptime}"))],
            None,
            None,
        )?;
        if !(200..300).contains(&resp.status) {
            return Err(RaopError::Rejected {
                method: "RECORD",
                status: resp.status,
            });
        }
        let resp = client.request(
            "POST",
            &[
                ("Range", "npt=0-".to_string()),
                ("Session", rtsp_session.clone()),
                ("RTP-Info", format!("seq={seq};rtptime={rtptime}")),
            ],
            None,
            None,
        )?;
        let _ = resp; // /flush failure is survivable; audio still starts

        // Send the first sync before any audio so the receiver has an anchor.
        let mut session = Session {
            rtsp: client,
            audio,
            control,
            server_port,
            control_port: control_rx_port,
            rtsp_session,
            seq,
            rtptime,
            ssrc,
            pending: Vec::with_capacity(4096),
            sample_rate,
            channels,
            last_sync: Instant::now() - Duration::from_secs(2),
            sync_count: 0,
            timing_stop: stop,
            timing_thread: Some(timing_thread),
        };
        session.send_sync()?;
        Ok(session)
    }

    /// Receiver address:port the audio goes to.
    pub fn destination(&self) -> String {
        format!("{}:{}", self.rtsp.remote_host(), self.server_port)
    }

    /// Stream interleaved f32 stereo PCM at the receiver's sample rate.
    /// Leftover samples are carried over to the next call.
    pub fn send_pcm(&mut self, samples: &[f32]) -> Result<(), RaopError> {
        pcm_to_l16(samples, &mut self.pending);
        let frame_bytes = self.channels as usize * 2;
        let packet_bytes = FRAMES_PER_PACKET * frame_bytes;
        while self.pending.len() >= packet_bytes {
            let rest = self.pending.split_off(packet_bytes);
            let payload = std::mem::replace(&mut self.pending, rest);
            self.send_audio_packet(&payload)?;
        }
        if self.last_sync.elapsed() >= Duration::from_secs(1) {
            self.send_sync()?;
        }
        Ok(())
    }

    fn send_audio_packet(&mut self, payload: &[u8]) -> Result<(), RaopError> {
        let mut buf = Vec::with_capacity(12 + payload.len());
        buf.extend_from_slice(&audio_header(self.seq, self.rtptime, self.ssrc));
        buf.extend_from_slice(payload);
        self.audio
            .send_to(&buf, (self.rtsp.remote_host(), self.server_port))?;
        self.seq = self.seq.wrapping_add(1);
        self.rtptime = self
            .rtptime
            .wrapping_add((payload.len() / (self.channels as usize * 2)) as u32);
        Ok(())
    }

    /// Send a sync packet mapping wall clock to RTP time.
    fn send_sync(&mut self) -> Result<(), RaopError> {
        let (sec, frac) = ntp_parts(ntp_now());
        let latency = latency_samples(self.sample_rate);
        let now = self.rtptime;
        let without_latency = now.wrapping_sub(latency);
        let packet = sync_packet(self.sync_count == 0, without_latency, sec, frac, now);
        self.control
            .send_to(&packet, (self.rtsp.remote_host(), self.control_port))?;
        self.sync_count += 1;
        self.last_sync = Instant::now();
        Ok(())
    }

    /// End the stream cleanly.
    pub fn close(mut self) {
        let _ = self.rtsp.request(
            "TEARDOWN",
            &[("Session", self.rtsp_session.clone())],
            None,
            None,
        );
        self.timing_stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.timing_thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdp_declares_l16_for_the_receiver() {
        let sdp = sdp_body(1234, "192.168.5.10", "192.168.5.122", 2, 44_100, 16);
        assert!(sdp.contains("m=audio 0 RTP/AVP 96"));
        assert!(sdp.contains("a=rtpmap:96 L16/44100/2"));
        assert!(sdp.contains("a=fmtp:96 352 0 16 40 10 14 2 255 0 0 44100"));
        assert!(sdp.starts_with("v=0\r\n"));
    }

    #[test]
    fn transport_header_round_trips() {
        let h = transport_header(51234, 51235);
        assert!(h.contains("control_port=51234"));
        assert!(h.contains("timing_port=51235"));
        assert!(h.starts_with("RTP/AVP/UDP;unicast;interleaved=0-1;mode=record"));
    }

    #[test]
    fn transport_response_parses_server_port() {
        let opts = parse_transport(
            "RTP/AVP/UDP;unicast;mode=record;server_port=6000;control_port=6001;timing_port=6002",
        );
        let get = |k: &str| {
            opts.iter()
                .find(|(kk, _)| kk == k)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get("server_port").as_deref(), Some("6000"));
        assert_eq!(get("control_port").as_deref(), Some("6001"));
    }

    #[test]
    fn latency_matches_the_documented_homepod_buffer() {
        assert_eq!(latency_samples(44_100), 66_150);
    }
}
