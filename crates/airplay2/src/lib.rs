//! airplay2 — the AirPlay 2 audio session on top of `hap`.
//!
//! Sequence (as pyatv performs it, MIT reference):
//!
//! 1. `SETUP` with the base plist (device id, timing port/protocol, model)
//!    over the HAP-encrypted control channel; the reply carries `eventPort`
//!    and a `Session` id.
//! 2. `SETUP` again with a `streams` array — `audioFormat 0x800`, `ct: 1`
//!    (raw PCM), `spf: 352`, `sr: 44100`, `type: 0x60`, plus a random 32-byte
//!    `shk` stream key. The reply gives `dataPort` and `controlPort`.
//! 3. `RECORD` and `POST /flush` to start playback at the head of the stream.
//! 4. Audio: RTP header (12 bytes) + ChaCha20-Poly1305 ciphertext + the last
//!    8 bytes of the nonce, sent over UDP to `dataPort`. AAD is the RTP
//!    header's timestamp+ssrc; samples are 16-bit **little-endian** PCM, which
//!    is what AirPlay expects (pyatv states this explicitly).
//!
//! A small NTP responder runs on the advertised `timingPort`; the receiver
//! sends timing packets there and expects echoes back.

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hap::http::Http;
use plist::{Dictionary, Value};
use std::collections::VecDeque;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Frames per RTP packet, matching the capture pipeline.
pub const FRAMES_PER_PACKET: usize = 352;
/// Receiver buffering the sender asks for (pyatv uses 22050 + sample_rate).
const LATENCY_SAMPLES: u32 = 22_050 + 44_100;
/// How many sent packets to keep for retransmission requests.
const BACKLOG_PACKETS: usize = 512;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Hap(hap::PairError),
    Plist(String),
    Http { step: &'static str, status: u16 },
    Missing(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Hap(e) => write!(f, "{e}"),
            Error::Plist(m) => write!(f, "plist: {m}"),
            Error::Http { step, status } => write!(f, "{step} answered RTSP/HTTP {status}"),
            Error::Missing(field) => write!(f, "receiver reply had no {field}"),
        }
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
impl From<hap::PairError> for Error {
    fn from(e: hap::PairError) -> Self {
        Error::Hap(e)
    }
}

fn random_u32() -> u32 {
    let mut b = [0u8; 4];
    let _ = getrandom::fill(&mut b);
    u32::from_le_bytes(b)
}

fn random_32() -> [u8; 32] {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("os randomness");
    b
}

fn uuid_upper() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("os randomness");
    format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn to_bplist(value: &Value) -> Result<Vec<u8>, Error> {
    let mut buf = Vec::new();
    value
        .to_writer_binary(&mut buf)
        .map_err(|e| Error::Plist(e.to_string()))?;
    Ok(buf)
}

fn parse_bplist(bytes: &[u8]) -> Result<Value, Error> {
    plist::from_bytes(bytes).map_err(|e| Error::Plist(e.to_string()))
}

fn dict_int(d: &Dictionary, key: &str) -> Option<u64> {
    d.get(key).and_then(|v| v.as_unsigned_integer())
}

/// A live AirPlay 2 audio session.
pub struct Session {
    http: Http,
    host: String,
    uri: String,
    data_port: u16,
    audio: UdpSocket,
    // Sync/retransmit machinery: the control socket lives in its own thread.
    rtp_now: Arc<AtomicU32>,
    backlog: Arc<Mutex<VecDeque<(u16, Vec<u8>)>>>,
    // Keep-alive for the sync thread; dropping the session ends it.
    _stop: Arc<AtomicBool>,
    _control_thread: Option<thread::JoinHandle<()>>,
    timing_stop: Arc<AtomicBool>,
    timing_thread: Option<thread::JoinHandle<()>>,
    seq: u16,
    rtptime: u32,
    ssrc: u32,
    cipher: ChaCha20Poly1305,
    nonce: u64,
    pending: Vec<u8>,
    packets_sent: u64,
    /// Event channel port the receiver advertised.
    event_port: u64,
    /// The encrypted event-channel connection, kept open for the session.
    _event: Option<hap::http::Http>,
    /// Last time we sent the RTSP /feedback keep-alive.
    last_feedback: Instant,
    /// When the first audio packet went out; pacing is measured from here.
    stream_start: Option<Instant>,
    /// Frames pushed so far, for the pacing target.
    frames_pushed: u64,
    /// How far ahead of (negative) or behind (positive) real time we are.
    drift_ms: f32,
}

impl Session {
    /// Run the two SETUPs and RECORD over an already-encrypted channel.
    pub fn open(paired: hap::Paired, host: &str) -> Result<Session, Error> {
        let mut http = paired.http;
        let local_ip = http.local_ip()?;
        let session_number = 1_000 + (random_u32() % 90_000);
        let uri = format!("rtsp://{local_ip}/{session_number}");

        let timing = UdpSocket::bind("0.0.0.0:0")?;
        timing.set_read_timeout(Some(Duration::from_millis(250)))?;
        let control = UdpSocket::bind("0.0.0.0:0")?;
        control.set_read_timeout(Some(Duration::from_millis(250)))?;
        let timing_port = timing.local_addr()?.port();
        let control_port = control.local_addr()?.port();

        let timing_stop = Arc::new(AtomicBool::new(false));
        let timing_thread = {
            let stop = Arc::clone(&timing_stop);
            thread::spawn(move || {
                let mut buf = [0u8; 128];
                while !stop.load(Ordering::Relaxed) {
                    match timing.recv_from(&mut buf) {
                        Ok((n, peer)) => {
                            let now = raop::packet::ntp_parts(raop::packet::ntp_now());
                            if let Some(reply) = raop::packet::timing_reply(&buf[..n], now, now) {
                                let _ = timing.send_to(&reply, peer);
                            }
                        }
                        Err(_) => continue,
                    }
                }
            })
        };

        // ---- 1. base SETUP -------------------------------------------------
        let mut base = Dictionary::new();
        base.insert("deviceID".into(), Value::String("AA:BB:CC:DD:EE:FF".into()));
        base.insert("sessionUUID".into(), Value::String(uuid_upper()));
        base.insert("timingPort".into(), Value::Integer((timing_port as u64).into()));
        base.insert("timingProtocol".into(), Value::String("NTP".into()));
        base.insert("isMultiSelectAirPlay".into(), Value::Boolean(true));
        base.insert("groupContainsGroupLeader".into(), Value::Boolean(false));
        base.insert("macAddress".into(), Value::String("AA:BB:CC:DD:EE:FF".into()));
        base.insert("model".into(), Value::String("iPhone14,3".into()));
        base.insert("name".into(), Value::String("windows-airplay".into()));
        base.insert("osBuildVersion".into(), Value::String("22631".into()));
        base.insert("osName".into(), Value::String("Windows".into()));
        base.insert("osVersion".into(), Value::String("11.0".into()));
        base.insert("senderSupportsRelay".into(), Value::Boolean(false));
        base.insert("sourceVersion".into(), Value::String("690.7.1".into()));
        base.insert("statsCollectionEnabled".into(), Value::Boolean(false));
        let body = to_bplist(&Value::Dictionary(base))?;

        let resp = http.rtsp(
            "SETUP",
            &uri,
            &[("Content-Type", "application/x-apple-binary-plist")],
            &body,
        )?;
        if !(200..300).contains(&resp.status) {
            return Err(Error::Http {
                step: "base SETUP",
                status: resp.status,
            });
        }
        if let Some(session) = resp.header("Session") {
            http.set_session(session.split(';').next().unwrap_or(session).to_string());
        }
        let base_reply = parse_bplist(&resp.body).unwrap_or(Value::Boolean(false));
        let event_port = base_reply
            .as_dictionary()
            .and_then(|d| dict_int(d, "eventPort"))
            .unwrap_or(0);

        // ---- 1b. event channel ---------------------------------------------
        // pyatv opens a second, separately-encrypted connection to the
        // advertised event port (its own transient pair-setup, keys from
        // "Events-Salt"). Receivers appear to expect it before audio starts.
        // Off by default: on this firmware the second pair-setup stalls ~15 s
        // before AUDIO SETUP, which makes the sender unusable. We do not
        // consume events yet, so the channel buys nothing today — enable with
        // WA_EVENT=1 when that work lands.
        let want_event = std::env::var_os("WA_EVENT").is_some();
        let event_conn = if want_event && event_port != 0 {
            match hap::secure_connection(
                host,
                event_port as u16,
                b"Events-Salt",
                b"Events-Write-Encryption-Key",
                b"Events-Read-Encryption-Key",
            ) {
                Ok(conn) => Some(conn),
                Err(e) => {
                    if std::env::var_os("WA_HAP_DEBUG").is_some() {
                        eprintln!("event channel setup failed: {e}");
                    }
                    None
                }
            }
        } else {
            None
        };

        // ---- 2. audio stream SETUP ----------------------------------------
        let shk = random_32();
        let ssrc = session_number;
        let seq: u16 = (random_u32() & 0xFFFF) as u16;
        let rtptime = LATENCY_SAMPLES;

        let mut stream = Dictionary::new();
        stream.insert("audioFormat".into(), Value::Integer(0x800u64.into()));
        stream.insert("audioMode".into(), Value::String("default".into()));
        stream.insert("controlPort".into(), Value::Integer((control_port as u64).into()));
        stream.insert("ct".into(), Value::Integer(1u8.into())); // raw PCM
        stream.insert("isMedia".into(), Value::Boolean(true));
        stream.insert("latencyMax".into(), Value::Integer(88_200u64.into()));
        stream.insert("latencyMin".into(), Value::Integer(11_025u64.into()));
        stream.insert("shk".into(), Value::Data(shk.to_vec()));
        stream.insert("spf".into(), Value::Integer((FRAMES_PER_PACKET as u64).into()));
        stream.insert("sr".into(), Value::Integer(44_100u64.into()));
        stream.insert("type".into(), Value::Integer(0x60u64.into()));
        stream.insert("supportsDynamicStreamID".into(), Value::Boolean(false));
        stream.insert(
            "streamConnectionID".into(),
            Value::Integer((session_number as u64).into()),
        );
        let mut streams = Dictionary::new();
        streams.insert("streams".into(), Value::Array(vec![Value::Dictionary(stream)]));
        let body = to_bplist(&Value::Dictionary(streams))?;

        let mut headers: Vec<(&str, &str)> = vec![("Content-Type", "application/x-apple-binary-plist")];
        let session_header = http.session_id().map(str::to_string);
        if let Some(s) = &session_header {
            headers.push(("Session", s.as_str()));
        }
        let resp = http.rtsp("SETUP", &uri, &headers, &body)?;
        if !(200..300).contains(&resp.status) {
            return Err(Error::Http {
                step: "audio SETUP",
                status: resp.status,
            });
        }
        let reply = parse_bplist(&resp.body)?;
        let stream_reply = reply
            .as_dictionary()
            .and_then(|d| d.get("streams"))
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|v| v.as_dictionary())
            .ok_or(Error::Missing("streams[0] in the SETUP reply"))?;
        let data_port = dict_int(stream_reply, "dataPort").ok_or(Error::Missing("dataPort"))? as u16;
        // Where the receiver wants RTCP sync packets and retransmit requests.
        let remote_control_port = dict_int(stream_reply, "controlPort").unwrap_or(0) as u16;

        // ---- 3. RECORD + flush --------------------------------------------
        let mut record_headers: Vec<(&str, &str)> = Vec::new();
        if let Some(s) = &session_header {
            record_headers.push(("Session", s.as_str()));
        }
        let resp = http.rtsp("RECORD", &uri, &record_headers, &[])?;
        if !(200..300).contains(&resp.status) {
            return Err(Error::Http {
                step: "RECORD",
                status: resp.status,
            });
        }
        let rtp_info = format!("seq={seq};rtptime={rtptime}");
        let flush_headers: Vec<(&str, &str)> = match &session_header {
            Some(s) => vec![
                ("Range", "npt=0-"),
                ("Session", s.as_str()),
                ("RTP-Info", rtp_info.as_str()),
            ],
            None => vec![("Range", "npt=0-"), ("RTP-Info", rtp_info.as_str())],
        };
        let _ = http.rtsp("POST", "/flush", &flush_headers, &[]);

        // ---- 4. audio socket + sync/retransmit thread ---------------------
        let audio = UdpSocket::bind("0.0.0.0:0")?;
        audio.set_write_timeout(Some(Duration::from_millis(200)))?;

        // The receiver will not start playing until it gets periodic sync
        // packets on its control port; without them it buffers and stays
        // silent (this is the difference between "SETUP ok" and sound).
        let rtp_now = Arc::new(AtomicU32::new(rtptime));
        let backlog: Arc<Mutex<VecDeque<(u16, Vec<u8>)>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(BACKLOG_PACKETS)));
        let stop = Arc::new(AtomicBool::new(false));

        let control_thread = if remote_control_port != 0 {
            let rtp_now = Arc::clone(&rtp_now);
            let backlog = Arc::clone(&backlog);
            let stop = Arc::clone(&stop);
            let host = host.to_string();
            Some(thread::spawn(move || {
                control_loop(
                    control,
                    &host,
                    remote_control_port,
                    rtp_now,
                    backlog,
                    stop,
                )
            }))
        } else {
            None
        };

        Ok(Session {
            http,
            host: host.to_string(),
            uri,
            data_port,
            audio,
            rtp_now,
            backlog,
            _stop: stop,
            _control_thread: control_thread,
            timing_stop,
            timing_thread: Some(timing_thread),
            seq,
            rtptime,
            ssrc,
            cipher: ChaCha20Poly1305::new(Key::from_slice(&shk)),
            nonce: 0,
            pending: Vec::with_capacity(4096),
            packets_sent: 0,
            event_port,
            _event: event_conn,
            last_feedback: Instant::now() - Duration::from_secs(10),
            stream_start: None,
            frames_pushed: 0,
            drift_ms: 0.0,
        })
    }

    pub fn data_port(&self) -> u16 {
        self.data_port
    }

    /// Set the receiver's volume from a 0-100 slider position.
    ///
    /// AirPlay volume is dBFS: 0 dB is full scale, -30 dB is the bottom of
    /// the usable range and -144 dB is the mute sentinel (pyatv's
    /// `pct_to_dbfs` and this mapping agree).
    pub fn set_volume_percent(&mut self, pct: f32) -> Result<f32, Error> {
        let db = percent_to_db(pct);
        self.set_volume_db(db)?;
        Ok(db)
    }

    pub fn set_volume_db(&mut self, db: f32) -> Result<(), Error> {
        let uri = self.uri.clone();
        send_volume(&mut self.http, &uri, db)
    }

    /// Ask the receiver for `/info` and report the volume it advertises, if
    /// the reply carries one (HomePods do not always).
    pub fn read_volume_percent(&mut self) -> Option<f32> {
        read_volume(&mut self.http)
    }


    pub fn packets_sent(&self) -> u64 {
        self.packets_sent
    }

    /// Positive = we are behind real time, negative = ahead of it.
    pub fn drift_ms(&self) -> f32 {
        self.drift_ms
    }

    pub fn event_port(&self) -> u64 {
        self.event_port
    }

    /// Stream interleaved f32 stereo PCM at 44.1 kHz. Leftovers carry over.
    pub fn send_pcm(&mut self, samples: &[f32]) -> Result<(), Error> {
        // AirPlay's PCM is big-endian L16 — pyatv's `_to_audio_samples`
        // byteswaps on little-endian hosts for exactly this reason. Sending
        // native little-endian samples plays as loud static. WA_PCM_LE=1
        // forces little-endian for debugging only.
        let little_endian = std::env::var_os("WA_PCM_LE").is_some();
        pcm_to_wire(samples, little_endian, &mut self.pending);
        let packet_bytes = FRAMES_PER_PACKET * 2 * 2; // 352 frames, stereo, i16
        while self.pending.len() >= packet_bytes {
            let rest = self.pending.split_off(packet_bytes);
            let payload = std::mem::replace(&mut self.pending, rest);
            self.send_packet(&payload)?;
        }
        // pyatv keeps the session alive with an RTSP POST /feedback every
        // two seconds; receivers use it as a liveness signal.
        if self.last_feedback.elapsed() >= Duration::from_secs(2) {
            let _ = self.http.rtsp("POST", "/feedback", &[], &[]);
            self.last_feedback = Instant::now();
        }
        Ok(())
    }

    fn send_packet(&mut self, payload: &[u8]) -> Result<(), Error> {
        // Pace to wall clock: a sender that races ahead overruns the
        // receiver's buffer, one that lags starves it. Allow 100 ms of
        // lead, never more, and record the drift for the caller.
        let now = Instant::now();
        let start = *self.stream_start.get_or_insert(now);
        let ideal = start + Duration::from_secs_f64(self.frames_pushed as f64 / 44_100.0);
        if now + Duration::from_millis(100) < ideal {
            std::thread::sleep(ideal - now - Duration::from_millis(100));
        }
        self.drift_ms = match now.checked_duration_since(ideal) {
            Some(late) => late.as_secs_f32() * 1000.0,
            None => -(ideal.duration_since(now).as_secs_f32() * 1000.0),
        };

        let packet = build_audio_packet(
            &self.cipher,
            self.nonce,
            self.seq,
            self.rtptime,
            self.ssrc,
            self.packets_sent == 0,
            payload,
        );

        self.audio
            .send_to(&packet, (self.host.as_str(), self.data_port))?;
        if let Ok(mut b) = self.backlog.lock() {
            if b.len() == BACKLOG_PACKETS {
                b.pop_front();
            }
            b.push_back((self.seq, packet.clone()));
        }
        self.rtp_now.store(self.rtptime, Ordering::Relaxed);
        self.nonce += 1;
        self.seq = self.seq.wrapping_add(1);
        self.rtptime = self.rtptime.wrapping_add(FRAMES_PER_PACKET as u32);
        self.frames_pushed += FRAMES_PER_PACKET as u64;
        self.packets_sent += 1;
        Ok(())
    }

    /// TEARDOWN and stop the timing responder.
    pub fn close(mut self) {
        let session = self.http.session_id().map(str::to_string);
        let uri = self.uri.clone();
        let headers: Vec<(&str, &str)> = match &session {
            Some(s) => vec![("Session", s.as_str())],
            None => Vec::new(),
        };
        let _ = self.http.rtsp("TEARDOWN", &uri, &headers, &[]);
        self.timing_stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.timing_thread.take() {
            let _ = t.join();
        }
    }
}

/// Send RTCP sync packets once a second and answer retransmit requests.
///
/// The receiver uses the sync packets to decide when to release buffered
/// audio; a session that only sends RTP stays silent.
fn control_loop(
    socket: UdpSocket,
    host: &str,
    remote_control_port: u16,
    rtp_now: Arc<AtomicU32>,
    backlog: Arc<Mutex<VecDeque<(u16, Vec<u8>)>>>,
    stop: Arc<AtomicBool>,
) {
    let _ = socket.set_read_timeout(Some(Duration::from_millis(100)));
    let mut last_sync = Instant::now() - Duration::from_secs(5);
    let mut first = true;
    let mut buf = [0u8; 2048];

    while !stop.load(Ordering::Relaxed) {
        // Retransmit requests: 0x80 0x55, then lost seqno + count.
        if let Ok((n, peer)) = socket.recv_from(&mut buf) {
            if std::env::var_os("WA_HAP_DEBUG").is_some() {
                eprintln!("control rx: type=0x{:02x} len={n} from {peer}", buf[1] & 0x7F);
            }
            if n >= 8 && (buf[1] & 0x7F) == 0x55 {
                let lost_seq = u16::from_be_bytes([buf[4], buf[5]]);
                let count = u16::from_be_bytes([buf[6], buf[7]]);
                if std::env::var_os("WA_HAP_DEBUG").is_some() {
                    eprintln!("retransmit request: seq {lost_seq} x{count} from {peer}");
                }
                if let Ok(backlog) = backlog.lock() {
                    for i in 0..count {
                        let want = lost_seq.wrapping_add(i);
                        if let Some((_, packet)) = backlog.iter().find(|(s, _)| *s == want) {
                            let mut resp = Vec::with_capacity(4 + packet.len());
                            resp.extend_from_slice(&[0x80, 0xD6]);
                            resp.extend_from_slice(&packet[2..4]);
                            resp.extend_from_slice(packet);
                            let _ = socket.send_to(&resp, peer);
                        }
                    }
                }
            }
        }

        if last_sync.elapsed() >= Duration::from_secs(1) {
            let rtp = rtp_now.load(Ordering::Relaxed);
            let (sec, frac) = raop::packet::ntp_parts(raop::packet::ntp_now());
            let packet =
                raop::packet::sync_packet(first, rtp.wrapping_sub(LATENCY_SAMPLES), sec, frac, rtp);
            let _ = socket.send_to(&packet, (host, remote_control_port));
            if std::env::var_os("WA_HAP_DEBUG").is_some() {
                eprintln!("sync -> {host}:{remote_control_port} rtp={rtp}");
            }
            first = false;
            last_sync = Instant::now();
        }
    }
}

/// Build one AirPlay 2 audio packet:
/// `RTP header | ChaCha20-Poly1305 ciphertext+tag | last 8 bytes of the nonce`.
///
/// The AAD is the header's timestamp+ssrc (`header[4..12]`), the nonce is
/// four zero bytes followed by the 8-byte little-endian counter, and the
/// first packet of a stream carries payload type `0xE0` instead of `0x60`.
fn build_audio_packet(
    cipher: &ChaCha20Poly1305,
    nonce: u64,
    seq: u16,
    rtptime: u32,
    ssrc: u32,
    first: bool,
    payload: &[u8],
) -> Vec<u8> {
    let mut header = [0u8; 12];
    header[0] = 0x80;
    header[1] = if first { 0xE0 } else { 0x60 };
    header[2..4].copy_from_slice(&seq.to_be_bytes());
    header[4..8].copy_from_slice(&rtptime.to_be_bytes());
    header[8..12].copy_from_slice(&ssrc.to_be_bytes());

    let mut nonce_bytes = [0u8; 12];
    nonce_bytes[4..].copy_from_slice(&nonce.to_le_bytes());

    let mut buf = payload.to_vec();
    let tag = cipher
        .encrypt_in_place_detached(
            Nonce::from_slice(&nonce_bytes),
            &header[4..12],
            &mut buf,
        )
        .expect("in-place encryption cannot fail");

    let mut packet = Vec::with_capacity(12 + buf.len() + 16 + 8);
    packet.extend_from_slice(&header);
    packet.extend_from_slice(&buf);
    packet.extend_from_slice(&tag);
    packet.extend_from_slice(&nonce_bytes[4..12]);
    packet
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cipher() -> ChaCha20Poly1305 {
        ChaCha20Poly1305::new(Key::from_slice(&[9u8; 32]))
    }

    #[test]
    fn audio_packet_layout_and_header_fields() {
        let payload = vec![0x22u8; FRAMES_PER_PACKET * 4];
        let packet = build_audio_packet(&cipher(), 0, 0x1234, 66_150, 0x00AB_CDEF, true, &payload);

        // header + ciphertext + tag + 8-byte nonce suffix
        assert_eq!(packet.len(), 12 + payload.len() + 16 + 8);
        assert_eq!(packet[0], 0x80);
        assert_eq!(packet[1], 0xE0, "first packet carries 0xE0");
        assert_eq!(&packet[2..4], &0x1234u16.to_be_bytes());
        assert_eq!(&packet[4..8], &66_150u32.to_be_bytes());
        assert_eq!(&packet[8..12], &0x00AB_CDEFu32.to_be_bytes());
        // nonce suffix is the counter, little-endian, all zero for the first
        assert_eq!(&packet[packet.len() - 8..], &[0u8; 8]);
    }

    #[test]
    fn subsequent_packets_use_0x60_and_carry_the_counter() {
        let first = build_audio_packet(&cipher(), 0, 1, 100, 7, false, &[0u8; 8]);
        assert_eq!(first[1], 0x60);
        let second = build_audio_packet(&cipher(), 5, 2, 452, 7, false, &[0u8; 8]);
        let mut expected = [0u8; 8];
        expected[..].copy_from_slice(&5u64.to_le_bytes());
        assert_eq!(&second[second.len() - 8..], &expected);
        assert_ne!(first, second, "different nonces must give different packets");
    }

    #[test]
    fn pcm_is_big_endian_by_default() {
        let mut wire = Vec::new();
        pcm_to_wire(&[0.5, -0.5, 0.0], false, &mut wire);
        assert_eq!(wire, vec![0x40, 0x00, 0xC0, 0x00, 0x00, 0x00]);

        let mut le = Vec::new();
        pcm_to_wire(&[0.5, -0.5, 0.0], true, &mut le);
        assert_eq!(le, vec![0x00, 0x40, 0x00, 0xC0, 0x00, 0x00]);
    }

    #[test]
    fn payload_is_actually_encrypted() {
        let payload = vec![0u8; 64];
        let packet = build_audio_packet(&cipher(), 0, 1, 1, 1, false, &payload);
        let body = &packet[12..12 + payload.len()];
        assert!(body.iter().any(|b| *b != 0), "ciphertext must not be plaintext");
    }
}

/// Convert interleaved f32 samples to 16-bit PCM, big-endian unless asked
/// otherwise (see the note in `send_pcm`).
fn pcm_to_wire(samples: &[f32], little_endian: bool, out: &mut Vec<u8>) {
    out.reserve(samples.len() * 2);
    for s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        if little_endian {
            out.extend_from_slice(&v.to_le_bytes());
        } else {
            out.extend_from_slice(&v.to_be_bytes());
        }
    }
}

/// 0-100 slider position to AirPlay dBFS.
fn percent_to_db(pct: f32) -> f32 {
    let pct = pct.clamp(0.0, 100.0);
    if pct <= 0.0 {
        -144.0
    } else {
        -30.0 * (1.0 - pct / 100.0)
    }
}

/// Inverse of [`percent_to_db`], for reflecting a receiver-reported level.
fn db_to_percent(db: f32) -> f32 {
    if db <= -144.0 {
        0.0
    } else {
        (1.0 - db.clamp(-30.0, 0.0) / -30.0) * 100.0
    }
}

#[cfg(test)]
mod volume_tests {
    use super::*;

    #[test]
    fn percent_to_db_matches_airplay_and_pyatv() {
        assert_eq!(percent_to_db(0.0), -144.0);
        assert!((percent_to_db(100.0) - 0.0).abs() < 1e-6);
        assert!((percent_to_db(50.0) + 15.0).abs() < 1e-6);
        assert!((percent_to_db(25.0) + 22.5).abs() < 1e-6);
    }

    #[test]
    fn volume_round_trips() {
        for pct in [5.0f32, 25.0, 50.0, 100.0] {
            let back = db_to_percent(percent_to_db(pct));
            assert!((back - pct).abs() < 0.001, "{pct} -> {back}");
        }
        assert_eq!(db_to_percent(-144.0), 0.0);
    }
}

fn send_volume(http: &mut hap::http::Http, uri: &str, db: f32) -> Result<(), Error> {
    let body = format!("volume: {db:.6}
");
    let resp = http.rtsp(
        "SET_PARAMETER",
        uri,
        &[("Content-Type", "text/parameters")],
        body.as_bytes(),
    )?;
    if !(200..300).contains(&resp.status) {
        return Err(Error::Http {
            step: "SET_PARAMETER volume",
            status: resp.status,
        });
    }
    Ok(())
}

fn read_volume(http: &mut hap::http::Http) -> Option<f32> {
    let resp = http
        .get(
            "/info",
            &[
                ("User-Agent", "AirPlay/320.20"),
                ("Connection", "keep-alive"),
                ("X-Apple-HKP", "4"),
                ("X-Apple-Device-ID", "AA:BB:CC:DD:EE:FF"),
            ],
        )
        .ok()?;
    if !(200..300).contains(&resp.status) {
        return None;
    }
    let value = parse_bplist(&resp.body).ok()?;
    let dict = value.as_dictionary()?;
    let db = dict.get("volume").and_then(|v| v.as_real()).or_else(|| {
        dict.get("volume")
            .and_then(|v| v.as_unsigned_integer())
            .map(|v| v as f64)
    })?;
    Some(db_to_percent(db as f32))
}
