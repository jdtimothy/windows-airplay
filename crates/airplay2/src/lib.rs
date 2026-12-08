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
    /// Event channel port the receiver advertised (not used yet).
    event_port: u64,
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
        })
    }

    pub fn data_port(&self) -> u16 {
        self.data_port
    }

    pub fn packets_sent(&self) -> u64 {
        self.packets_sent
    }

    pub fn event_port(&self) -> u64 {
        self.event_port
    }

    /// Stream interleaved f32 stereo PCM at 44.1 kHz. Leftovers carry over.
    pub fn send_pcm(&mut self, samples: &[f32]) -> Result<(), Error> {
        for s in samples {
            let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            self.pending.extend_from_slice(&v.to_le_bytes()); // AirPlay wants little-endian
        }
        let packet_bytes = FRAMES_PER_PACKET * 2 * 2; // 352 frames, stereo, i16
        while self.pending.len() >= packet_bytes {
            let rest = self.pending.split_off(packet_bytes);
            let payload = std::mem::replace(&mut self.pending, rest);
            self.send_packet(&payload)?;
        }
        Ok(())
    }

    fn send_packet(&mut self, payload: &[u8]) -> Result<(), Error> {
        let mut header = [0u8; 12];
        header[0] = 0x80;
        header[1] = if self.packets_sent == 0 { 0xE0 } else { 0x60 };
        header[2..4].copy_from_slice(&self.seq.to_be_bytes());
        header[4..8].copy_from_slice(&self.rtptime.to_be_bytes());
        header[8..12].copy_from_slice(&self.ssrc.to_be_bytes());

        // Nonce: 4 zero bytes + 8-byte LE counter, AAD = timestamp|ssrc.
        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[4..].copy_from_slice(&self.nonce.to_le_bytes());
        let mut buf = payload.to_vec();
        let tag = self
            .cipher
            .encrypt_in_place_detached(
                Nonce::from_slice(&nonce_bytes),
                &header[4..12],
                &mut buf,
            )
            .expect("in-place encryption cannot fail");

        let mut packet = Vec::with_capacity(12 + buf.len() + 8);
        packet.extend_from_slice(&header);
        packet.extend_from_slice(&buf);
        packet.extend_from_slice(&tag);
        packet.extend_from_slice(&nonce_bytes[4..12]);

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
