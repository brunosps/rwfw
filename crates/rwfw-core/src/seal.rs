//! What the app keeps encrypted (R39): a value it has to read back, such as the secret of an
//! authenticator, where a hash does not serve.
//!
//! - AES-256-GCM with a random nonce, and a key of its own for each purpose, derived from
//!   `RWFW_SECRET_KEY`.
//! - A sealed value is bound to its owner: moved to another row, it does not open.
//! - A value names the key it was sealed with: after a change of `RWFW_SECRET_KEY` it does not open,
//!   and says why ([`SealError::UnknownKey`]).
//!
//! The text is `s1.<key id>.<base64url of the nonce and the ciphertext>`.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use sha2::{Digest, Sha256};

use crate::config::AppConfig;

const VERSION: &str = "s1";

/// The least characters of a `RWFW_SECRET_KEY` that encrypts.
pub const LEAST_SECRET: usize = 32;

/// Seals and opens the values of one purpose.
pub struct Sealer {
    purpose: &'static str,
    id: String,
    key: LessSafeKey,
}

/// Why a value did not open. None of them is a mistake of the person who typed something.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SealError {
    #[error("RWFW_SECRET_KEY is not set, and nothing is encrypted without it")]
    NoKey,
    #[error("it was sealed with another RWFW_SECRET_KEY")]
    UnknownKey,
    #[error("it does not open: it was changed, or it belongs to another owner")]
    Broken,
}

impl Sealer {
    /// The key of `purpose` (`"auth.totp"`): two purposes never open each other's values. A
    /// declared `development` or `test` without a secret derives one from the app's folder.
    pub fn new(config: &AppConfig, purpose: &'static str) -> Result<Self, SealError> {
        let secret = match config.secret_key() {
            Some(secret) => secret,
            None => of_the_folder(config).ok_or(SealError::NoKey)?,
        };
        let key = labelled(&secret, "rwfw.seal", purpose);
        let id = labelled(&secret, "rwfw.seal.id", purpose);
        Ok(Self {
            purpose,
            id: id[..4].iter().map(|byte| format!("{byte:02x}")).collect(),
            key: LessSafeKey::new(
                UnboundKey::new(&AES_256_GCM, &key).expect("AES-256 takes 32 bytes"),
            ),
        })
    }

    /// Encrypt `plain` for `owner` (the id of its row, or of its account).
    pub fn seal(&self, owner: &[u8], plain: &[u8]) -> String {
        use argon2::password_hash::rand_core::{OsRng, RngCore};
        let mut nonce = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce);
        let mut sealed = plain.to_vec();
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(self.bound(owner)),
                &mut sealed,
            )
            .expect("AES-GCM takes any value of the app");
        let mut out = nonce.to_vec();
        out.extend_from_slice(&sealed);
        format!("{VERSION}.{}.{}", self.id, URL_SAFE_NO_PAD.encode(out))
    }

    /// Decrypt what [`seal`](Self::seal) gave for the same `owner`.
    pub fn open(&self, owner: &[u8], sealed: &str) -> Result<Vec<u8>, SealError> {
        let mut parts = sealed.split('.');
        let (Some(VERSION), Some(id), Some(body), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(SealError::Broken);
        };
        if id != self.id {
            return Err(SealError::UnknownKey);
        }
        let mut body = URL_SAFE_NO_PAD
            .decode(body)
            .map_err(|_| SealError::Broken)?;
        if body.len() < NONCE_LEN {
            return Err(SealError::Broken);
        }
        let mut cipher = body.split_off(NONCE_LEN);
        let nonce = Nonce::try_assume_unique_for_key(&body).map_err(|_| SealError::Broken)?;
        let plain = self
            .key
            .open_in_place(nonce, Aad::from(self.bound(owner)), &mut cipher)
            .map_err(|_| SealError::Broken)?;
        Ok(plain.to_vec())
    }

    /// The length goes first, so no purpose and owner read as another pair.
    fn bound(&self, owner: &[u8]) -> Vec<u8> {
        let mut bound = (self.purpose.len() as u32).to_be_bytes().to_vec();
        bound.extend_from_slice(self.purpose.as_bytes());
        bound.extend_from_slice(owner);
        bound
    }
}

impl std::fmt::Debug for Sealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Sealer({})", self.purpose)
    }
}

fn labelled(secret: &[u8], label: &str, purpose: &str) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC takes any key length");
    mac.update(format!("{label}:{purpose}").as_bytes());
    mac.finalize().into_bytes().into()
}

/// The key of a machine of development or of a test without `RWFW_SECRET_KEY`.
fn of_the_folder(config: &AppConfig) -> Option<Vec<u8>> {
    let declared = config.is_env_declared() && (config.is_development() || config.env() == "test");
    if !config.is_test_harness() && !declared {
        return None;
    }
    let root = std::env::current_dir()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "rwfw-development".to_string());
    Some(Sha256::digest(format!("rwfw-seal:{root}").as_bytes()).to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sealer(pairs: &[(&str, &str)], purpose: &'static str) -> Result<Sealer, SealError> {
        let mut config = AppConfig::for_test("sqlite::memory:")
            .unwrap()
            .outside_the_harness()
            .with_override("env", "production")
            .unwrap();
        for (key, value) in pairs {
            config = config.with_override(key, *value).unwrap();
        }
        Sealer::new(&config, purpose)
    }

    const NOW: &str = "a key of the app with enough characters";
    const OLD: &str = "the key of before, long enough as well";

    #[test]
    fn a_value_opens_only_for_its_owner_and_its_purpose() {
        let totp = sealer(&[("secret_key", NOW)], "auth.totp").unwrap();
        let sealed = totp.seal(b"ana", b"the secret");
        assert!(sealed.starts_with("s1."), "{sealed}");
        assert!(!sealed.contains("secret"));
        assert_eq!(totp.open(b"ana", &sealed).unwrap(), b"the secret");
        assert_eq!(totp.open(b"bia", &sealed).unwrap_err(), SealError::Broken);
        let other = sealer(&[("secret_key", NOW)], "auth.oidc").unwrap();
        assert_eq!(
            other.open(b"ana", &sealed).unwrap_err(),
            SealError::UnknownKey
        );
        assert_ne!(sealed, totp.seal(b"ana", b"the secret"), "a new nonce");
    }

    #[test]
    fn one_byte_changed_does_not_open() {
        let totp = sealer(&[("secret_key", NOW)], "auth.totp").unwrap();
        let sealed = totp.seal(b"ana", b"the secret");
        let head = sealed.rfind('.').unwrap() + 1;
        let body = URL_SAFE_NO_PAD.decode(&sealed[head..]).unwrap();
        for at in 0..body.len() {
            let mut changed = body.clone();
            changed[at] ^= 1;
            let text = format!("{}{}", &sealed[..head], URL_SAFE_NO_PAD.encode(changed));
            assert_eq!(totp.open(b"ana", &text).unwrap_err(), SealError::Broken);
        }
        for text in ["", "s1", "s1.x", "s2.a.b", &format!("{sealed}.x")] {
            assert!(totp.open(b"ana", text).is_err(), "{text}");
        }
    }

    #[test]
    fn a_value_of_another_key_says_so() {
        let sealed = sealer(&[("secret_key", OLD)], "auth.totp")
            .unwrap()
            .seal(b"ana", b"x");
        let now = sealer(&[("secret_key", NOW)], "auth.totp").unwrap();
        assert_eq!(
            now.open(b"ana", &sealed).unwrap_err(),
            SealError::UnknownKey
        );
    }

    #[test]
    fn production_without_a_key_seals_nothing() {
        assert_eq!(sealer(&[], "auth.totp").unwrap_err(), SealError::NoKey);
    }

    #[test]
    fn no_debug_shows_a_value() {
        let totp = sealer(&[("secret_key", NOW)], "auth.totp").unwrap();
        assert_eq!(format!("{totp:?}"), "Sealer(auth.totp)");
    }
}
