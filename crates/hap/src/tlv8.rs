//! TLV8 codec (HAP, "type-length-value 8").
//!
//! Each item is one type byte, one length byte, then that many value bytes.
//! Values longer than 255 bytes are split into consecutive items with the
//! same type and re-joined on decode — the same rule the HAP spec states and
//! pyatv's `hap_tlv8.py` implements.

pub const METHOD: u8 = 0x00;
pub const IDENTIFIER: u8 = 0x01;
pub const SALT: u8 = 0x02;
pub const PUBLIC_KEY: u8 = 0x03;
pub const PROOF: u8 = 0x04;
pub const ENCRYPTED_DATA: u8 = 0x05;
pub const SEQ_NO: u8 = 0x06;
pub const ERROR: u8 = 0x07;
pub const BACK_OFF: u8 = 0x08;
pub const SIGNATURE: u8 = 0x0a;
pub const FRAGMENT_DATA: u8 = 0x0c;
pub const FRAGMENT_LAST: u8 = 0x0d;
pub const NAME: u8 = 0x11;
pub const FLAGS: u8 = 0x13;

/// `kTLVMethod_PairSetup`
pub const METHOD_PAIR_SETUP: u8 = 0x00;
/// `kTLVFlags_TransientPairing`
pub const FLAG_TRANSIENT: u8 = 0x10;

#[derive(Debug, PartialEq, Eq)]
pub enum TlvError {
    /// A length byte promised more bytes than the buffer holds.
    Truncated { at: usize },
    /// The header itself was cut short.
    NoHeader { at: usize },
}

impl std::fmt::Display for TlvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TlvError::NoHeader { at } => write!(f, "truncated TLV header at offset {at}"),
            TlvError::Truncated { at } => write!(f, "truncated TLV value at offset {at}"),
        }
    }
}
impl std::error::Error for TlvError {}

pub fn encode(items: &[(u8, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (ty, value) in items {
        if value.is_empty() {
            out.push(*ty);
            out.push(0);
            continue;
        }
        for chunk in value.chunks(255) {
            out.push(*ty);
            out.push(chunk.len() as u8);
            out.extend_from_slice(chunk);
        }
    }
    out
}

/// Decode into items, joining consecutive same-type fragments.
pub fn decode(data: &[u8]) -> Result<Vec<(u8, Vec<u8>)>, TlvError> {
    let mut out: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut i = 0;
    while i < data.len() {
        if i + 2 > data.len() {
            return Err(TlvError::NoHeader { at: i });
        }
        let ty = data[i];
        let len = data[i + 1] as usize;
        let start = i + 2;
        if start + len > data.len() {
            return Err(TlvError::Truncated { at: i });
        }
        let value = &data[start..start + len];
        match out.last_mut() {
            Some((last_ty, buf)) if *last_ty == ty => buf.extend_from_slice(value),
            _ => out.push((ty, value.to_vec())),
        }
        i = start + len;
    }
    Ok(out)
}

pub fn get(items: &[(u8, Vec<u8>)], ty: u8) -> Option<&[u8]> {
    items
        .iter()
        .find(|(t, _)| *t == ty)
        .map(|(_, v)| v.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_simple_items() {
        let bytes = encode(&[
            (SEQ_NO, &[1]),
            (METHOD, &[METHOD_PAIR_SETUP]),
            (PUBLIC_KEY, &[0xAA, 0xBB, 0xCC]),
        ]);
        let items = decode(&bytes).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(get(&items, SEQ_NO), Some(&[1u8][..]));
        assert_eq!(get(&items, PUBLIC_KEY), Some(&[0xAA, 0xBB, 0xCC][..]));
    }

    #[test]
    fn long_values_fragment_and_rejoin() {
        let big: Vec<u8> = (0..600u16).map(|i| (i % 251) as u8).collect();
        let bytes = encode(&[(PUBLIC_KEY, &big)]);
        // 600 bytes -> 255 + 255 + 90; each item carries a 2-byte header.
        assert_eq!(bytes[1], 255);
        assert_eq!(bytes[258], 255); // second item's length byte
        assert_eq!(bytes[515], 90); // third item's length byte
        let items = decode(&bytes).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(get(&items, PUBLIC_KEY).unwrap(), big.as_slice());
    }

    #[test]
    fn empty_value_is_a_flag() {
        let bytes = encode(&[(FLAGS, &[])]);
        assert_eq!(bytes, vec![FLAGS, 0]);
        assert_eq!(decode(&bytes).unwrap(), vec![(FLAGS, vec![])]);
    }

    #[test]
    fn truncated_input_is_an_error_not_a_panic() {
        assert!(matches!(
            decode(&[PUBLIC_KEY, 4, 1, 2]),
            Err(TlvError::Truncated { .. })
        ));
        assert!(matches!(decode(&[PUBLIC_KEY]), Err(TlvError::NoHeader { .. })));
    }

    #[test]
    fn interleaved_types_do_not_merge() {
        let bytes = encode(&[(SALT, &[1, 2]), (PROOF, &[3]), (SALT, &[4, 5])]);
        let items = decode(&bytes).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0], (SALT, vec![1, 2]));
        assert_eq!(items[2], (SALT, vec![4, 5]));
    }
}
