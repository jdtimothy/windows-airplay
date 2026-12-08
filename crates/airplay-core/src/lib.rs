//! airplay-core — the pure heart of the AirPlay 2 sender.
//!
//! This crate models a discovered receiver and parses the mDNS
//! TXT records an AirPlay receiver advertises (`_airplay._tcp.local`).
//! The mapping from a resolved mDNS service to a [`Receiver`] is pure
//! and unit-tested on any OS; the live mDNS browse itself lives in the
//! `discovery` module (behind the `discovery` cargo feature) and feeds
//! real records through these parsers. The pairing/session scaffold
//! lives in the `session` module (see `docs/PAIRING.md` for what is
//! and is not wired).
//!
//! Everything here is original code written for this project.

use std::collections::HashMap;
use std::net::IpAddr;

#[cfg(feature = "discovery")]
pub mod discovery;
pub mod session;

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

impl std::fmt::Display for Features {
    /// The words as advertised, e.g. `0x4A7FDFD5,0xBC354BD0`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.words.is_empty() {
            return write!(f, "(none advertised)");
        }
        for (i, w) in self.words.iter().enumerate() {
            if i > 0 {
                write!(f, ",")?;
            }
            write!(f, "0x{w:08X}")?;
        }
        Ok(())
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
    ///
    /// Two receivers advertising the *same* group id are one logical
    /// group — a Home-app stereo pair advertises one `gid` on both
    /// halves (verified on HomePod OS 27.2.1: Bedroom and Bedroom (2)
    /// both send `gid=F9C11CD3-…+0+A5E20756-…`).
    pub group_id: Option<String>,
    /// TXT `gpn` — the Home app's group name, when advertised.
    pub group_name: Option<String>,
    /// TXT `tsm` == `2`, the receiver's own claim of stereo mode.
    pub stereo_mode: bool,
    /// True once discovery sees another receiver with the same
    /// [`group_id`](Self::group_id) (see [`mark_stereo_pairs`]). V1 still
    /// treats each advertised service as one selectable speaker.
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
            group_name: get("gpn"),
            stereo_mode: get("tsm").map(|v| v.trim() == "2").unwrap_or(false),
            // Filled in by mark_stereo_pairs once the whole set is known:
            // `pi`/`psi` are advertised by every receiver (including a
            // lone Apple TV), so they say nothing about pairing.
            is_stereo_pair_member: false,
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

    /// Build a receiver from a *resolved* mDNS service: the instance
    /// name, its host name, the addresses it resolved to, its port and
    /// its TXT properties. The host stored on the receiver is the first
    /// IPv4 address when one resolved, else the first address of any
    /// family, else the host name — see [`pick_address`].
    pub fn from_resolved(
        name: impl Into<String>,
        hostname: &str,
        addresses: &[IpAddr],
        port: u16,
        txt: &HashMap<String, String>,
    ) -> Receiver {
        Receiver::from_txt(name, pick_address(addresses, hostname), port, txt)
    }
}

/// Pick the address a session should dial: first IPv4 address wins
/// (HomePods are reached over IPv4 on a typical home LAN and it keeps
/// logs readable), then any other address, then the host name itself
/// when the service resolved to no address at all.
pub fn pick_address(addresses: &[IpAddr], hostname: &str) -> String {
    if let Some(ip) = addresses.iter().find(|a| a.is_ipv4()) {
        return ip.to_string();
    }
    if let Some(ip) = addresses.first() {
        return ip.to_string();
    }
    hostname.to_string()
}

/// Extract the instance name from a DNS-SD full name, e.g.
/// `"Desk Right._airplay._tcp.local."` with service type
/// `"_airplay._tcp.local."` yields `"Desk Right"`. Falls back to the
/// first label when the suffix does not match.
pub fn instance_name(fullname: &str, service_type: &str) -> String {
    let suffix = format!(".{}", service_type.trim_end_matches('.'));
    if let Some(name) = fullname.trim_end_matches('.').strip_suffix(&suffix) {
        return name.to_string();
    }
    fullname
        .trim_end_matches('.')
        .split('.')
        .next()
        .unwrap_or(fullname)
        .to_string()
}

/// Which mDNS service a receiver was found through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceKind {
    /// `_airplay._tcp.local.` — the AirPlay 2 service; authoritative
    /// for v1 (port, TXT `model`/`features` for the session layer).
    AirPlay,
    /// `_raop._tcp.local.` — the legacy RAOP service the same physical
    /// receiver also advertises.
    Raop,
}

/// A receiver plus the service it was discovered through, before
/// de-duplication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundReceiver {
    pub receiver: Receiver,
    pub source: ServiceKind,
}

/// Merge everything a browse found into one list of receivers.
///
/// The same physical receiver advertises both `_airplay` and `_raop`;
/// it must appear once. Grouping is by instance name (case-insensitive);
/// the `_airplay` entry wins because its port/TXT are what the AirPlay 2
/// session uses, and a `_raop`-only receiver is still listed (it is a
/// real speaker, just one v1 may not be able to stream to yet).
/// Output is sorted by name so CLI output and tests are deterministic.
pub fn merge_receivers(found: Vec<FoundReceiver>) -> Vec<Receiver> {
    let mut by_name: Vec<(String, FoundReceiver)> = Vec::new();
    for item in found {
        let key = item.receiver.name.to_ascii_lowercase();
        match by_name.iter_mut().find(|(k, _)| *k == key) {
            Some((_, existing)) => {
                if existing.source == ServiceKind::Raop && item.source == ServiceKind::AirPlay {
                    *existing = item;
                }
            }
            None => by_name.push((key, item)),
        }
    }
    let mut receivers: Vec<Receiver> = by_name.into_iter().map(|(_, f)| f.receiver).collect();
    receivers.sort_by_key(|a| a.name.to_ascii_lowercase());
    receivers
}

/// Mark receivers that belong to the same AirPlay 2 group.
///
/// A Home-app stereo pair advertises one `gid` on both halves, so a group
/// id shared by two or more receivers *is* the pair (hardware note
/// 2026-12-08, HomePod OS 27.2.1: two `AudioAccessory6,1` in the Bedroom
/// with identical compound `gid`/`gpn`, while a lone Apple TV advertises a
/// unique one). `pi`/`psi` are present on every receiver and are not a
/// pairing signal.
///
/// Call once per completed discovery sweep, before handing the list to the
/// engine or the UI.
pub fn mark_stereo_pairs(receivers: &mut [Receiver]) {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for r in receivers.iter() {
        if let Some(gid) = &r.group_id {
            *counts.entry(gid.clone()).or_default() += 1;
        }
    }
    for r in receivers.iter_mut() {
        r.is_stereo_pair_member = r
            .group_id
            .as_ref()
            .map(|gid| counts.get(gid).copied().unwrap_or(0) > 1)
            .unwrap_or(false);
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

    #[test]
    fn shared_gid_marks_a_stereo_pair_and_a_lone_receiver_does_not() {
        let pair_txt = txt(&[
            ("model", "AudioAccessory6,1"),
            ("gid", "F9C11CD3-7E29-5717-AB1C-2488E2A22367+0+A5E20756-CD51-44CF-915C-B32BC603BD24"),
            ("gpn", "Bedroom"),
            ("tsm", "2"),
        ]);
        let lone_txt = txt(&[
            ("model", "AppleTV14,1"),
            ("gid", "95092117-DADF-4850-986E-F3CB76CA534B+0"),
        ]);

        let mut rs = vec![
            Receiver::from_txt("Bedroom", "192.168.4.61", 7000, &pair_txt),
            Receiver::from_txt("Bedroom (2)", "192.168.4.98", 7000, &pair_txt),
            Receiver::from_txt("Living Room TV", "192.168.4.175", 7000, &lone_txt),
        ];
        assert_eq!(rs[0].group_name.as_deref(), Some("Bedroom"));
        assert!(rs[0].stereo_mode);

        mark_stereo_pairs(&mut rs);
        assert!(rs[0].is_stereo_pair_member && rs[1].is_stereo_pair_member);
        assert!(!rs[2].is_stereo_pair_member);
    }

    #[test]
    fn pi_psi_alone_do_not_claim_a_pair() {
        // Every receiver (even a lone Apple TV) advertises pi/psi.
        let props = txt(&[("pi", "d97a35f2"), ("psi", "E0BC7748")]);
        let r = Receiver::from_txt("Kitchen", "192.168.5.122", 7000, &props);
        assert!(!r.is_stereo_pair_member);
    }

    #[test]
    fn features_display_matches_advertised_form() {
        let f = Features::parse("0x4A7FDFD5,0xBC354BD0");
        assert_eq!(f.to_string(), "0x4A7FDFD5,0xBC354BD0");
        assert_eq!(Features::default().to_string(), "(none advertised)");
    }

    #[test]
    fn pick_address_prefers_ipv4_then_any_then_hostname() {
        use std::net::{Ipv4Addr, Ipv6Addr};
        let v6: IpAddr = Ipv6Addr::LOCALHOST.into();
        let v4: IpAddr = Ipv4Addr::new(192, 168, 1, 50).into();
        assert_eq!(pick_address(&[v6, v4], "desk.local"), "192.168.1.50");
        assert_eq!(pick_address(&[v6], "desk.local"), "::1");
        assert_eq!(pick_address(&[], "desk.local"), "desk.local");
    }

    #[test]
    fn instance_name_strips_service_suffix() {
        assert_eq!(
            instance_name("Desk Right._airplay._tcp.local.", "_airplay._tcp.local."),
            "Desk Right"
        );
        assert_eq!(
            instance_name("Kitchen._raop._tcp.local.", "_raop._tcp.local."),
            "Kitchen"
        );
        // Mismatched suffix: fall back to the first label, never panic.
        assert_eq!(
            instance_name("Porch._other._tcp.local.", "_airplay._tcp.local."),
            "Porch"
        );
    }

    #[test]
    fn from_resolved_feeds_txt_through_parser() {
        use std::net::Ipv4Addr;
        let props = txt(&[
            ("model", "AudioAccessory5,1"),
            ("features", "0x4A7FDFD5,0xBC354BD0"),
        ]);
        let addrs = [IpAddr::from(Ipv4Addr::new(192, 168, 1, 51))];
        let r = Receiver::from_resolved("Desk Left", "deskleft.local", &addrs, 7000, &props);
        assert_eq!(r.host, "192.168.1.51");
        assert_eq!(r.port, 7000);
        assert!(r.is_homepod());
        assert_eq!(r.features.words.len(), 2);
    }

    #[test]
    fn merge_prefers_airplay_entry_and_sorts() {
        let airplay = Receiver::from_txt("Desk Right", "192.168.1.50", 7000, &txt(&[]));
        let raop = Receiver::from_txt("Desk Right", "192.168.1.50", 5000, &txt(&[]));
        let kitchen = Receiver::from_txt("Kitchen", "192.168.1.60", 5000, &txt(&[]));
        let merged = merge_receivers(vec![
            FoundReceiver { receiver: raop, source: ServiceKind::Raop },
            FoundReceiver { receiver: kitchen, source: ServiceKind::Raop },
            FoundReceiver { receiver: airplay, source: ServiceKind::AirPlay },
        ]);
        assert_eq!(merged.len(), 2);
        // Sorted by name; the Desk Right entry is the _airplay one (7000).
        assert_eq!(merged[0].name, "Desk Right");
        assert_eq!(merged[0].port, 7000);
        assert_eq!(merged[1].name, "Kitchen");
    }
}
