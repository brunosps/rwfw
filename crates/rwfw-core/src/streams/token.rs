//! The token of a channel: what `channel()` writes in a page and the stream checks.
//!
//! `1.<t>.<u>.<c>.<mac>`, five fields split by `.`:
//!
//! - `1`, the version;
//! - `t`, when the page's request arrived, in milliseconds of the system clock, base 36;
//! - `u`, the first 8 bytes of `HMAC(subkey, "u:" + the session's user id)` in base64url, or
//!   `-` without a session: the page's session, without the id in every access log;
//! - `c`, the channel's name, which may hold dots;
//! - `mac`, the first 16 bytes of `HMAC-SHA256(subkey, everything before the last dot)`, in
//!   base64url.
//!
//! A reader splits off the first three fields and the last one; what is left is `c`.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// The version this build writes and reads.
pub(crate) const VERSION: &str = "1";

/// The `u` of a token without a session.
pub(crate) const NOBODY: &str = "-";

/// The key of the streams: `HMAC(base, "rwfw.streams:" + env)`, so a secret copied from staging
/// to production does not make one's tokens good on the other.
pub(crate) fn subkey(base: &[u8], env: &str) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(base).expect("HMAC takes any key length");
    mac.update(format!("rwfw.streams:{env}").as_bytes());
    mac.finalize().into_bytes().into()
}

/// The `u` of a session's user: 11 characters, or [`NOBODY`].
pub(crate) fn user_tag(key: &[u8; 32], user: Option<uuid::Uuid>) -> String {
    let Some(user) = user else {
        return NOBODY.to_string();
    };
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC takes any key length");
    mac.update(format!("u:{user}").as_bytes());
    URL_SAFE_NO_PAD.encode(&mac.finalize().into_bytes()[..8])
}

fn mac_of(key: &[u8; 32], signed: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC takes any key length");
    mac.update(signed.as_bytes());
    URL_SAFE_NO_PAD.encode(&mac.finalize().into_bytes()[..16])
}

/// The token of `channel` for a page whose request arrived at `t` (ms), with the session's
/// user tag `u` ([`user_tag`]).
pub(crate) fn sign(key: &[u8; 32], t: u64, u: &str, channel: &str) -> String {
    let signed = format!("{VERSION}.{}.{u}.{channel}", base36(t));
    let mac = mac_of(key, &signed);
    format!("{signed}.{mac}")
}

/// A token whose signature holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token {
    pub t: u64,
    pub u: String,
    pub channel: String,
}

/// Why a token does not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenError {
    /// Not a token of any version this build knows, or a field out of shape.
    Form,
    /// Well formed, with a signature of another key: the key changed, or the process restarted
    /// without a secret. The page gets new tokens with a refresh.
    Key,
}

/// The fields of `text`, read without checking the signature: `(version, t, u, channel, mac)`.
fn fields(text: &str) -> Option<(&str, &str, &str, &str, &str)> {
    let mut head = text.splitn(4, '.');
    let version = head.next()?;
    let t = head.next()?;
    let u = head.next()?;
    let rest = head.next()?;
    let (channel, mac) = rest.rsplit_once('.')?;
    if channel.is_empty() {
        return None;
    }
    Some((version, t, u, channel, mac))
}

/// Check `text` against `key`.
pub(crate) fn verify(key: &[u8; 32], text: &str) -> Result<Token, TokenError> {
    let (version, t, u, channel, mac) = fields(text).ok_or(TokenError::Form)?;
    if version != VERSION {
        return Err(TokenError::Form);
    }
    let t = parse_base36(t).ok_or(TokenError::Form)?;
    let user_ok = u == NOBODY
        || (u.len() == 11
            && u.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    let mac_ok = mac.len() == 22
        && mac
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let channel_ok = channel.len() <= super::channels::MAX_NAME
        && channel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
    if !(user_ok && mac_ok && channel_ok) {
        return Err(TokenError::Form);
    }
    let signed = &text[..text.len() - mac.len() - 1];
    let expected = mac_of(key, signed);
    // Constant time: the comparison does not stop at the first difference.
    let same = expected.len() == mac.len()
        && expected
            .bytes()
            .zip(mac.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0;
    if !same {
        return Err(TokenError::Key);
    }
    Ok(Token {
        t,
        u: u.to_string(),
        channel: channel.to_string(),
    })
}

fn base36(mut value: u64) -> String {
    if value == 0 {
        return "0".to_string();
    }
    let mut digits = Vec::new();
    while value > 0 {
        let digit = (value % 36) as u8;
        digits.push(if digit < 10 {
            b'0' + digit
        } else {
            b'a' + digit - 10
        });
        value /= 36;
    }
    digits.reverse();
    String::from_utf8(digits).expect("ASCII")
}

fn parse_base36(text: &str) -> Option<u64> {
    if text.is_empty()
        || text.len() > 13
        || !text
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
    {
        return None;
    }
    u64::from_str_radix(text, 36).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> [u8; 32] {
        subkey(b"secret", "test")
    }

    #[test]
    fn a_token_round_trips() {
        let key = key();
        let user = uuid::Uuid::now_v7();
        let u = user_tag(&key, Some(user));
        assert_eq!(u.len(), 11);
        let text = sign(&key, 1_766_123_456_789, &u, "shop.orders.12345");
        assert!(text.starts_with("1."));
        assert!(text.len() < 70, "{text}");
        let token = verify(&key, &text).unwrap();
        assert_eq!(token.t, 1_766_123_456_789);
        assert_eq!(token.u, u);
        assert_eq!(token.channel, "shop.orders.12345");
        let anonymous = sign(&key, 7, NOBODY, "blog.posts");
        assert_eq!(verify(&key, &anonymous).unwrap().u, NOBODY);
    }

    #[test]
    fn a_tampered_token_fails() {
        let key = key();
        let text = sign(&key, 99, NOBODY, "shop.orders.1");
        let swapped = text.replace("shop.orders.1", "shop.orders.2");
        assert_eq!(verify(&key, &swapped), Err(TokenError::Key));
        let other = subkey(b"secret", "production");
        assert_eq!(verify(&other, &text), Err(TokenError::Key));
        assert_eq!(
            verify(&key, &text.replacen("1.", "2.", 1)),
            Err(TokenError::Form)
        );
        for bad in [
            "",
            "1",
            "1.x.-.c",
            "1.2.-..AAAAAAAAAAAAAAAAAAAAAA",
            "garbage.with.dots.a.b",
        ] {
            assert_eq!(verify(&key, bad), Err(TokenError::Form), "{bad}");
        }
    }

    #[test]
    fn the_subkey_depends_on_the_env_and_the_tag_on_the_user() {
        assert_ne!(subkey(b"s", "staging"), subkey(b"s", "production"));
        let key = key();
        let a = user_tag(&key, Some(uuid::Uuid::now_v7()));
        let b = user_tag(&key, Some(uuid::Uuid::now_v7()));
        assert_ne!(a, b);
        assert_eq!(user_tag(&key, None), NOBODY);
    }

    #[test]
    fn base36_round_trips() {
        for value in [0, 1, 35, 36, 1_766_123_456_789, u64::MAX] {
            assert_eq!(parse_base36(&base36(value)), Some(value));
        }
    }
}
