//! airplay-core — the pure, I/O-free heart of the AirPlay 2 sender.
//!
//! Today this crate models a discovered receiver and parses the mDNS
//! TXT records an AirPlay receiver advertises (`_airplay._tcp.local`).
//! Discovery I/O (via `mdns-sd`) and the RTSP/HAP session land in later
//! milestones and will feed real records through these parsers.
//!
//! Everything here is original code written for this project, unit-tested
//! on any OS.

use std::collections::HashMap;

/// A group identifier advertised by a receiver.
///
/// Since HomePod OS 27 the `gid` TXT value can be *compound* — several
/// UUIDs joined with `+` (publicly reported by the AirSend project after
/// OS 27 broke its Connect flow). We keep the first UUID, which is the
/// group the receiver itself belongs to.
pub fn parse_group_uuid(value: &str) -> Option<String> {
    let first = value.split('+').next()?.trim();
    if is_uuid_shape(first) {
        Some(first.to_ascii_lowercase())
    } else {
        None
    }
}

fn is_uuid_shape(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 5 {
        return false;
    }
    let lens = [8usize, 4, 4, 4, 12];
    parts
        .iter()
        .zip(lens.iter())
        .all(|(p, &n)| p.len() == n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// AirPlay feature flags, from the `features` TXT value.
///
/// Advertised as comma-separated hex words, e.g. `0x4A7FDFD5,0xBC354BD0`.
/// We keep the raw words and expose the few bits v1 cares about; the bit
/// meanings follow pyatv's published protocol documentation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Features {
    pub words: Vec<u64>,
}

impl Features {
    pub fn parse(value: &str) -> Features {
        let words = value
            .split(',')
            .filter_map(|w| {
                let w = w.trim();
                let hex = w.strip_prefix("0x").or_else(|| w.strip_prefix("0X"))?;
                u64::from_str_radix(hex, 16).ok()
            })
            .collect();
        Features { words }
    }

    fn bit(&self, word: usize, bit: u32) -> bool {
        self.words
            .get(word)
            .map(|w| (w >> bit) & 1 == 1)
            .unwrap_or(false)
    }

    /// Supports AirPlay 2 buffered audio (feature word 0, bit 46 is in the
    /// second word for 64-bit layouts; v1 only needs realtime, so this is
    /// informational for now).
    pub fn has_any(&self) -> bool {
        !self.words.is_empty()
    }

    /// `supports_transient_pairing` — word 1, bit 43 in pyatv's feature
    /// table (counted across the combined 128-bit value in some sources).
    /// Kept conservative: if we cannot tell, we say false and let the
    /// session layer attempt pairing anyway.
    pub fn transient_pairing_hint(&self) -> bool {
        // Combined-value bit 43 lives in word 0 for the common two-word
        // advertisement; check both plausible locations.
        self.bit(0, 43) || self.bit(1, 11)
    }
}

/// One discovered AirPlay receiver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receiver {
    /// mDNS service name, e.g. "Desk Right".
    pub name: String,
    /// Host/address the service resolved to (filled in by discovery).
    pub host: String,
    /// AirPlay service port (typically 7000).
    pub port: u16,
    /// TXT `model`, e.g. "AudioAccessory5,1" (HomePod mini),
    /// "AudioAccessory6,1" (HomePod gen 2).
    pub model: Option<String>,
    /// TXT `srcvers`, the receiver's AirPlay source version.
    pub source_version: Option<String>,
    /// TXT `osvers`, when advertised (e.g. "27.0").
    pub os_version: Option<String>,
    /// Group id (first UUID of a possibly-compound `gid`).
    pub group_id: Option<String>,
    /// True when TXT `pi`/`psi` indicates this receiver is one half of a
    /// Home-app stereo pair presented as its own service. V1 treats any
    /// receiver as one selectable speaker regardless.
    pub is_stereo_pair_member: bool,
    pub features: Features,
}

impl Receiver {
    /// Build a receiver from a resolved service's TXT properties.
    /// `txt` keys are the DNS-SD property names (`model`, `features`, …).
    pub fn from_txt(
        name: impl Into<String>,
        host: impl Into<String>,
        port: u16,
        txt: &HashMap<String, String>,
    ) -> Receiver {
        let get = |k: &str| txt.get(k).cloned();
        Receiver {
            name: name.into(),
            host: host.into(),
            port,
            model: get("model"),
            source_version: get("srcvers"),
            os_version: get("osvers"),
            group_id: get("gid").and_then(|v| parse_group_uuid(&v)),
            // A stereo pair advertises a shared pair id (`psi`/`pi`);
            // presence of either is our scaffold-level hint.
            is_stereo_pair_member: txt.contains_key("psi") || txt.contains_key("pi"),
            features: get("features")
                .map(|f| Features::parse(&f))
                .unwrap_or_default(),
        }
    }

    /// Human label for logs/UI debugging.
    pub fn describe(&self) -> String {
        format!(
            "{} ({}) at {}:{}",
            self.name,
            self.model.as_deref().unwrap_or("unknown model"),
            self.host,
            self.port
        )
    }

    /// HomePods report an `AudioAccessory*` model.
    pub fn is_homepod(&self) -> bool {
        self.model
            .as_deref()
            .map(|m| m.starts_with("AudioAccessory"))
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn txt(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn plain_gid_parses() {
        assert_eq!(
            parse_group_uuid("3D4F2A10-1111-4222-8333-ABCDEF012345").as_deref(),
            Some("3d4f2a10-1111-4222-8333-abcdef012345")
        );
    }

    #[test]
    fn compound_os27_gid_takes_first_uuid() {
        // Regression test for the HomePod OS 27 breakage: gid arrived as
        // "<uuid>+<uuid>" and a naive parse rejected the whole record.
        let v = "3D4F2A10-1111-4222-8333-ABCDEF012345+99999999-8888-4777-8666-555555555555";
        assert_eq!(
            parse_group_uuid(v).as_deref(),
            Some("3d4f2a10-1111-4222-8333-abcdef012345")
        );
    }

    #[test]
    fn garbage_gid_is_none_not_panic() {
        assert_eq!(parse_group_uuid("not-a-uuid"), None);
        assert_eq!(parse_group_uuid(""), None);
    }

    #[test]
    fn features_parse_hex_words() {
        let f = Features::parse("0x4A7FDFD5,0xBC354BD0");
        assert_eq!(f.words, vec![0x4A7FDFD5, 0xBC354BD0]);
        assert!(f.has_any());
        assert_eq!(Features::parse("junk").words.len(), 0);
    }

    #[test]
    fn receiver_from_realistic_txt() {
        let props = txt(&[
            ("model", "AudioAccessory6,1"),
            ("srcvers", "980.77.2"),
            ("osvers", "27.0"),
            ("features", "0x4A7FDFD5,0xBC354BD0"),
            ("gid", "3D4F2A10-1111-4222-8333-ABCDEF012345+99999999-8888-4777-8666-555555555555"),
        ]);
        let r = Receiver::from_txt("Desk Right", "192.168.1.50", 7000, &props);
        assert!(r.is_homepod());
        assert_eq!(r.os_version.as_deref(), Some("27.0"));
        assert!(r.group_id.is_some());
        assert!(r.describe().contains("Desk Right"));
    }
}
