//! discovery — find AirPlay receivers on the LAN.
//!
//! Browses `_airplay._tcp.local.` with `mdns-sd` (pure Rust, so it does not
//! require Apple's Bonjour service on the PC) and converts each resolved
//! service into [`airplay_core::Receiver`], which parses the TXT records —
//! including the compound `gid` that HomePod OS 27 introduced.
//!
//! Browse only, no state: call [`browse`] for a snapshot. The engine/tray
//! app keeps its own long-lived browser and feeds the result through
//! `Engine::set_receivers`.
//!
//! `_raop._tcp.local.` (the AirPlay 1 service) is deliberately not browsed:
//! HomePod OS 27 no longer renders legacy RAOP audio (README, Caveats).

use airplay_core::Receiver;
use mdns_sd::{ServiceDaemon, ServiceEvent};
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

/// The DNS-SD service type AirPlay 2 receivers advertise.
pub const AIRPLAY_SERVICE: &str = "_airplay._tcp.local.";

#[derive(Debug)]
pub enum DiscoveryError {
    /// The mDNS daemon could not start (no network, sockets blocked).
    Daemon(String),
    /// The browse could not be registered.
    Browse(String),
}

impl std::fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DiscoveryError::Daemon(m) => write!(f, "mDNS daemon unavailable: {m}"),
            DiscoveryError::Browse(m) => write!(f, "could not browse {AIRPLAY_SERVICE}: {m}"),
        }
    }
}
impl std::error::Error for DiscoveryError {}

/// Browse for `timeout` and return every receiver resolved in that window.
///
/// Results are sorted by name so repeated runs are diffable. A receiver
/// that answers more than once (mDNS is chatty) is collapsed by fullname.
pub fn browse(timeout: Duration) -> Result<Vec<Receiver>, DiscoveryError> {
    let daemon = ServiceDaemon::new().map_err(|e| DiscoveryError::Daemon(e.to_string()))?;
    let events = daemon
        .browse(AIRPLAY_SERVICE)
        .map_err(|e| DiscoveryError::Browse(e.to_string()))?;

    let deadline = Instant::now() + timeout;
    let mut found: BTreeMap<String, Receiver> = BTreeMap::new();

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match events.recv_timeout(remaining) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                if let Some(r) = receiver_from_resolved(&info) {
                    found.insert(r.name.clone(), r);
                }
            }
            // SearchStarted/Found/Removed and cache flushes are all
            // expected noise on a live network.
            Ok(_) => {}
            Err(_) => break,
        }
    }

    let _ = daemon.stop_browse(AIRPLAY_SERVICE);
    let _ = daemon.shutdown();

    let mut receivers: Vec<Receiver> = found.into_values().collect();
    // Pair/group detection needs the whole sweep, not one record.
    airplay_core::mark_stereo_pairs(&mut receivers);
    Ok(receivers)
}

/// Convert one resolved mDNS service into the receiver model.
///
/// Returns `None` when the record is unusable: no routable IPv4 address
/// (v1 is IPv4-only on the LAN) or an empty instance name.
fn receiver_from_resolved(info: &mdns_sd::ResolvedService) -> Option<Receiver> {
    if !info.is_valid() {
        return None;
    }
    let name = mdns_sd::instance_name_unescaped(info.get_fullname());
    if name.is_empty() {
        return None;
    }

    // Prefer IPv4; the numbering is only a tie-break for multi-homed hosts.
    let host = {
        let mut v4: Vec<String> = info
            .get_addresses_v4()
            .into_iter()
            .map(|a| a.to_string())
            .collect();
        v4.sort();
        v4.into_iter().next()?
    };

    let txt: HashMap<String, String> = info
        .get_properties()
        .iter()
        .map(|p| (p.key().to_string(), p.val_str().to_string()))
        .collect();

    Some(Receiver::from_txt(name, host, info.get_port(), &txt))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_type_is_the_airplay_one() {
        assert_eq!(AIRPLAY_SERVICE, "_airplay._tcp.local.");
    }

    #[test]
    fn browse_returns_within_timeout_even_with_no_receivers() {
        // No network assertion here — just that the browse loop honours
        // its deadline instead of blocking forever.
        let start = Instant::now();
        let res = browse(Duration::from_millis(600));
        let elapsed = start.elapsed();
        assert!(res.is_ok(), "browse failed: {:?}", res.err());
        assert!(elapsed < Duration::from_secs(5), "browse overran: {elapsed:?}");
    }
}
