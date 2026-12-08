//! Live mDNS discovery — the one I/O module in `airplay-core`.
//!
//! Browses `_airplay._tcp.local.` and `_raop._tcp.local.` with the
//! pure-Rust `mdns-sd` crate (licence Apache-2.0 OR MIT, checked
//! 2026-12-07 — no dependency on Apple's Bonjour service), converts
//! each resolved service through the pure mapping in the crate root
//! ([`Receiver::from_resolved`] / [`merge_receivers`]), and returns
//! one entry per physical receiver.
//!
//! Everything protocol-shaped stays in the pure core; this module is
//! only the browse loop and the `mdns-sd` type conversion, so the
//! parsing/mapping logic is unit-tested without a network.

use std::time::{Duration, Instant};

use mdns_sd::{ServiceDaemon, ServiceEvent};

use crate::{merge_receivers, FoundReceiver, Receiver, ServiceKind};

/// DNS-SD service types v1 browses, with the kind each maps to.
const SERVICE_TYPES: [(&str, ServiceKind); 2] = [
    ("_airplay._tcp.local.", ServiceKind::AirPlay),
    ("_raop._tcp.local.", ServiceKind::Raop),
];

#[derive(Debug)]
pub enum DiscoveryError {
    /// The mDNS daemon could not be created or a browse could not start.
    Daemon(String),
}

impl std::fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DiscoveryError::Daemon(m) => write!(f, "mDNS discovery failed: {m}"),
        }
    }
}
impl std::error::Error for DiscoveryError {}

impl From<mdns_sd::Error> for DiscoveryError {
    fn from(e: mdns_sd::Error) -> Self {
        DiscoveryError::Daemon(e.to_string())
    }
}

/// Browse the LAN for AirPlay receivers for at most `timeout`, then
/// return what was found (possibly empty — an empty result is not an
/// error). The same receiver found via both `_airplay` and `_raop`
/// appears once; see [`merge_receivers`].
pub fn browse_receivers(timeout: Duration) -> Result<Vec<Receiver>, DiscoveryError> {
    let daemon = ServiceDaemon::new()?;
    let mut channels = Vec::with_capacity(SERVICE_TYPES.len());
    for (ty, kind) in SERVICE_TYPES {
        channels.push((daemon.browse(ty)?, kind));
    }

    let deadline = Instant::now() + timeout;
    let mut found: Vec<FoundReceiver> = Vec::new();
    // Poll each browse channel in turn with a short slice of the
    // remaining time, so the total browse stays bounded by `timeout`
    // (plus at most one slice per channel).
    while Instant::now() < deadline {
        let mut any_open = false;
        for (rx, kind) in &channels {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let slice = remaining.min(Duration::from_millis(50));
            match rx.recv_timeout(slice) {
                Ok(ServiceEvent::ServiceResolved(resolved)) => {
                    any_open = true;
                    if let Some(item) = convert(&resolved, *kind) {
                        found.push(item);
                    }
                }
                Ok(_) => any_open = true,
                Err(mdns_sd::RecvTimeoutError::Timeout) => any_open = true,
                Err(mdns_sd::RecvTimeoutError::Disconnected) => {}
            }
        }
        if !any_open {
            break;
        }
    }

    // Best-effort graceful shutdown; a shutdown failure must not
    // discard receivers we already found.
    let _ = daemon.shutdown();

    Ok(merge_receivers(found))
}

/// Convert one resolved `mdns-sd` service into a [`FoundReceiver`],
/// feeding its real TXT properties through the crate's TXT parser.
/// Returns `None` for a resolution with no usable name.
fn convert(resolved: &mdns_sd::ResolvedService, source: ServiceKind) -> Option<FoundReceiver> {
    let name = mdns_sd::instance_name_unescaped(resolved.get_fullname());
    if name.is_empty() {
        return None;
    }
    let addresses: Vec<std::net::IpAddr> =
        resolved.get_addresses().iter().map(|a| a.to_ip_addr()).collect();
    let txt = resolved.get_properties().clone().into_property_map_str();
    Some(FoundReceiver {
        receiver: Receiver::from_resolved(
            name,
            resolved.get_hostname(),
            &addresses,
            resolved.get_port(),
            &txt,
        ),
        source,
    })
}
