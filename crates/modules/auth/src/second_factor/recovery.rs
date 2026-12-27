//! The recovery codes: what lets a person in who lost the phone, once each.
//!
//! 16 characters of Crockford's base 32 (80 random bits), which has no letter that looks like
//! another. The table keeps the SHA-256 of the code with the account's id: without the id, one
//! guess would try every account of a stolen table at once.

use ring::rand::{SecureRandom, SystemRandom};
use uuid::Uuid;

/// How many a person gets.
pub const COUNT: usize = 10;
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const LENGTH: usize = 16;
const GROUP: usize = 4;

/// A code, to show once. It goes neither to JSON nor to text, and its `Debug` hides it.
#[derive(Clone, PartialEq, Eq)]
pub struct RecoveryCode(String);

impl RecoveryCode {
    /// The codes of one person, all different.
    pub fn generate() -> Vec<Self> {
        let mut codes: Vec<Self> = Vec::with_capacity(COUNT);
        while codes.len() < COUNT {
            let mut bytes = [0u8; LENGTH];
            SystemRandom::new()
                .fill(&mut bytes)
                .expect("the random generator of the system");
            let code = bytes
                .iter()
                .map(|byte| ALPHABET[usize::from(byte & 31)] as char)
                .collect();
            let code = Self(code);
            if !codes.contains(&code) {
                codes.push(code);
            }
        }
        codes
    }

    /// The code a person typed, in any case, with spaces and hyphens; `O` reads as 0, and `I` and
    /// `L` as 1. `None` when it has not the form of one.
    pub fn parse(typed: &str) -> Option<Self> {
        let mut code = String::with_capacity(LENGTH);
        for c in typed.chars() {
            let c = match c.to_ascii_uppercase() {
                '-' => continue,
                c if c.is_whitespace() => continue,
                'O' => '0',
                'I' | 'L' => '1',
                c => c,
            };
            if !c.is_ascii() || !ALPHABET.contains(&(c as u8)) || code.len() == LENGTH {
                return None;
            }
            code.push(c);
        }
        (code.len() == LENGTH).then_some(Self(code))
    }

    /// `K3F7-9QXA-…`, for the page that shows it once. Whoever renders it marks the page with
    /// `sensitive`.
    pub fn reveal(&self) -> String {
        let groups: Vec<&str> = (0..LENGTH)
            .step_by(GROUP)
            .map(|at| &self.0[at..at + GROUP])
            .collect();
        groups.join("-")
    }

    /// What the table keeps of it.
    pub(crate) fn hash(&self, user_id: Uuid) -> String {
        rwfw_core::auth::token_hash(&format!("rwfw.recovery:{user_id}:{}", self.0))
    }
}

impl std::fmt::Debug for RecoveryCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecoveryCode(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_comes_back_from_what_a_person_types() {
        let codes = RecoveryCode::generate();
        assert_eq!(codes.len(), COUNT);
        for code in &codes {
            let shown = code.reveal();
            assert_eq!(shown.len(), 19, "{shown}");
            for typed in [
                shown.clone(),
                shown.to_lowercase(),
                shown.replace('-', " "),
                format!("  {}\n", shown.replace('-', "")),
            ] {
                assert_eq!(RecoveryCode::parse(&typed).as_ref(), Some(code));
            }
        }
    }

    #[test]
    fn the_letters_that_look_like_a_digit_are_the_digit() {
        assert_eq!(
            RecoveryCode::parse("oOiI-lL00-1111-ABCD"),
            RecoveryCode::parse("0011-1100-1111-ABCD")
        );
    }

    #[test]
    fn what_has_not_the_form_is_no_code() {
        for typed in [
            "",
            "123456",
            "ABCD-ABCD-ABCD-ABC",
            "ABCD-ABCD-ABCD-ABCDE",
            "ABCD-ABCD-ABCD-ABCU",
            "ABCD-ABCD-ABCD-ABCé",
        ] {
            assert_eq!(RecoveryCode::parse(typed), None, "{typed}");
        }
    }

    #[test]
    fn the_hash_is_of_the_account_too() {
        let code = RecoveryCode::parse("ABCD-ABCD-ABCD-ABCD").unwrap();
        let (ana, bia) = (Uuid::from_u128(1), Uuid::from_u128(2));
        assert_ne!(code.hash(ana), code.hash(bia));
        assert_eq!(code.hash(ana), code.clone().hash(ana));
        assert_eq!(format!("{code:?}"), "RecoveryCode(..)");
    }
}
