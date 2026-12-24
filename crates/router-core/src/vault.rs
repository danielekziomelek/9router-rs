//! Credential vault (1b): envelope encryption ported from
//! 9router-go `internal/vault` @`82f140b` (decolua JS has no
//! vault counterpart — checked 2026-12-24).
//!
//! Wire format is Go's exactly: a fresh random 32-byte DEK
//! encrypts the secret, the master key (KEK) encrypts the
//! DEK; both halves are base64-std of `nonce(12) ||
//! AES-256-GCM sealed`, no AAD. Rotating the master key
//! re-wraps DEKs only; ciphertext stays byte-identical.
//!
//! Opt-in by env only (Jayden/Snap 1b scope): `ROUTER_MASTER_KEY`
//! (+ `ROUTER_MASTER_KEY_PREVIOUS` for reversible rotation),
//! base64 32-byte. Absent = plaintext exactly as before.
//! Malformed = refuse to seal (never silently plaintext-seal
//! or overwrite sealed material); doctor reports ERROR.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};

/// Env names (Go `MasterKeyEnv` / `PreviousMasterKeyEnv`).
pub const MASTER_KEY_ENV: &str = "ROUTER_MASTER_KEY";
pub const PREVIOUS_MASTER_KEY_ENV: &str = "ROUTER_MASTER_KEY_PREVIOUS";
/// AES-256 key length (Go `KeySize`).
pub const KEY_SIZE: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultError {
    /// No master key configured (Go `ErrDisabled`).
    Disabled,
    /// GCM authentication failed (Go `ErrTampered`): tampered
    /// ciphertext or wrong master key.
    Tampered,
    /// Malformed input, Go-shaped message.
    Malformed(String),
}

impl std::fmt::Display for VaultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disabled => write!(f, "vault: no master key configured"),
            Self::Tampered => write!(f, "vault: authentication failed"),
            Self::Malformed(message) => write!(f, "{message}"),
        }
    }
}
impl std::error::Error for VaultError {}

/// Envelope vault state. `malformed` names the env var whose
/// value was present but unusable: sealing is refused and
/// doctor errors, where Go only warns and stays plaintext —
/// 1b scope hardens this so a typo'd key cannot silently
/// downgrade new secrets to plaintext.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Vault {
    current: Option<[u8; KEY_SIZE]>,
    previous: Option<[u8; KEY_SIZE]>,
    pub malformed: Option<String>,
    pub previous_malformed: Option<String>,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vault")
            .field("current", &self.current.is_some())
            .field("previous", &self.previous.is_some())
            .field("malformed", &self.malformed)
            .field("previous_malformed", &self.previous_malformed)
            .finish()
    }
}

impl Vault {
    #[must_use]
    pub fn new(master_key: [u8; KEY_SIZE]) -> Self {
        Self {
            current: Some(master_key),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn disabled() -> Self {
        Self::default()
    }

    /// Build from env (Go `NewFromEnv`, hardened malformed
    /// handling per 1b scope). Blank counts as absent.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_values(
            std::env::var(MASTER_KEY_ENV).ok().as_deref(),
            std::env::var(PREVIOUS_MASTER_KEY_ENV).ok().as_deref(),
        )
    }

    #[must_use]
    pub fn from_values(current: Option<&str>, previous: Option<&str>) -> Self {
        let mut vault = Self::default();
        match decode_env_key(MASTER_KEY_ENV, current) {
            Ok(key) => vault.current = key,
            Err(name) => vault.malformed = Some(name),
        }
        match decode_env_key(PREVIOUS_MASTER_KEY_ENV, previous) {
            Ok(key) => vault.previous = key,
            Err(name) => vault.previous_malformed = Some(name),
        }
        vault
    }

    #[must_use]
    pub fn enabled(&self) -> bool {
        self.current.is_some() && self.malformed.is_none()
    }

    /// Previous key only: opens sealed material but cannot
    /// seal new plaintext (no current master).
    #[must_use]
    pub fn previous_only(&self) -> bool {
        self.current.is_none() && self.malformed.is_none() && self.previous.is_some()
    }

    /// Can open sealed material (current or previous key).
    #[must_use]
    pub fn can_open(&self) -> bool {
        self.current.is_some() || self.previous.is_some()
    }

    /// Seal plaintext: `(wrapped_dek_b64, ciphertext_b64)`.
    pub fn seal(&self, plaintext: &str) -> Result<(String, String), VaultError> {
        let Some(master) = self.current.filter(|_| self.malformed.is_none()) else {
            return Err(VaultError::Disabled);
        };
        let dek = random_bytes::<KEY_SIZE>()?;
        let sealed = seal_with(&dek, plaintext.as_bytes())?;
        let wrapped = seal_with(&master, &dek)?;
        Ok((b64_encode(&wrapped), b64_encode(&sealed)))
    }

    /// Open a sealed pair. Empty wrapped DEK returns the
    /// ciphertext unchanged (Go passthrough for unsealed rows).
    pub fn open(&self, wrapped_dek: &str, ciphertext: &str) -> Result<String, VaultError> {
        if wrapped_dek.is_empty() {
            return Ok(ciphertext.to_string());
        }
        if !self.can_open() {
            return Err(VaultError::Disabled);
        }
        let dek = self.unwrap_dek(wrapped_dek)?;
        let raw = b64_decode(ciphertext.trim())
            .map_err(|e| VaultError::Malformed(format!("vault.Open: {e}")))?;
        let plain =
            open_with(&dek, &raw).map_err(|e| VaultError::Malformed(format!("vault.Open: {e}")))?;
        String::from_utf8(plain)
            .map_err(|_| VaultError::Malformed("vault.Open: plaintext is not UTF-8".into()))
    }

    /// Re-wrap a wrapped DEK under `new_master_key`;
    /// ciphertext untouched (Go `Rewrap`).
    pub fn rewrap(
        &self,
        wrapped_dek: &str,
        new_master_key: &[u8; KEY_SIZE],
    ) -> Result<String, VaultError> {
        if !self.enabled() {
            return Err(VaultError::Disabled);
        }
        let dek = self.unwrap_dek(wrapped_dek)?;
        Ok(b64_encode(&seal_with(new_master_key, &dek)?))
    }

    /// Install a new master key, retiring current to previous
    /// (Go `Rotate`).
    pub fn rotate(&mut self, new_master_key: [u8; KEY_SIZE]) -> Result<(), VaultError> {
        if !self.enabled() {
            return Err(VaultError::Disabled);
        }
        self.previous = self.current;
        self.current = Some(new_master_key);
        Ok(())
    }

    fn unwrap_dek(&self, wrapped_dek: &str) -> Result<[u8; KEY_SIZE], VaultError> {
        let raw = b64_decode(wrapped_dek.trim())
            .map_err(|e| VaultError::Malformed(format!("vault.unwrapDEK: {e}")))?;
        for key in [self.current, self.previous].into_iter().flatten() {
            if let Ok(dek) = open_with(&key, &raw)
                && let Ok(dek) = <[u8; KEY_SIZE]>::try_from(dek.as_slice())
            {
                return Ok(dek);
            }
        }
        Err(VaultError::Malformed(
            "vault.unwrapDEK: vault: authentication failed".into(),
        ))
    }
}

/// Decode an operator-supplied master key (Go
/// `DecodeMasterKey`): base64, exactly 32 bytes.
pub fn decode_master_key(encoded: &str) -> Result<[u8; KEY_SIZE], VaultError> {
    let raw = encoded.trim();
    if raw.is_empty() {
        return Err(VaultError::Malformed("no master key configured".into()));
    }
    let key = b64_decode(raw).map_err(|e| VaultError::Malformed(format!("masterKey: {e}")))?;
    <[u8; KEY_SIZE]>::try_from(key.as_slice()).map_err(|_| {
        VaultError::Malformed(format!(
            "masterKey must decode to {KEY_SIZE} bytes, got {}",
            key.len()
        ))
    })
}

fn decode_env_key(name: &str, value: Option<&str>) -> Result<Option<[u8; KEY_SIZE]>, String> {
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let key = b64_decode(raw).map_err(|_| name.to_string())?;
    <[u8; KEY_SIZE]>::try_from(key.as_slice())
        .map(Some)
        .map_err(|_| name.to_string())
}

fn seal_with(key: &[u8; KEY_SIZE], plaintext: &[u8]) -> Result<Vec<u8>, VaultError> {
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*key));
    let nonce_bytes = random_bytes::<12>()?;
    let nonce = Nonce::from(nonce_bytes);
    let sealed = cipher
        .encrypt(&nonce, plaintext)
        .map_err(|_| VaultError::Tampered)?;
    let mut out = nonce_bytes.to_vec();
    out.extend_from_slice(&sealed);
    Ok(out)
}

fn open_with(key: &[u8; KEY_SIZE], sealed: &[u8]) -> Result<Vec<u8>, VaultError> {
    if sealed.len() < 12 {
        return Err(VaultError::Tampered);
    }
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*key));
    cipher
        .decrypt(
            &Nonce::from(<[u8; 12]>::try_from(&sealed[..12]).expect("12")),
            &sealed[12..],
        )
        .map_err(|_| VaultError::Tampered)
}

fn random_bytes<const N: usize>() -> Result<[u8; N], VaultError> {
    use std::io::Read as _;
    let mut buf = [0u8; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut buf))
        .map_err(|e| VaultError::Malformed(format!("vault: read randomness: {e}")))?;
    Ok(buf)
}

// Base64 standard encoding with padding (Go StdEncoding).
const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[must_use]
pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Base64-std decode with Go `StdEncoding.DecodeString`
/// semantics exactly (recorded leg, seed 20261225): `\r`/`\n`
/// are ignored anywhere, padding only closes the final
/// quantum, and errors name the offending input byte.
pub fn b64_decode(text: &str) -> Result<Vec<u8>, String> {
    let err = |at: usize| format!("decode base64: illegal base64 data at input byte {at}");
    let value = |byte: u8| {
        B64.iter()
            .position(|&c| c == byte)
            .map(|p| u32::try_from(p).unwrap_or(0))
    };
    // Significant bytes with their original positions.
    let sig: Vec<(u8, usize)> = text
        .bytes()
        .enumerate()
        .filter(|(_, b)| !matches!(b, b'\r' | b'\n'))
        .map(|(i, b)| (b, i))
        .collect();
    let mut out = Vec::with_capacity(sig.len() / 4 * 3);
    let mut i = 0;
    while i < sig.len() {
        let rem = &sig[i..];
        if rem.len() < 4 {
            // Truncated final quantum (Go decodeQuantum):
            // bad first/second byte errors at itself, a lone
            // trailing pad at end-of-input, anything else at
            // the quantum start.
            if value(rem[0].0).is_none() {
                return Err(err(rem[0].1));
            }
            if rem.len() >= 2 && value(rem[1].0).is_none() {
                return Err(err(rem[1].1));
            }
            if rem.len() == 3 {
                if rem[2].0 == b'=' {
                    return Err(err(text.len()));
                }
                if value(rem[2].0).is_none() {
                    return Err(err(rem[2].1));
                }
            }
            // Go offsets this error by one when the truncated
            // quantum's raw span contains a skipped newline.
            let nl = text[rem[0].1..].bytes().any(|b| matches!(b, b'\r' | b'\n'));
            return Err(err(rem[0].1 + usize::from(nl)));
        }
        let q = &rem[..4];
        let mut vals = [0u32; 4];
        let mut pad = 0usize;
        for (j, &(byte, at)) in q.iter().enumerate() {
            if byte == b'=' {
                // Pad only at positions 2..4, and position 2
                // requires position 3 to pad too.
                if j < 2 || (j == 2 && q[3].0 != b'=') {
                    return Err(err(at));
                }
                pad += 1;
            } else if pad > 0 {
                return Err(err(q[4 - pad].1));
            } else {
                vals[j] = value(byte).ok_or_else(|| err(at))?;
            }
        }
        let n = (vals[0] << 18) | (vals[1] << 12) | (vals[2] << 6) | vals[3];
        out.push(u8::try_from(n >> 16).unwrap_or(0));
        if pad < 2 {
            out.push(u8::try_from((n >> 8) & 0xff).unwrap_or(0));
        }
        if pad < 1 {
            out.push(u8::try_from(n & 0xff).unwrap_or(0));
        }
        i += 4;
        if pad > 0 && i < sig.len() {
            return Err(err(sig[i].1));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(byte: u8) -> [u8; KEY_SIZE] {
        [byte; KEY_SIZE]
    }

    #[test]
    fn seal_open_round_trip_and_wrong_key() {
        let vault = Vault::new(key(7));
        let (wrapped, ciphertext) = vault.seal("synthetic-secret").expect("seal");
        assert!(!ciphertext.contains("synthetic"));
        assert_eq!(
            vault.open(&wrapped, &ciphertext).expect("open"),
            "synthetic-secret"
        );
        let wrong = Vault::new(key(9));
        assert!(wrong.open(&wrapped, &ciphertext).is_err());
        // Fresh DEK+nonce per seal.
        let (wrapped2, ciphertext2) = vault.seal("synthetic-secret").expect("seal2");
        assert_ne!(wrapped, wrapped2);
        assert_ne!(ciphertext, ciphertext2);
        // Empty wrapped DEK passthrough (Go).
        assert_eq!(vault.open("", "plain").expect("pass"), "plain");
        // Disabled refuses seal.
        assert_eq!(Vault::disabled().seal("x"), Err(VaultError::Disabled));
    }

    #[test]
    fn previous_key_opens_and_rewrap_rotates() {
        let old = Vault::new(key(1));
        let (wrapped, ciphertext) = old.seal("s3cret-synthetic").expect("seal");
        let mut rotated =
            Vault::from_values(Some(&b64_encode(&key(2))), Some(&b64_encode(&key(1))));
        assert_eq!(
            rotated.open(&wrapped, &ciphertext).expect("prev open"),
            "s3cret-synthetic"
        );
        let rewrapped = rotated.rewrap(&wrapped, &key(3)).expect("rewrap");
        assert_ne!(rewrapped, wrapped);
        rotated.rotate(key(3)).expect("rotate");
        assert_eq!(
            rotated.open(&rewrapped, &ciphertext).expect("new open"),
            "s3cret-synthetic"
        );
    }

    #[test]
    fn decode_master_key_rules() {
        assert!(decode_master_key("").is_err());
        assert!(decode_master_key("!!!").is_err());
        assert!(decode_master_key(&b64_encode(&[1u8; 16])).is_err());
        assert_eq!(decode_master_key(&b64_encode(&key(5))).expect("ok"), key(5));
        let malformed = Vault::from_values(Some("not-base64!!"), None);
        assert!(!malformed.enabled());
        assert_eq!(malformed.malformed.as_deref(), Some(MASTER_KEY_ENV));
        assert!(malformed.seal("x").is_err());
        let absent = Vault::from_values(Some("  "), None);
        assert!(!absent.enabled() && absent.malformed.is_none());
    }

    #[test]
    fn cross_vector_node_envelope_opens() {
        // Independent Node crypto vector (fixed master 0x07*32,
        // DEK 0x03*32, nonces 0x01/0x02*12): Go wire format
        // nonce||GCM, base64 std. Generated 2026-12-24.
        let vault = Vault::new(key(7));
        assert_eq!(
            vault
                .open(
                    "AQEBAQEBAQEBAQEBdeKKtJO87w3S198iczRzMqv4F/cblDgQWzJAYWW3NbhT/TNCRaBB0NKpIw6dFWzO",
                    "AgICAgICAgICAgICMS8JpBGYgkzcOHiv2MjmfcFBthEsEW648yl7NVUix0k=",
                )
                .expect("cross open"),
            "synthetic-secret"
        );
    }

    #[test]
    fn b64_vectors() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(b64_encode(plain.as_bytes()), encoded);
            assert_eq!(b64_decode(encoded).expect("decode"), plain.as_bytes());
        }
        // Go StdEncoding error positions + newline skipping
        // (recorded leg seed 20261225).
        for (input, at) in [
            ("Zg", 0),
            ("Zg=", 3),
            ("Z===", 1),
            ("Zm9v!bcd", 4),
            ("Zm=v", 2),
            ("====", 0),
            ("Zg==Zg==", 4),
            ("Zm9vYg", 4),
            ("Zm9vYg=", 7),
            ("o=Zt", 1),
        ] {
            assert_eq!(
                b64_decode(input),
                Err(format!(
                    "decode base64: illegal base64 data at input byte {at}"
                )),
                "{input}"
            );
        }
        assert_eq!(b64_decode("Zm9v\nZm9v").expect("nl"), b"foofoo");
        assert_eq!(b64_decode("Zg\n==").expect("nl pad"), b"f");
        assert_eq!(b64_decode("Zh==").expect("pad bits"), b"f");
    }
}
