//! The value of a token: `{prefix}_` and 52 letters and digits, from 32 random bytes.

use argon2::password_hash::rand_core::{OsRng, RngCore};

const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
/// 32 bytes in base 32.
const LENGTH: usize = 52;
/// How much of the value a page shows, after the prefix and the `_`.
const SHOWN: usize = 4;

/// The value of a new token, to show once. It goes neither to JSON nor to text, and its `Debug`
/// hides it: [`reveal`](Self::reveal) is the only way out.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    /// The value. Whoever renders it marks the page with `sensitive`.
    pub fn reveal(&self) -> &str {
        &self.0
    }

    /// What the database keeps of it.
    pub(crate) fn hash(&self) -> String {
        crate::auth::token_hash(&self.0)
    }

    /// The start a page shows: `cs_k3f7`.
    pub(crate) fn hint(&self) -> String {
        self.0[..self.0.len() - LENGTH + SHOWN].to_string()
    }

    pub(crate) fn generate(prefix: &str) -> Secret {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        Secret(format!("{prefix}_{}", base32(&bytes)))
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

fn base32(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 8 / 5 + 1);
    let (mut held, mut bits) = (0u32, 0);
    for byte in bytes {
        held = held << 8 | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[(held >> bits & 31) as usize] as char);
        }
        held &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(ALPHABET[(held << (5 - bits) & 31) as usize] as char);
    }
    out
}

/// Whether `value` has the exact form of a token of the app. Another `Bearer` is not ours, even
/// one that starts alike: a device's credential the app checks itself.
pub(crate) fn is_form(prefix: &str, value: &str) -> bool {
    value
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix('_'))
        .is_some_and(|rest| {
            rest.len() == LENGTH
                && rest
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_has_the_form_and_hides() {
        let secret = Secret::generate("cs");
        let value = secret.reveal();
        assert_eq!(value.len(), 3 + LENGTH);
        assert!(is_form("cs", value));
        assert_eq!(secret.hint(), value[..7]);
        assert_eq!(secret.hash().len(), 64);
        assert_eq!(format!("{secret:?}"), "Secret(..)");
        assert_ne!(value, Secret::generate("cs").reveal());
    }

    #[test]
    fn only_the_exact_form_is_ours() {
        let rest = "a".repeat(LENGTH);
        assert!(is_form("cs", &format!("cs_{rest}")));
        for other in [
            format!("cs{rest}"),
            format!("cs_{rest}a"),
            format!("cs_{}", &rest[1..]),
            format!("css_{rest}"),
            format!("CS_{rest}"),
            format!("cs_{}A", &rest[1..]),
            format!("cs_{}_", &rest[1..]),
            String::new(),
        ] {
            assert!(!is_form("cs", &other), "{other}");
        }
    }

    #[test]
    fn base32_is_the_one_of_rfc_4648() {
        assert_eq!(base32(b""), "");
        assert_eq!(base32(b"f"), "my");
        assert_eq!(base32(b"foobar"), "mzxw6ytboi");
        assert_eq!(base32(&[255; 32]).len(), LENGTH);
    }
}
