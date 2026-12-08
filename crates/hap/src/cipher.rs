//! HAP encrypted framing: ChaCha20-Poly1305 in 1024-byte frames.
//!
//! HAP section 5.2.2: each frame is
//!
//! ```text
//! u16 little-endian plaintext length | ciphertext | 16-byte auth tag
//! ```
//!
//! the AAD is that same two-byte length, the nonce is 12 bytes made of four
//! zero bytes followed by an 8-byte little-endian counter, and there is one
//! counter per direction. Plaintext is split at 1024 bytes. Once the control
//! connection is upgraded, every byte in either direction is framed this way.
//!
//! The test vector below was produced with the same library pyatv uses
//! (`chacha20poly1305_reuseable`), so a mismatch here means the receiver will
//! see garbage rather than a helpful error.

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce, Tag};

/// HAP's mandatory frame size for plaintext.
pub const FRAME_LENGTH: usize = 1024;
/// Poly1305 tag length.
pub const TAG_LENGTH: usize = 16;

fn nonce_for(counter: u64) -> Nonce {
    let mut n = [0u8; 12];
    // 4 zero bytes, then the counter little-endian over 8 bytes.
    n[4..].copy_from_slice(&counter.to_le_bytes());
    Nonce::from(n)
}

/// One direction-pair of cipher state for an upgraded connection.
pub struct Framed {
    out: ChaCha20Poly1305,
    in_cipher: ChaCha20Poly1305,
    out_counter: u64,
    in_counter: u64,
}

impl std::fmt::Debug for Framed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Framed(out_counter={}, in_counter={})",
            self.out_counter, self.in_counter
        )
    }
}

#[derive(Debug)]
pub enum CipherError {
    /// A frame failed authentication — wrong key or a corrupted stream.
    Auth,
    /// The receiver sent a frame larger than HAP allows.
    OversizedFrame(usize),
}

impl std::fmt::Display for CipherError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CipherError::Auth => write!(f, "encrypted frame failed authentication"),
            CipherError::OversizedFrame(n) => write!(f, "frame of {n} bytes exceeds the 1024-byte limit"),
        }
    }
}
impl std::error::Error for CipherError {}

impl Framed {
    /// `write` encrypts what we send, `read` decrypts what we receive.
    pub fn new(write: &[u8; 32], read: &[u8; 32]) -> Framed {
        Framed {
            out: ChaCha20Poly1305::new(Key::from_slice(write)),
            in_cipher: ChaCha20Poly1305::new(Key::from_slice(read)),
            out_counter: 0,
            in_counter: 0,
        }
    }

    /// Frame and encrypt `plaintext` (any length) into wire bytes.
    pub fn seal(&mut self, plaintext: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(plaintext.len() + 2 + TAG_LENGTH * (plaintext.len() / FRAME_LENGTH + 1));
        for chunk in plaintext.chunks(FRAME_LENGTH) {
            let header = (chunk.len() as u16).to_le_bytes();
            let mut buf = chunk.to_vec();
            let tag = self
                .out
                .encrypt_in_place_detached(&nonce_for(self.out_counter), &header, &mut buf)
                .expect("in-place encryption cannot fail");
            self.out_counter += 1;
            out.extend_from_slice(&header);
            out.extend_from_slice(&buf);
            out.extend_from_slice(&tag);
        }
        out
    }

    /// Decrypt every complete frame in `incoming`, consuming what it uses.
    /// Partial trailing frames stay in `incoming` for the next call.
    pub fn open(&mut self, incoming: &mut Vec<u8>) -> Result<Vec<u8>, CipherError> {
        let mut plaintext = Vec::new();
        let mut offset = 0usize;
        while incoming.len() >= offset + 2 {
            let len = u16::from_le_bytes([incoming[offset], incoming[offset + 1]]) as usize;
            if len > FRAME_LENGTH {
                return Err(CipherError::OversizedFrame(len));
            }
            let body_end = offset + 2 + len + TAG_LENGTH;
            if incoming.len() < body_end {
                break; // frame not fully arrived yet
            }
            let header = [incoming[offset], incoming[offset + 1]];
            let mut buf = incoming[offset + 2..offset + 2 + len].to_vec();
            let tag = Tag::from_slice(&incoming[offset + 2 + len..body_end]);
            self.in_cipher
                .decrypt_in_place_detached(&nonce_for(self.in_counter), &header, &mut buf, tag)
                .map_err(|_| CipherError::Auth)?;
            self.in_counter += 1;
            plaintext.extend_from_slice(&buf);
            offset = body_end;
        }
        incoming.drain(..offset);
        Ok(plaintext)
    }

    pub fn out_counter(&self) -> u64 {
        self.out_counter
    }

    pub fn in_counter(&self) -> u64 {
        self.in_counter
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn matches_pyatv_reference_ciphertext() {
        // key = 0x00..0x1f, nonce = 12 zero bytes, aad = u16le(len).
        let mut key = [0u8; 32];
        for (i, b) in key.iter_mut().enumerate() {
            *b = i as u8;
        }
        let mut framed = Framed::new(&key, &key);
        let wire = framed.seal(b"hello airplay");
        assert_eq!(
            wire,
            unhex("0d0070dd2e5dc2c6c7b861113000d6afbf0aa8d74264fb87115bcb42af0edb")
        );
    }

    #[test]
    fn round_trips_and_counts_frames() {
        let mut a = Framed::new(&[7u8; 32], &[9u8; 32]);
        let mut b = Framed::new(&[9u8; 32], &[7u8; 32]);

        let msg = vec![0xABu8; 2500]; // 1024 + 1024 + 452
        let wire = a.seal(&msg);
        assert_eq!(a.out_counter(), 3);

        let mut incoming = wire.clone();
        let plain = b.open(&mut incoming).unwrap();
        assert_eq!(plain, msg);
        assert_eq!(b.in_counter(), 3);
        assert!(incoming.is_empty());
    }

    #[test]
    fn partial_frames_are_buffered_not_lost() {
        let mut a = Framed::new(&[1u8; 32], &[2u8; 32]);
        let mut b = Framed::new(&[2u8; 32], &[1u8; 32]);

        let wire = a.seal(b"first frame contents");
        let (head, tail) = wire.split_at(10);

        let mut incoming = head.to_vec();
        assert!(b.open(&mut incoming).unwrap().is_empty(), "nothing complete yet");
        assert_eq!(incoming.len(), 10, "partial frame kept");

        incoming.extend_from_slice(tail);
        assert_eq!(b.open(&mut incoming).unwrap(), b"first frame contents");
    }

    #[test]
    fn tampering_fails_authentication() {
        let mut a = Framed::new(&[3u8; 32], &[4u8; 32]);
        let mut b = Framed::new(&[4u8; 32], &[3u8; 32]);
        let mut wire = a.seal(b"payload");
        let last = wire.len() - 1;
        wire[last] ^= 0xFF; // flip a tag bit
        assert!(matches!(b.open(&mut wire), Err(CipherError::Auth)));
    }

    #[test]
    fn oversized_length_is_rejected() {
        let mut b = Framed::new(&[5u8; 32], &[6u8; 32]);
        let mut wire = vec![0xFF, 0xFF]; // 65535 > 1024
        wire.extend_from_slice(&[0u8; 40]);
        assert!(matches!(
            b.open(&mut wire),
            Err(CipherError::OversizedFrame(65535))
        ));
    }
}
