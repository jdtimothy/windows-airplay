//! engine — the state machine the tray popup drives.
//!
//! The UI (see `docs/DESIGN.md`) talks only to this crate: it lists
//! receivers, selects one, connects/disconnects, and sets volume.
//! Discovery I/O and the AirPlay session are plugged in behind these
//! calls in later milestones; the state transitions and the volume
//! maths are real today and unit-tested.

use airplay_core::Receiver;

/// Convert a linear UI slider (0.0–1.0) to AirPlay's volume scale.
///
/// AirPlay volume is in decibels: 0 dB = full, -30 dB = the bottom of the
/// usable range, and -144 dB is the protocol's mute sentinel.
pub fn slider_to_db(slider: f32) -> f32 {
    let s = slider.clamp(0.0, 1.0);
    if s <= 0.0 {
        -144.0
    } else {
        -30.0 * (1.0 - s)
    }
}

/// Inverse of [`slider_to_db`] for reflecting receiver-reported volume.
pub fn db_to_slider(db: f32) -> f32 {
    if db <= -144.0 {
        0.0
    } else {
        (1.0 - (db.clamp(-30.0, 0.0) / -30.0)).clamp(0.0, 1.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineState {
    /// No discovery yet (app just started).
    Idle,
    /// Discovery running, no stream.
    Ready,
    /// Pairing / SETUP in progress against the selected receiver.
    Connecting,
    /// System audio is flowing to the selected receiver.
    Streaming,
    /// Last operation failed; message kept for the popup.
    Failed,
}

#[derive(Debug)]
pub enum EngineError {
    NoReceiverSelected,
    ReceiverNotFound(String),
    WrongState(&'static str),
    Session(String),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineError::NoReceiverSelected => write!(f, "no speaker selected"),
            EngineError::ReceiverNotFound(n) => write!(f, "speaker not found: {n}"),
            EngineError::WrongState(s) => write!(f, "cannot do that while {s}"),
            EngineError::Session(m) => write!(f, "session error: {m}"),
        }
    }
}
impl std::error::Error for EngineError {}

pub struct Engine {
    state: EngineState,
    receivers: Vec<Receiver>,
    selected: Option<usize>,
    /// Linear slider value, 0.0–1.0 (the popup's source of truth).
    volume: f32,
    last_error: Option<String>,
}

impl Default for Engine {
    fn default() -> Self {
        Engine::new()
    }
}

impl Engine {
    pub fn new() -> Engine {
        Engine {
            state: EngineState::Idle,
            receivers: Vec::new(),
            selected: None,
            volume: 0.7,
            last_error: None,
        }
    }

    pub fn state(&self) -> EngineState {
        self.state
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Discovery is running (idempotent — the popup calls this on open).
    pub fn start_discovery(&mut self) {
        if self.state == EngineState::Idle {
            self.state = EngineState::Ready;
        }
    }

    /// Replace the receiver list (discovery feeds this). Selection is
    /// preserved by name across refreshes when possible.
    pub fn set_receivers(&mut self, receivers: Vec<Receiver>) {
        let selected_name = self.selected_receiver().map(|r| r.name.clone());
        self.receivers = receivers;
        self.selected = selected_name.and_then(|n| {
            self.receivers.iter().position(|r| r.name == n)
        });
    }

    pub fn receivers(&self) -> &[Receiver] {
        &self.receivers
    }

    pub fn select(&mut self, name: &str) -> Result<(), EngineError> {
        match self.receivers.iter().position(|r| r.name == name) {
            Some(i) => {
                self.selected = Some(i);
                Ok(())
            }
            None => Err(EngineError::ReceiverNotFound(name.to_string())),
        }
    }

    pub fn selected_receiver(&self) -> Option<&Receiver> {
        self.selected.and_then(|i| self.receivers.get(i))
    }

    /// Begin connecting to the selected receiver.
    ///
    /// The engine owns state only: the caller (CLI or tray) performs the real
    /// work — HAP transient pair-setup, encrypted RTSP SETUP and the audio
    /// thread — and reports back through [`mark_streaming`](Self::mark_streaming)
    /// or [`fail`](Self::fail).
    pub fn connect(&mut self) -> Result<(), EngineError> {
        if self.state == EngineState::Streaming || self.state == EngineState::Connecting {
            return Err(EngineError::WrongState("already connecting or streaming"));
        }
        self.selected_receiver()
            .ok_or(EngineError::NoReceiverSelected)?;
        self.state = EngineState::Connecting;
        self.last_error = None;
        Ok(())
    }

    /// The session is up and audio is flowing.
    pub fn mark_streaming(&mut self) {
        self.state = EngineState::Streaming;
        self.last_error = None;
    }

    /// The last operation failed; keep the message for the popup.
    pub fn fail(&mut self, message: impl Into<String>) {
        self.state = EngineState::Failed;
        self.last_error = Some(message.into());
    }

    pub fn disconnect(&mut self) {
        if self.state == EngineState::Streaming || self.state == EngineState::Connecting {
            self.state = EngineState::Ready;
            self.last_error = None;
        }
    }

    pub fn set_volume(&mut self, slider: f32) {
        self.volume = slider.clamp(0.0, 1.0);
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    /// The volume as it will be sent to the receiver.
    pub fn volume_db(&self) -> f32 {
        slider_to_db(self.volume)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn receiver(name: &str) -> Receiver {
        Receiver::from_txt(name, "192.168.1.50", 7000, &HashMap::new())
    }

    #[test]
    fn volume_endpoints() {
        assert_eq!(slider_to_db(0.0), -144.0);
        assert_eq!(slider_to_db(1.0), 0.0);
        assert_eq!(slider_to_db(0.5), -15.0);
    }

    #[test]
    fn volume_round_trips() {
        for v in [0.1f32, 0.25, 0.7, 1.0] {
            assert!((db_to_slider(slider_to_db(v)) - v).abs() < 0.001);
        }
        assert_eq!(db_to_slider(-144.0), 0.0);
    }

    #[test]
    fn select_and_missing_receiver() {
        let mut e = Engine::new();
        e.set_receivers(vec![receiver("Desk Right"), receiver("Kitchen")]);
        assert!(e.select("Kitchen").is_ok());
        assert_eq!(e.selected_receiver().unwrap().name, "Kitchen");
        assert!(e.select("Nope").is_err());
    }

    #[test]
    fn selection_survives_refresh_by_name() {
        let mut e = Engine::new();
        e.set_receivers(vec![receiver("Desk Right"), receiver("Kitchen")]);
        e.select("Kitchen").unwrap();
        e.set_receivers(vec![receiver("Kitchen"), receiver("Desk Right")]);
        assert_eq!(e.selected_receiver().unwrap().name, "Kitchen");
    }

    #[test]
    fn connect_requires_selection_then_moves_to_connecting() {
        let mut e = Engine::new();
        assert!(matches!(
            e.connect(),
            Err(EngineError::NoReceiverSelected)
        ));
        e.set_receivers(vec![receiver("Desk Right")]);
        e.select("Desk Right").unwrap();
        assert!(e.connect().is_ok());
        assert_eq!(e.state(), EngineState::Connecting);
        assert!(matches!(e.connect(), Err(EngineError::WrongState(_))));

        e.mark_streaming();
        assert_eq!(e.state(), EngineState::Streaming);
        e.disconnect();
        assert_eq!(e.state(), EngineState::Ready);
    }

    #[test]
    fn failure_keeps_the_message() {
        let mut e = Engine::new();
        e.set_receivers(vec![receiver("Desk Right")]);
        e.select("Desk Right").unwrap();
        e.connect().unwrap();
        e.fail("receiver refused SETUP");
        assert_eq!(e.state(), EngineState::Failed);
        assert_eq!(e.last_error(), Some("receiver refused SETUP"));
    }
}
