//! Discovery of RAOP (AirPlay 1) receivers.
//!
//! `_raop._tcp.local.` instance names are `AABBCCDDEEFF@Name`, and the TXT
//! record carries what a sender needs: `cn` (codecs), `et` (encryption
//! types), `sr`/`ss`/`ch` (sample rate / sample size / channels).
//!
//! Verified against the Kitchen HomePod mini (tvOS 27.2.1) on 2026-12-08:
//! `cn=0,1,2,3` (PCM first), `et=0,3,5` (unencrypted allowed), `tp=UDP`,
//! no `pw`, so a plain L16 RTP stream is acceptable to it.

use mdns_sd::{ServiceDaemon, ServiceEvent};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub const RAOP_SERVICE: &str = "_raop._tcp.local.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receiver {
    /// Friendly name from the instance (`4AAB3314A208@Kitchen` → `Kitchen`).
    pub name: String,
    /// Device MAC as the receiver spells it, i.e. without colons.
    pub mac: String,
    pub addr: String,
    pub port: u16,
    /// `cn`: 0=PCM, 1=ALAC, 2=AAC-LC, 3=AAC-ELD.
    pub codecs: Vec<u8>,
    /// `et`: 0=none, 1=RSA, 4=MFiSAP, 5=FairPlay.
    pub encryption: Vec<u8>,
    pub sample_rate: u32,
    pub sample_size: u8,
    pub channels: u16,
}

impl Receiver {
    /// True when the receiver accepts unencrypted audio, which is what
    /// makes a from-scratch sender possible without FairPlay.
    pub fn accepts_unencrypted(&self) -> bool {
        self.encryption.is_empty() || self.encryption.contains(&0)
    }

    /// True when raw L16 PCM is on its codec list.
    pub fn supports_pcm(&self) -> bool {
        self.codecs.is_empty() || self.codecs.contains(&0)
    }
}

fn csv_u8(v: Option<&str>) -> Vec<u8> {
    v.map(|s| {
        s.split(',')
            .filter_map(|p| p.trim().parse().ok())
            .collect()
    })
    .unwrap_or_default()
}

pub fn browse(timeout: Duration) -> Result<Vec<Receiver>, String> {
    let daemon = ServiceDaemon::new().map_err(|e| e.to_string())?;
    let events = daemon.browse(RAOP_SERVICE).map_err(|e| e.to_string())?;

    let deadline = Instant::now() + timeout;
    let mut found: BTreeMap<String, Receiver> = BTreeMap::new();
    while Instant::now() < deadline {
        match events.recv_timeout(Duration::from_millis(200)) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                if let Some(r) = from_resolved(&info) {
                    found.insert(r.name.clone(), r);
                }
            }
            Ok(_) => {}
            Err(_) => {
                if Instant::now() >= deadline {
                    break;
                }
            }
        }
    }
    let _ = daemon.stop_browse(RAOP_SERVICE);
    let _ = daemon.shutdown();
    Ok(found.into_values().collect())
}

fn from_resolved(info: &mdns_sd::ResolvedService) -> Option<Receiver> {
    let fullname = mdns_sd::instance_name_unescaped(info.get_fullname());
    let (mac, name) = match fullname.split_once('@') {
        Some((m, n)) => (m.to_string(), n.to_string()),
        None => (String::new(), fullname.clone()),
    };
    if name.is_empty() {
        return None;
    }

    let mut v4: Vec<String> = info
        .get_addresses_v4()
        .into_iter()
        .map(|a| a.to_string())
        .collect();
    v4.sort();
    let addr = v4.into_iter().next()?;

    let txt = |k: &str| info.get_property_val_str(k);

    Some(Receiver {
        name,
        mac,
        addr,
        port: info.get_port(),
        codecs: csv_u8(txt("cn")),
        encryption: csv_u8(txt("et")),
        sample_rate: txt("sr").and_then(|v| v.parse().ok()).unwrap_or(44_100),
        sample_size: txt("ss").and_then(|v| v.parse().ok()).unwrap_or(16),
        channels: txt("ch").and_then(|v| v.parse().ok()).unwrap_or(2),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_parsing_tolerates_junk() {
        assert_eq!(csv_u8(Some("0,1,2,3")), vec![0, 1, 2, 3]);
        assert_eq!(csv_u8(Some(" 4 , 5 ")), vec![4, 5]);
        assert_eq!(csv_u8(Some("x,2")), vec![2]);
        assert!(csv_u8(None).is_empty());
    }

    #[test]
    fn kitchen_homepod_capabilities_are_usable() {
        // TXT dump from 4AAB3314A208@Kitchen, tvOS 27.2.1.
        let r = Receiver {
            name: "Kitchen".into(),
            mac: "4AAB3314A208".into(),
            addr: "192.168.5.122".into(),
            port: 7000,
            codecs: csv_u8(Some("0,1,2,3")),
            encryption: csv_u8(Some("0,3,5")),
            sample_rate: 44_100,
            sample_size: 16,
            channels: 2,
        };
        assert!(r.accepts_unencrypted());
        assert!(r.supports_pcm());
    }
}
