//! hap — HAP transient pairing, the first half of an AirPlay 2 sender.
//!
//! Flow (states M1–M4 of HAP pair-setup, no PIN prompt):
//!
//! 1. `POST /pair-pin-start` — wake the receiver's pairing service.
//! 2. M1 `POST /pair-setup` — `{Method: PairSetup, SeqNo: 1, Flags: 0x10}`
//!    (`0x10` = transient pairing).
//! 3. M2 is the response: `Salt` + server public key `B`.
//! 4. Client runs SRP-6a (3072-bit group, SHA-512, user `Pair-Setup`,
//!    password `3939` — the fixed transient PIN).
//! 5. M3 `POST /pair-setup` — `{SeqNo: 3, PublicKey: A, Proof: M1}`.
//! 6. M4 is the response; its `Proof` is `M2` and can be checked.
//! 7. Stream keys: `HKDF-SHA512(salt = "Control-Salt", ikm = H(S), info =
//!    "Control-Write-Encryption-Key" / "Control-Read-Encryption-Key")`.
//!
//! Transient pairing needs no PIN UI and no stored credentials, which is why
//! it is the path v1 targets. Everything after this — the ChaCha20-Poly1305
//! framed control channel, SETUP with PTP timing, ALAC/AAC in encrypted RTP —
//! is the next milestone.
//!
//! References: HAP pairing is documented publicly by pyatv (MIT,
//! `pyatv/auth/hap_tlv8.py`, `hap_srp.py`, `protocols/airplay/auth/
//! hap_transient.py`); this crate is original Rust implementing the same wire
//! format.

pub mod cipher;
pub mod http;
pub mod srp;
pub mod tlv8;

use http::Http;
use sha2::Sha512;

/// The fixed password HAP uses for transient pairing.
pub const TRANSIENT_PIN: &str = "3939";
/// Username field of HAP's SRP exchange.
pub const SRP_USERNAME: &str = "Pair-Setup";

#[derive(Debug)]
pub enum PairError {
    Io(std::io::Error),
    Tlv(tlv8::TlvError),
    Srp(srp::SrpError),
    /// The receiver answered with a `kTLVType_Error` item.
    Hap { stage: &'static str, code: u8 },
    Http { stage: &'static str, status: u16 },
    MissingField { stage: &'static str, field: &'static str },
    /// M4's proof did not match (wrong PIN or a broken server).
    BadServerProof,
}

impl std::fmt::Display for PairError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PairError::Io(e) => write!(f, "{e}"),
            PairError::Tlv(e) => write!(f, "{e}"),
            PairError::Srp(e) => write!(f, "{e}"),
            PairError::Hap { stage, code } => {
                write!(f, "receiver rejected {stage} with HAP error {}", hap_error_name(*code))
            }
            PairError::Http { stage, status } => {
                write!(f, "receiver answered {stage} with HTTP {status}")
            }
            PairError::MissingField { stage, field } => {
                write!(f, "receiver's {stage} response had no {field}")
            }
            PairError::BadServerProof => write!(f, "server proof (M4) did not verify"),
        }
    }
}
impl std::error::Error for PairError {}
impl From<std::io::Error> for PairError {
    fn from(e: std::io::Error) -> Self {
        PairError::Io(e)
    }
}
impl From<tlv8::TlvError> for PairError {
    fn from(e: tlv8::TlvError) -> Self {
        PairError::Tlv(e)
    }
}
impl From<srp::SrpError> for PairError {
    fn from(e: srp::SrpError) -> Self {
        PairError::Srp(e)
    }
}

fn hap_error_name(code: u8) -> &'static str {
    match code {
        0x01 => "unknown",
        0x02 => "authentication",
        0x03 => "back-off",
        0x04 => "max peers",
        0x05 => "max tries",
        0x06 => "unavailable",
        0x07 => "busy",
        _ => "unrecognised",
    }
}

/// Stream keys for the encrypted control channel, derived at the end of
/// transient pair-setup.
#[derive(Clone)]
pub struct Keys {
    /// Key we encrypt with (what we send).
    pub write: [u8; 32],
    /// Key we decrypt with (what the receiver sends).
    pub read: [u8; 32],
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print key material, even in Debug output that ends up in logs.
        write!(f, "Keys(<32-byte write>, <32-byte read>)")
    }
}

const AIRPLAY_HEADERS: &[(&str, &str)] = &[
    ("User-Agent", "AirPlay/320.20"),
    ("Connection", "keep-alive"),
    ("X-Apple-HKP", "4"),
    ("Content-Type", "application/octet-stream"),
];

fn parse(resp: http::Response, stage: &'static str) -> Result<Vec<(u8, Vec<u8>)>, PairError> {
    if !(200..300).contains(&resp.status) {
        return Err(PairError::Http {
            stage,
            status: resp.status,
        });
    }
    let items = tlv8::decode(&resp.body)?;
    if let Some(code) = tlv8::get(&items, tlv8::ERROR) {
        return Err(PairError::Hap {
            stage,
            code: code.first().copied().unwrap_or(0),
        });
    }
    Ok(items)
}

fn field<'a>(
    items: &'a [(u8, Vec<u8>)],
    ty: u8,
    stage: &'static str,
    name: &'static str,
) -> Result<&'a [u8], PairError> {
    tlv8::get(items, ty).ok_or(PairError::MissingField { stage, field: name })
}

/// Run HAP transient pair-setup and hand back the still-open control
/// connection plus the derived keys, so the caller can upgrade the same
/// socket to encrypted framing.
fn setup(host: &str, port: u16) -> Result<(http::Http, Keys), PairError> {
    let mut http = Http::connect(host, port)?;

    // 1. Ask the receiver to start a pairing attempt.
    let resp = http.post("/pair-pin-start", AIRPLAY_HEADERS, &[])?;
    if !(200..300).contains(&resp.status) {
        return Err(PairError::Http {
            stage: "/pair-pin-start",
            status: resp.status,
        });
    }

    // 2. M1 — transient flag set, so the receiver will not demand a PIN.
    let m1 = tlv8::encode(&[
        (tlv8::METHOD, &[tlv8::METHOD_PAIR_SETUP]),
        (tlv8::SEQ_NO, &[1]),
        (tlv8::FLAGS, &[tlv8::FLAG_TRANSIENT]),
    ]);
    let items = parse(
        http.post("/pair-setup", AIRPLAY_HEADERS, &m1)?,
        "pair-setup M1",
    )?;
    let salt = field(&items, tlv8::SALT, "pair-setup M1", "salt")?.to_vec();
    let b_pub = field(&items, tlv8::PUBLIC_KEY, "pair-setup M1", "public key")?.to_vec();

    // 3-4. SRP with the fixed transient PIN.
    let client = srp::Client::new()?;
    let outcome = client.process(&b_pub, &salt, SRP_USERNAME, TRANSIENT_PIN)?;

    // 5. M3 — our public key and proof.
    let m3 = tlv8::encode(&[
        (tlv8::SEQ_NO, &[3]),
        (tlv8::PUBLIC_KEY, &outcome.a_pub),
        (tlv8::PROOF, &outcome.proof),
    ]);
    let items = parse(
        http.post("/pair-setup", AIRPLAY_HEADERS, &m3)?,
        "pair-setup M3",
    )?;

    // 6. M4 — check the server's proof when it sends one.
    if let Some(m2) = tlv8::get(&items, tlv8::PROOF) {
        client.verify_server(&b_pub, &salt, m2)?;
    }

    // 7. Derive the control-channel keys (and remember the secret so a
    // second channel, e.g. events, can derive its own keys).
    SHARED.with(|s| *s.borrow_mut() = outcome.shared.clone());
    Ok((http, derive_keys(&outcome.shared)?))
}

/// Pair and return just the keys (the milestone-2 step-1 entry point).
pub fn pair_transient(host: &str, port: u16) -> Result<Keys, PairError> {
    let (_http, keys) = setup(host, port)?;
    Ok(keys)
}

/// A paired, encrypted control connection.
pub struct Paired {
    pub keys: Keys,
    /// Status of the first request over the encrypted channel.
    pub info_status: u16,
    /// Body of `GET /info` (an Apple binary plist on HomePods).
    pub info_body: Vec<u8>,
    /// The upgraded connection, ready for RTSP.
    pub http: http::Http,
}

/// Pair, upgrade the socket to HAP encryption, and prove it works by asking
/// the receiver for `/info` over the encrypted channel.
pub fn pair_and_verify(host: &str, port: u16) -> Result<Paired, PairError> {
    let (mut http, keys) = setup(host, port)?;
    http.upgrade(&keys.write, &keys.read);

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
        .map_err(PairError::Io)?;

    if !(200..300).contains(&resp.status) {
        return Err(PairError::Http {
            stage: "encrypted GET /info",
            status: resp.status,
        });
    }

    Ok(Paired {
        keys,
        info_status: resp.status,
        info_body: resp.body,
        http,
    })
}

/// Derive a read/write key pair with HKDF-SHA512.
///
/// The control channel uses salt `Control-Salt` with `Control-*-Encryption-Key`
/// labels; the event channel uses `Events-Salt` with `Events-*-Encryption-Key`.
pub fn derive_keys_with(
    shared: &[u8],
    salt: &[u8],
    write_info: &[u8],
    read_info: &[u8],
) -> Result<Keys, PairError> {
    use hkdf::Hkdf;
    let hk = Hkdf::<Sha512>::new(Some(salt), shared);
    let mut write = [0u8; 32];
    let mut read = [0u8; 32];
    hk.expand(write_info, &mut write)
        .map_err(|_| PairError::Srp(srp::SrpError::Arithmetic("hkdf write key".into())))?;
    hk.expand(read_info, &mut read)
        .map_err(|_| PairError::Srp(srp::SrpError::Arithmetic("hkdf read key".into())))?;
    Ok(Keys { write, read })
}

fn derive_keys(shared: &[u8]) -> Result<Keys, PairError> {
    derive_keys_with(
        shared,
        b"Control-Salt",
        b"Control-Write-Encryption-Key",
        b"Control-Read-Encryption-Key",
    )
}

/// Pair on a fresh connection and return it already upgraded to encryption.
///
/// The event channel the receiver advertises is set up this way: its own
/// transient pair-setup, then keys derived with `Events-Salt` and the
/// `Events-*-Encryption-Key` labels.
pub fn secure_connection(
    host: &str,
    port: u16,
    salt: &[u8],
    write_info: &[u8],
    read_info: &[u8],
) -> Result<http::Http, PairError> {
    let (mut http, _control_keys) = setup(host, port)?;
    // `setup` derives the control keys from the same SRP secret; re-derive
    // the channel-specific pair from the shared secret it already used.
    let shared = last_shared_secret();
    let keys = derive_keys_with(&shared, salt, write_info, read_info)?;
    http.upgrade(&keys.write, &keys.read);
    Ok(http)
}

thread_local! {
    /// The most recent SRP shared secret, so channel-specific key derivation
    /// does not need a second pairing exchange.
    static SHARED: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub fn last_shared_secret() -> Vec<u8> {
    SHARED.with(|s| s.borrow().clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_pin_and_username_match_hap() {
        assert_eq!(TRANSIENT_PIN, "3939");
        assert_eq!(SRP_USERNAME, "Pair-Setup");
        assert_eq!(tlv8::FLAG_TRANSIENT, 0x10);
    }

    #[test]
    fn key_derivation_is_stable_and_domain_separated() {
        let a = derive_keys(&[9u8; 64]).unwrap();
        let b = derive_keys(&[9u8; 64]).unwrap();
        assert_eq!(a.write, b.write);
        assert_eq!(a.read, b.read);
        assert_ne!(a.write, a.read, "read/write keys must differ");
        let c = derive_keys(&[10u8; 64]).unwrap();
        assert_ne!(a.write, c.write);
    }

    #[test]
    fn debug_never_leaks_keys() {
        let k = derive_keys(&[1u8; 64]).unwrap();
        let s = format!("{k:?}");
        assert!(s.contains("32-byte"), "{s}");
        assert!(!s.contains("0x"), "{s}");
    }

    #[test]
    fn m1_tlv_has_the_transient_flag() {
        let m1 = tlv8::encode(&[
            (tlv8::METHOD, &[tlv8::METHOD_PAIR_SETUP]),
            (tlv8::SEQ_NO, &[1]),
            (tlv8::FLAGS, &[tlv8::FLAG_TRANSIENT]),
        ]);
        let items = tlv8::decode(&m1).unwrap();
        assert_eq!(tlv8::get(&items, tlv8::METHOD), Some(&[0u8][..]));
        assert_eq!(tlv8::get(&items, tlv8::SEQ_NO), Some(&[1u8][..]));
        assert_eq!(tlv8::get(&items, tlv8::FLAGS), Some(&[0x10u8][..]));
    }
}
