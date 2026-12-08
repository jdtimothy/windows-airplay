//! session — the pairing / session scaffold for Step 2 (Pairing).
//!
//! Everything protocol-*shaped* here is pure and unit-tested on any
//! OS: the step order for a transient HAP session, the state machine
//! that walks it, and the parser for the volume a receiver reports.
//! The one I/O piece is [`TcpProbeTransport`], a std-only reachability
//! probe: it proves a receiver answers on its AirPlay port, then
//! stops at pair-setup with an explicit not-wired error.
//!
//! Why it stops there: the licence-clean AirPlay 2 client chosen in
//! `docs/PAIRING.md` (the `jburnhams/airplay2-rs` line, MIT OR
//! Apache-2.0) is HomePod-unverified and does not yet compile off the
//! shelf, so it has not been taken as a dependency. When it lands it
//! goes in its own crate behind a feature and implements
//! [`PairTransport`]; this module's states and plan do not change.
//!
//! Protocol facts cited here (transient pair-setup → pair-verify →
//! encrypted RTSP → SETUP; volume as a `volume: <dB>` parameter body)
//! follow pyatv's published protocol documentation and the chosen
//! crate's public API, per the sourcing rule in `AGENTS.md`.

use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::Receiver;

/// How v1 pairs. HomePods accept *transient* HAP pairing for
/// audio-only sending: no PIN, no stored credentials (pyatv protocol
/// docs; README "AirPlay 2 caveats"). Persistent PIN pairing is kept
/// as a named variant so the plan can refuse it explicitly rather
/// than silently doing something else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingMode {
    Transient,
    PinPersistent,
}

/// One step of bringing a session up, in wire order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStep {
    /// TCP connection to the receiver's AirPlay port.
    ReachReceiver,
    /// HAP pair-setup (transient for v1): SRP-6a exchange that yields
    /// the shared secret, without creating a stored pairing.
    PairSetup,
    /// HAP pair-verify: derives the session keys the control channel
    /// is encrypted with (ChaCha20-Poly1305 framing from here on).
    PairVerify,
    /// Encrypted RTSP session is open on the control channel.
    EncryptedRtsp,
    /// RTSP SETUP for the realtime stream, with PTP timing negotiated
    /// (HomePod OS 27 receivers answer under PTP, not NTP — see
    /// `docs/RESEARCH.md`).
    SetupPtp,
    /// Read the receiver's current volume (RTSP GET_PARAMETER
    /// `volume`) — part of the Step 2 exit test.
    ReadVolume,
}

impl SessionStep {
    /// The full v1 step sequence, in order.
    pub const PLAN: [SessionStep; 6] = [
        SessionStep::ReachReceiver,
        SessionStep::PairSetup,
        SessionStep::PairVerify,
        SessionStep::EncryptedRtsp,
        SessionStep::SetupPtp,
        SessionStep::ReadVolume,
    ];
}

/// Where a pairing/session attempt currently is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// No attempt yet.
    Idle,
    /// Working through the plan; the payload is the step in progress.
    InProgress(SessionStep),
    /// Paired and idle: encrypted session up, SETUP done, volume read.
    /// This is the state the Step 2 exit test holds for 60 s.
    PairedIdle,
    /// The attempt failed; see [`SessionError`].
    Failed,
    /// Session closed cleanly.
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    /// No receiver matched / none was discovered.
    ReceiverNotFound(String),
    /// The receiver's AirPlay port did not answer in time.
    Unreachable { host: String, port: u16, reason: String },
    /// A step was attempted out of order.
    WrongStep { expected: SessionStep, got: SessionStep },
    /// The step is understood and planned, but the protocol that
    /// performs it is not wired into this build yet.
    NotWired { step: SessionStep, detail: String },
    /// v1 does not do this pairing mode.
    UnsupportedMode(PairingMode),
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionError::ReceiverNotFound(n) => write!(f, "receiver not found: {n}"),
            SessionError::Unreachable { host, port, reason } => {
                write!(f, "receiver at {host}:{port} is not reachable: {reason}")
            }
            SessionError::WrongStep { expected, got } => {
                write!(f, "session step out of order: expected {expected:?}, got {got:?}")
            }
            SessionError::NotWired { step, detail } => {
                write!(f, "{step:?} is not wired in this build yet: {detail}")
            }
            SessionError::UnsupportedMode(m) => {
                write!(f, "pairing mode {m:?} is not supported in v1 (transient only)")
            }
        }
    }
}
impl std::error::Error for SessionError {}

/// The transport the session machine drives. The scaffold ships
/// [`TcpProbeTransport`]; the real AirPlay client (see module docs)
/// will implement the same trait, so the machine and its tests do not
/// change when the protocol lands.
pub trait PairTransport {
    /// Perform one step against the receiver. `Ok(volume_db)` is only
    /// meaningful for [`SessionStep::ReadVolume`].
    fn perform(&mut self, step: SessionStep, receiver: &Receiver) -> Result<Option<f32>, SessionError>;
}

/// A pairing/session attempt against one receiver: a validated walk
/// through [`SessionStep::PLAN`]. Steps must complete in order; a
/// failure parks the machine in [`SessionState::Failed`] with the
/// error kept for the UI/CLI to show.
pub struct PairSession {
    receiver: Receiver,
    mode: PairingMode,
    state: SessionState,
    next_step: usize,
    volume_db: Option<f32>,
    last_error: Option<SessionError>,
}

impl PairSession {
    pub fn new(receiver: Receiver, mode: PairingMode) -> PairSession {
        PairSession {
            receiver,
            mode,
            state: SessionState::Idle,
            next_step: 0,
            volume_db: None,
            last_error: None,
        }
    }

    pub fn state(&self) -> SessionState {
        self.state
    }

    pub fn receiver(&self) -> &Receiver {
        &self.receiver
    }

    /// Receiver-reported volume in dB, once ReadVolume has run.
    pub fn volume_db(&self) -> Option<f32> {
        self.volume_db
    }

    pub fn last_error(&self) -> Option<&SessionError> {
        self.last_error.as_ref()
    }

    /// The step the machine will perform next, if any remain.
    pub fn pending_step(&self) -> Option<SessionStep> {
        SessionStep::PLAN.get(self.next_step).copied()
    }

    /// Run the next planned step through `transport`.
    pub fn advance(&mut self, transport: &mut dyn PairTransport) -> Result<SessionState, SessionError> {
        if self.mode != PairingMode::Transient {
            return Err(self.fail(SessionError::UnsupportedMode(self.mode)));
        }
        let step = match self.pending_step() {
            Some(s) => s,
            None => return Ok(self.state), // already PairedIdle
        };
        self.state = SessionState::InProgress(step);
        match transport.perform(step, &self.receiver) {
            Ok(volume) => {
                if step == SessionStep::ReadVolume {
                    self.volume_db = volume;
                }
                self.next_step += 1;
                match self.pending_step() {
                    None => self.state = SessionState::PairedIdle,
                    Some(next) => self.state = SessionState::InProgress(next),
                }
                Ok(self.state)
            }
            Err(e) => Err(self.fail(e)),
        }
    }

    /// Run steps until the plan completes or one fails.
    pub fn run_to_completion(&mut self, transport: &mut dyn PairTransport) -> Result<SessionState, SessionError> {
        while self.pending_step().is_some() {
            self.advance(transport)?;
        }
        Ok(self.state)
    }

    pub fn close(&mut self) {
        if self.state == SessionState::PairedIdle || self.state == SessionState::Failed {
            self.state = SessionState::Closed;
        }
    }

    fn fail(&mut self, e: SessionError) -> SessionError {
        self.state = SessionState::Failed;
        self.last_error = Some(e.clone());
        e
    }
}

/// Parse the volume out of an RTSP GET_PARAMETER response body.
///
/// The receiver answers a `volume` parameter request with a text body
/// of `key: value` lines, volume in AirPlay's dB scale (0 = full,
/// -30 = bottom of the usable range, -144 = mute sentinel — the same
/// scale `engine::slider_to_db` produces). Unknown lines are ignored;
/// a body with no parseable volume yields `None`, never a panic.
pub fn parse_volume_db(body: &str) -> Option<f32> {
    for line in body.lines() {
        // Keep scanning on lines that are not `key: value` at all.
        let Some((key, value)) = line.split_once(':') else { continue };
        if key.trim().eq_ignore_ascii_case("volume") {
            return value.trim().parse::<f32>().ok();
        }
    }
    None
}

/// Std-only probe transport: proves reachability, then stops.
///
/// [`SessionStep::ReachReceiver`] is a real TCP connect (bounded by
/// `timeout`). Every later step returns
/// [`SessionError::NotWired`] — deliberately: performing HAP
/// pair-setup with a half-wired client would be worse than an honest
/// stop, and `docs/PAIRING.md` records what has to land first.
pub struct TcpProbeTransport {
    pub timeout: Duration,
}

impl TcpProbeTransport {
    pub fn new(timeout: Duration) -> TcpProbeTransport {
        TcpProbeTransport { timeout }
    }
}

impl PairTransport for TcpProbeTransport {
    fn perform(&mut self, step: SessionStep, receiver: &Receiver) -> Result<Option<f32>, SessionError> {
        match step {
            SessionStep::ReachReceiver => {
                let addr = format!("{}:{}", receiver.host, receiver.port);
                let sock: SocketAddr = addr
                    .to_socket_addrs()
                    .map_err(|e| unreachable(receiver, e))?
                    .next()
                    .ok_or_else(|| unreachable(receiver, io::Error::new(io::ErrorKind::NotFound, "host resolved to no address")))?;
                TcpStream::connect_timeout(&sock, self.timeout)
                    .map_err(|e| unreachable(receiver, e))?;
                Ok(None)
            }
            other => Err(SessionError::NotWired {
                step: other,
                detail: "the AirPlay 2 client crate is evaluated in docs/PAIRING.md but not \
                         yet a dependency; pairing against a real receiver is the pending \
                         hardware step"
                    .to_string(),
            }),
        }
    }
}

fn unreachable(receiver: &Receiver, e: io::Error) -> SessionError {
    SessionError::Unreachable {
        host: receiver.host.clone(),
        port: receiver.port,
        reason: e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn receiver() -> Receiver {
        Receiver::from_txt("Desk Right", "192.168.1.50", 7000, &HashMap::new())
    }

    /// Transport that succeeds at every step and reports -12 dB.
    struct OkTransport;
    impl PairTransport for OkTransport {
        fn perform(&mut self, step: SessionStep, _r: &Receiver) -> Result<Option<f32>, SessionError> {
            Ok(if step == SessionStep::ReadVolume { Some(-12.0) } else { None })
        }
    }

    /// Transport that fails at a chosen step.
    struct FailAt(SessionStep);
    impl PairTransport for FailAt {
        fn perform(&mut self, step: SessionStep, _r: &Receiver) -> Result<Option<f32>, SessionError> {
            if step == self.0 {
                Err(SessionError::NotWired { step, detail: "test double".into() })
            } else {
                Ok(None)
            }
        }
    }

    #[test]
    fn plan_is_the_documented_wire_order() {
        assert_eq!(SessionStep::PLAN[0], SessionStep::ReachReceiver);
        assert_eq!(SessionStep::PLAN[1], SessionStep::PairSetup);
        assert_eq!(SessionStep::PLAN[2], SessionStep::PairVerify);
        assert_eq!(SessionStep::PLAN[5], SessionStep::ReadVolume);
    }

    #[test]
    fn full_walk_reaches_paired_idle_with_volume() {
        let mut s = PairSession::new(receiver(), PairingMode::Transient);
        assert_eq!(s.state(), SessionState::Idle);
        assert_eq!(s.run_to_completion(&mut OkTransport).unwrap(), SessionState::PairedIdle);
        assert_eq!(s.volume_db(), Some(-12.0));
        s.close();
        assert_eq!(s.state(), SessionState::Closed);
    }

    #[test]
    fn failure_parks_machine_and_keeps_error() {
        let mut s = PairSession::new(receiver(), PairingMode::Transient);
        let err = s.run_to_completion(&mut FailAt(SessionStep::PairVerify)).unwrap_err();
        assert!(matches!(err, SessionError::NotWired { step: SessionStep::PairVerify, .. }));
        assert_eq!(s.state(), SessionState::Failed);
        assert_eq!(s.pending_step(), Some(SessionStep::PairVerify));
        assert!(s.last_error().is_some());
    }

    #[test]
    fn pin_mode_is_refused_explicitly() {
        let mut s = PairSession::new(receiver(), PairingMode::PinPersistent);
        assert!(matches!(
            s.advance(&mut OkTransport),
            Err(SessionError::UnsupportedMode(PairingMode::PinPersistent))
        ));
        assert_eq!(s.state(), SessionState::Failed);
    }

    #[test]
    fn volume_parses_from_parameter_body() {
        assert_eq!(parse_volume_db("volume: -12.500000\r\n"), Some(-12.5));
        assert_eq!(parse_volume_db("volume: -144.000000\r\n"), Some(-144.0));
        // Other parameters may precede it.
        assert_eq!(parse_volume_db("progress: 1/2/3\r\nvolume: -3.25\r\n"), Some(-3.25));
        assert_eq!(parse_volume_db("progress: 1/2/3\r\n"), None);
        assert_eq!(parse_volume_db("volume: loud\r\n"), None);
        assert_eq!(parse_volume_db(""), None);
    }

    #[test]
    fn probe_reaches_loopback_and_stops_at_pair_setup() {
        // A listener on an ephemeral loopback port stands in for a
        // receiver: ReachReceiver must succeed, PairSetup must be the
        // honest NotWired stop.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let r = Receiver::from_txt("Loopback", "127.0.0.1", port, &HashMap::new());
        let mut s = PairSession::new(r, PairingMode::Transient);
        let mut t = TcpProbeTransport::new(Duration::from_secs(2));
        assert_eq!(s.advance(&mut t).unwrap(), SessionState::InProgress(SessionStep::PairSetup));
        assert!(matches!(
            s.advance(&mut t),
            Err(SessionError::NotWired { step: SessionStep::PairSetup, .. })
        ));
    }

    #[test]
    fn probe_reports_unreachable_cleanly() {
        // Bind then drop a listener to get a port nothing answers on.
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let r = Receiver::from_txt("Nowhere", "127.0.0.1", port, &HashMap::new());
        let mut s = PairSession::new(r, PairingMode::Transient);
        let mut t = TcpProbeTransport::new(Duration::from_millis(500));
        assert!(matches!(
            s.advance(&mut t),
            Err(SessionError::Unreachable { .. })
        ));
        assert_eq!(s.state(), SessionState::Failed);
    }
}
