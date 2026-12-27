//! The codes of an authenticator app: TOTP (RFC 6238) with SHA-1, 6 digits and 30 seconds, the one
//! profile every app follows. Several of them ignore any other and show a wrong code without a
//! word, so nothing here is an option.
//!
//! The functions take the time: [`rwfw_core::clock::now`] is read by who calls them, once.

use std::time::Duration;

use chrono::{DateTime, Utc};
use data_encoding::BASE32_NOPAD;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};

/// How long a code is the one the app shows.
pub const STEP: Duration = Duration::from_secs(30);
const DIGITS: u32 = 6;
/// The steps around the one of now a code is taken from: one of delay, one of a clock ahead.
const WINDOW: i64 = 1;
/// 160 bits, what RFC 4226 recommends.
const SECRET_BYTES: usize = 20;

/// The secret an authenticator shares with the app. It goes neither to JSON nor to text, and its
/// `Debug` hides it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(Vec<u8>);

impl Secret {
    pub fn generate() -> Self {
        let mut bytes = vec![0u8; SECRET_BYTES];
        SystemRandom::new()
            .fill(&mut bytes)
            .expect("the random generator of the system");
        Self(bytes)
    }

    pub(crate) fn from_bytes(bytes: Vec<u8>) -> Option<Self> {
        (bytes.len() == SECRET_BYTES).then_some(Self(bytes))
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// In base 32, for the page that sets the authenticator up. Whoever renders it marks the page
    /// with `sensitive`.
    pub fn reveal(&self) -> String {
        BASE32_NOPAD.encode(&self.0)
    }

    /// The link the QR holds, and the one that opens the app on the same phone.
    pub fn uri(&self, issuer: &str, account: &str) -> String {
        // `:` parts the two in the label, and neither may have one.
        let issuer = issuer.replace(':', " ");
        let account = account.replace(':', " ");
        let (issuer, account) = (encode(issuer.trim()), encode(account.trim()));
        format!(
            "otpauth://totp/{issuer}:{account}?secret={}&issuer={issuer}&algorithm=SHA1&digits=6&period=30",
            self.reveal()
        )
    }

    /// The code of `step`.
    pub fn code(&self, step: i64) -> String {
        format!("{:06}", self.number(step))
    }

    /// The step whose code `typed` is, around `now`: who calls this takes only one newer than the
    /// last one used. Every step is computed, and compared, whatever matched: the time it takes
    /// says nothing.
    pub fn check(&self, typed: &str, now: DateTime<Utc>) -> Option<i64> {
        let typed = digits(typed)?;
        let current = step_of(now);
        (current - WINDOW..=current + WINDOW).fold(None, |found, step| {
            match self.number(step) == typed {
                true => Some(step),
                false => found,
            }
        })
    }

    /// RFC 4226, 5.3: the HMAC of the counter, cut where its last byte points.
    fn number(&self, step: i64) -> u32 {
        let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &self.0);
        let tag = hmac::sign(&key, &step.to_be_bytes());
        let tag = tag.as_ref();
        let at = usize::from(tag[tag.len() - 1] & 0x0f);
        let cut = u32::from_be_bytes([tag[at] & 0x7f, tag[at + 1], tag[at + 2], tag[at + 3]]);
        cut % 10u32.pow(DIGITS)
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// The step `at` is in.
pub fn step_of(at: DateTime<Utc>) -> i64 {
    at.timestamp().div_euclid(STEP.as_secs() as i64)
}

/// Six digits, with the spaces and hyphens a person pastes: `123 456`.
fn digits(typed: &str) -> Option<u32> {
    let typed: String = typed
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    let six = typed.len() == DIGITS as usize && typed.bytes().all(|b| b.is_ascii_digit());
    six.then(|| typed.parse().ok()).flatten()
}

/// Percent-encoding of a part of the link: some apps read `+` as a plus, so a space is `%20`.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The secret of the vectors of RFC 4226 and RFC 6238 (SHA-1).
    fn rfc() -> Secret {
        Secret(b"12345678901234567890".to_vec())
    }

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(seconds, 0).unwrap()
    }

    #[test]
    fn the_vectors_of_rfc_4226() {
        let codes: Vec<String> = (0..10).map(|step| rfc().code(step)).collect();
        assert_eq!(
            codes,
            [
                "755224", "287082", "359152", "969429", "338314", "254676", "287922", "162583",
                "399871", "520489"
            ]
        );
    }

    /// The RFC gives 8 digits; these are their last 6.
    #[test]
    fn the_vectors_of_rfc_6238() {
        for (seconds, code) in [
            (59, "287082"),
            (1_111_111_109, "081804"),
            (1_111_111_111, "050471"),
            (1_234_567_890, "005924"),
            (2_000_000_000, "279037"),
            (20_000_000_000, "353130"),
        ] {
            assert_eq!(rfc().code(step_of(at(seconds))), code, "{seconds}");
            assert_eq!(rfc().check(code, at(seconds)), Some(step_of(at(seconds))));
        }
    }

    #[test]
    fn one_step_to_each_side_and_no_more() {
        let now = at(1_800_000_000);
        let step = step_of(now);
        let secret = rfc();
        for away in -3..=3 {
            let expected = (-1..=1).contains(&away).then_some(step + away);
            assert_eq!(secret.check(&secret.code(step + away), now), expected);
        }
    }

    #[test]
    fn a_code_is_taken_as_people_paste_it() {
        let now = at(59);
        for typed in ["287082", " 287 082 ", "287-082", "287\u{a0}082"] {
            assert_eq!(rfc().check(typed, now), Some(1), "{typed:?}");
        }
        for typed in ["", "28708", "2870822", "28708a", "٢٨٧٠٨٢", "+87082"] {
            assert_eq!(rfc().check(typed, now), None, "{typed:?}");
        }
    }

    #[test]
    fn a_secret_is_new_and_comes_back_from_its_bytes() {
        let secret = Secret::generate();
        assert_eq!(secret.reveal().len(), 32);
        assert_ne!(secret, Secret::generate());
        assert_eq!(Secret::from_bytes(secret.bytes().to_vec()), Some(secret));
        assert_eq!(Secret::from_bytes(vec![0; 19]), None);
    }

    #[test]
    fn the_link_has_the_name_twice_and_no_stray_colon() {
        assert_eq!(
            rfc().uri("Loja: Norte & Cia", "ana+1@example.com"),
            "otpauth://totp/Loja%20%20Norte%20%26%20Cia:ana%2B1%40example.com\
             ?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=Loja%20%20Norte%20%26%20Cia\
             &algorithm=SHA1&digits=6&period=30"
        );
    }

    #[test]
    fn debug_hides_the_secret() {
        assert_eq!(format!("{:?}", rfc()), "Secret(..)");
    }
}
