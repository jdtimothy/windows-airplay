//! SRP-6a client for HAP, implemented directly so every byte matches the
//! reference Apple accepts.
//!
//! The RustCrypto `srp` crate implements RFC 5054 faithfully but pads `g`
//! inside the `H(N) ^ H(g)` term of the proof, while Apple's receivers (and
//! srptools, which pyatv pairs with successfully) hash the bare generator.
//! That single-value difference is invisible until a HomePod answers M3 with
//! HAP error `authentication`. The reference vector in the tests pins the
//! exact composition: fixed salt/`a`/`b`, expected `A`, `M1`, `K`.
//!
//! Parameters (HAP): group = RFC 5054 3072-bit, g = 5, hash = SHA-512,
//! username `Pair-Setup`, password = the pairing PIN (`3939` transient).

use num_bigint::BigUint;
use num_traits::Zero;
use sha2::{Digest, Sha512};

/// RFC 5054 Appendix A, 3072-bit group modulus (hex).
const PRIME_HEX: &str = "ffffffffffffffffc90fdaa22168c234c4c6628b80dc1cd129024e088a67cc74020bbea63b139b22514a08798e3404ddef9519b3cd3a431b302b0a6df25f14374fe1356d6d51c245e485b576625e7ec6f44c42e9a637ed6b0bff5cb6f406b7edee386bfb5a899fa5ae9f24117c4b1fe649286651ece45b3dc2007cb8a163bf0598da48361c55d39a69163fa8fd24cf5f83655d23dca3ad961c62f356208552bb9ed529077096966d670c354e4abc9804f1746c08ca18217c32905e462e36ce3be39e772c180e86039b2783a2ec07a28fb5c55df06f4c52c9de2bcbf6955817183995497cea956ae515d2261898fa051015728e5a8aaac42dad33170d04507a33a85521abdf1cba64ecfb850458dbef0a8aea71575d060c7db3970f85a6e1e4c7abf5ae8cdb0933d71e8c94e04a25619dcee3d2261ad2ee6bf12ffa06d98a0864d87602733ec86a64521f2b18177b200cbbe117577a615d6c770988c0bad946e208e24fa074e5ab3143db5bfce0fd108e4b82d120a93ad2caffffffffffffffff";
const GENERATOR: u32 = 5;

fn prime() -> BigUint {
    BigUint::parse_bytes(PRIME_HEX.as_bytes(), 16).expect("constant prime")
}

fn sha512(parts: &[&[u8]]) -> Vec<u8> {
    let mut h = Sha512::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().to_vec()
}

fn big(bytes: &[u8]) -> BigUint {
    BigUint::from_bytes_be(bytes)
}

fn be(n: &BigUint) -> Vec<u8> {
    n.to_bytes_be()
}

/// `PAD(x)` — left-pad to the modulus length.
fn pad(x: &BigUint) -> Vec<u8> {
    let n = be(&prime()).len();
    let mut out = be(x);
    if out.len() < n {
        let mut v = vec![0u8; n - out.len()];
        v.extend_from_slice(&out);
        out = v;
    }
    out
}

/// Minimal big-endian bytes, i.e. the integer's own representation — exactly
/// what srptools' `int_to_bytes` produces and what the receiver hashes.
fn even(bytes: &[u8]) -> Vec<u8> {
    let first = bytes.iter().position(|b| *b != 0).unwrap_or(bytes.len().saturating_sub(1));
    let trimmed = &bytes[first..];
    if trimmed.is_empty() {
        vec![0]
    } else {
        trimmed.to_vec()
    }
}

#[derive(Debug)]
pub enum SrpError {
    ProofMismatch,
    Arithmetic(String),
}

impl std::fmt::Display for SrpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SrpError::ProofMismatch => {
                write!(f, "SRP proof mismatch (wrong PIN or bad server proof)")
            }
            SrpError::Arithmetic(m) => write!(f, "SRP arithmetic error: {m}"),
        }
    }
}
impl std::error::Error for SrpError {}

/// Per-attempt SRP state. `a` must be fresh per pairing attempt.
pub struct Client {
    a: [u8; 32],
}

pub struct Outcome {
    /// `A = g^a mod N`, minimal big-endian.
    pub a_pub: Vec<u8>,
    /// `M1`, the client proof sent in M3.
    pub proof: Vec<u8>,
    /// `K = H(S)`; HKDF derives the stream keys from this.
    pub shared: Vec<u8>,
}

impl Client {
    pub fn new() -> Result<Client, SrpError> {
        let mut a = [0u8; 32];
        getrandom::fill(&mut a).map_err(|e| SrpError::Arithmetic(e.to_string()))?;
        Ok(Client { a })
    }

    fn a_int(&self) -> BigUint {
        big(&self.a)
    }

    /// `A = g^a mod N`, sent in M3.
    pub fn public(&self) -> Vec<u8> {
        be(&BigUint::from(GENERATOR).modpow(&self.a_int(), &prime()))
    }

    /// Everything derived from M2: `A`, `M1`, and `K`.
    fn derive(
        &self,
        b_pub: &[u8],
        salt: &[u8],
        username: &str,
        password: &str,
    ) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>), SrpError> {
        let n = prime();
        let g = BigUint::from(GENERATOR);

        // k = H(N | PAD(g))
        let k = big(&sha512(&[&be(&n), &pad(&g)]));

        // x = H(s | H(I | ":" | P))
        let identity = sha512(&[username.as_bytes(), b":", password.as_bytes()]);
        let x = big(&sha512(&[salt, &identity]));

        // u = H(PAD(A) | PAD(B))
        let a_pub = BigUint::from(GENERATOR).modpow(&self.a_int(), &n);
        let b = big(b_pub);
        if (&b % &n).is_zero() {
            return Err(SrpError::Arithmetic("server public key is 0 mod N".into()));
        }
        let u = big(&sha512(&[&pad(&a_pub), &pad(&b)]));

        // S = (B - k*g^x)^(a + u*x) mod N
        let gx = g.modpow(&x, &n);
        let base = (&b + &n - (&k * gx) % &n) % &n;
        let exp = &self.a_int() + &u * &x;
        let s = base.modpow(&exp, &n).to_bytes_be();

        // K = H(S)
        let kb = sha512(&[&even(&s)]);

        // M1 = H( (H(N) ^ H(g)) | H(I) | s | A | B | K )
        let hn = sha512(&[&be(&n)]);
        let hg = sha512(&[&be(&g)]);
        let xor: Vec<u8> = hn.iter().zip(hg.iter()).map(|(a, b)| a ^ b).collect();
        let m1 = sha512(&[
            &xor,
            &sha512(&[username.as_bytes()]),
            salt,
            &even(&a_pub.to_bytes_be()),
            &even(b_pub),
            &kb,
        ]);

        Ok((a_pub.to_bytes_be(), m1, kb))
    }

    /// Handle M2 (server salt + public key) and produce M3's proof.
    pub fn process(
        &self,
        b_pub: &[u8],
        salt: &[u8],
        username: &str,
        password: &str,
    ) -> Result<Outcome, SrpError> {
        let (a_pub, m1, k) = self.derive(b_pub, salt, username, password)?;
        Ok(Outcome {
            a_pub,
            proof: m1,
            shared: k,
        })
    }

    /// Check the server proof `M2 = H(A | M1 | K)` from M4.
    pub fn verify_server(&self, b_pub: &[u8], salt: &[u8], m2: &[u8]) -> Result<(), SrpError> {
        let (a_pub, m1, k) = self.derive(b_pub, salt, "Pair-Setup", "3939")?;
        let expected = sha512(&[&even(&a_pub), &m1, &k]);
        if expected == m2 {
            Ok(())
        } else {
            Err(SrpError::ProofMismatch)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    // Reference vector from srptools (what pyatv pairs with): fixed salt, a, b.
    #[test]
    fn matches_srptools_reference_vector() {
        let salt: Vec<u8> = (0..16u8).collect();
        let a: Vec<u8> = (32..64u8).collect();
        let b_pub = unhex(concat!(
            "3ad8b8e0a6006eae9b5557af4fa6f0c69c9e12199b1f2f1d508013c3939a91f23a2df2d60a7dacff",
            "46485d13543fec1fa79d1882e7c81a7a02749191552368789b7dc29419046cd16e1ced33ba5ce5",
            "56d3099a5e034a8599b11e0d46829758158a7a1daa75f86cec7d221bafae0d3ae2b873821d113b",
            "378f8f844832f9e89f97f897e74936b0f25ef2d67155f5693473c7c816e6298ecb4a686792ac3a",
            "503ffd9d1916c43806e2cfd9daaa7c68f18878bc63da0b4f9b447e0037f3c8cc09b8c863e1c072",
            "de6282f041ba60d43ef89decd1fb568430fdb53e64009d3b779693f77a4c528a31034778a69cc5",
            "d91af23501bd779c7f266722186889336c54ed9f9227e696702040be41d3671b5c1156a9d0e735",
            "bdb15eb66b643a03de09145a5feafec9deeb806a36b675640752876f65d37281b992d999b18b12",
            "e28bc88e36b383901c2d6b77c24b78bb7b7354216b48e959471c2ff7b6d2f6b48be1207ef2164d",
            "a92c7105c09d26f4413d4410bb1ec178de1f1a2da7a5643e875de4f856e66295"
        ));

        let client = Client {
            a: a.as_slice().try_into().unwrap(),
        };
        let out = client.process(&b_pub, &salt, "Pair-Setup", "3939").unwrap();

        assert_eq!(
            hex(&out.a_pub),
            concat!(
                "6823a16e8d3da8dda8a489cbe3a749a0381059e67fe720588d2abf43325a134c4f04f54ec63e53a8",
                "9701e337f53bddd7c4251b1efb7066710786abb4d657d14642d954734f2b2c683febf971038b9d63",
                "c9372664108ca8c06c7318f7e375fd86222602ee939a6df598fac3e65a384191556ff015fb2a484d",
                "901c12090f8bf5dd430d5b2fe9eadca8ab478d0e77835de48a5b7fdd79e2e39200495806a41095bb",
                "eea594d53def231f92f5536d89d42210c720b0e0ba45277a7c136179d7fc1c2cd8500abf42fb27",
                "7b31e4e111154f334e01b26d842d016a6f4b45d54eb43a7af8bad817ac4bd5e9a1b5870be4e8c6",
                "4a774d7cf99ed0df2d85a0d7dac8d7978fc09c4b05e840eb7c32ab8a0d3e76e954606c6f19f73f",
                "fbffdce10f0143d027a6a291de46f98ba1ef731fcde654cf6c35a3bc0239340b247250d2433c1a",
                "8653856283ec656b1dc4f6c78ab489aa46a07a1953b168b194c9517b3af831d8cb602574467095",
                "68fbd56bf2cfab568bc6428a0289c574b223835ddd3acf3bebd5ca8590"
            )
        );
        assert_eq!(
            hex(&out.proof),
            "c1742eff77fcc1269afc67e348f4142958df5150347e5bf3aedae38c407b372d774667affd1c0392f973a365688cb1520aa3e3a030729c1a529db72fc08dd854"
        );
        assert_eq!(
            hex(&out.shared),
            "dfcb5807485846fd930e705ffcdc74772557b6a648c64f4e277b5b36eb533314e12ee6a0888c8845e0e2dfc8f82bdb7a31ae000df5ec660515aae7747782e090"
        );
    }

    #[test]
    fn public_key_is_a_full_group_element() {
        let c = Client::new().unwrap();
        let a = c.public();
        assert!((380..=384).contains(&a.len()), "len={}", a.len());
    }

    #[test]
    fn fresh_ephemerals_differ() {
        assert_ne!(
            Client::new().unwrap().public(),
            Client::new().unwrap().public()
        );
    }

    #[test]
    fn zero_server_key_is_rejected() {
        let c = Client::new().unwrap();
        assert!(matches!(
            c.process(&[0u8], &[1, 2, 3], "Pair-Setup", "3939"),
            Err(SrpError::Arithmetic(_))
        ));
    }

    #[test]
    fn even_padding_matches_srptools_int_encoding() {
        assert_eq!(even(&[0x05]), vec![0x05]);
        assert_eq!(even(&[0x0f]), vec![0x0f]);
        assert_eq!(even(&[0x00, 0x00, 0x10]), vec![0x10]);
        assert_eq!(even(&[0x00, 0xab, 0xcd]), vec![0xab, 0xcd]);
        assert_eq!(even(&[0x00, 0x00]), vec![0x00]);
    }
}
