//! A mail address with an optional display name (`docs/MAIL.md`, "Addresses").
//!
//! The domain is kept in its ASCII form (Punycode): SES requires it, every relay takes it, and
//! the envelope never needs `SMTPUTF8`. A local part outside ASCII would need `SMTPUTF8`, so it is
//! refused when the address is built, where the caller still sees the error.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The longest address SMTP carries in a path (RFC 5321, 4.5.3.1.3, without the brackets).
const MAX_EMAIL_BYTES: usize = 254;
/// The longest display name rwfw takes: a header line is 998 bytes, and the name shares it.
const MAX_NAME_BYTES: usize = 200;

/// A mail address, checked when built: `Address::parse("Ana <ana@example.com>")`,
/// `Address::new("ana@example.com")`, `Address::named("Ana", "ana@example.com")`.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Address {
    name: Option<String>,
    /// `local@domain`, with the domain in ASCII and lower case.
    email: String,
    /// Where the `@` is in `email`.
    at: usize,
}

/// Why an address was refused. The message names the address: it goes back to whoever sent the
/// mail, never to a job's error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("mail address `{input}` is invalid: {reason}")]
pub struct AddressError {
    input: String,
    reason: &'static str,
}

impl AddressError {
    fn new(input: &str, reason: &'static str) -> Self {
        Self {
            input: input.to_string(),
            reason,
        }
    }

    /// What was wrong, without the address.
    pub fn reason(&self) -> &'static str {
        self.reason
    }
}

impl Address {
    /// `ana@example.com` or `Ana Silva <ana@example.com>`; a name with a comma or other special
    /// characters may come in quotes: `"Silva, Ana" <ana@example.com>`.
    pub fn parse(input: &str) -> Result<Self, AddressError> {
        let trimmed = input.trim();
        match trimmed.rfind('<') {
            None => Self::build(None, trimmed, input),
            Some(open) => {
                let Some(inner) = trimmed[open + 1..].strip_suffix('>') else {
                    return Err(AddressError::new(input, "a `<` without its `>` at the end"));
                };
                let name = unquote(trimmed[..open].trim());
                let name = (!name.is_empty()).then_some(name);
                Self::build(name, inner.trim(), input)
            }
        }
    }

    /// An address without a name.
    pub fn new(email: &str) -> Result<Self, AddressError> {
        Self::build(None, email.trim(), email)
    }

    /// An address with a display name, which may hold any character but a line break.
    pub fn named(name: impl Into<String>, email: &str) -> Result<Self, AddressError> {
        let name = name.into();
        let name = name.trim();
        Self::build(
            (!name.is_empty()).then(|| name.to_string()),
            email.trim(),
            email,
        )
    }

    fn build(name: Option<String>, email: &str, input: &str) -> Result<Self, AddressError> {
        if let Some(name) = &name {
            if name.contains(['\r', '\n']) {
                return Err(AddressError::new(input, "the name has a line break"));
            }
            if name.len() > MAX_NAME_BYTES {
                return Err(AddressError::new(
                    input,
                    "the name is longer than 200 bytes",
                ));
            }
        }
        let Some(at) = email.rfind('@') else {
            return Err(AddressError::new(input, "it has no @"));
        };
        let (local, domain) = (&email[..at], &email[at + 1..]);
        if local.is_empty() {
            return Err(AddressError::new(input, "nothing before the @"));
        }
        if !local.is_ascii() {
            return Err(AddressError::new(
                input,
                "the part before @ must be ASCII (it would need SMTPUTF8)",
            ));
        }
        if domain.is_empty() {
            return Err(AddressError::new(input, "nothing after the @"));
        }
        let domain = idna::domain_to_ascii(domain)
            .map_err(|_| AddressError::new(input, "the domain is not a valid domain name"))?;
        if !domain.contains('.') && !domain.starts_with('[') {
            return Err(AddressError::new(input, "the domain has no dot"));
        }
        // lettre checks the local part (dot-atom or quoted string) and the domain's syntax.
        lettre::Address::new(local, &domain)
            .map_err(|_| AddressError::new(input, "it is not a valid address"))?;
        let email = format!("{local}@{domain}");
        if email.len() > MAX_EMAIL_BYTES {
            return Err(AddressError::new(input, "it is longer than 254 bytes"));
        }
        Ok(Self {
            name,
            email,
            at: local.len(),
        })
    }

    /// `local@domain`, with the domain in ASCII.
    pub fn email(&self) -> &str {
        &self.email
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// The part before the `@`.
    pub fn local_part(&self) -> &str {
        &self.email[..self.at]
    }

    /// The domain, in ASCII and lower case.
    pub fn domain(&self) -> &str {
        &self.email[self.at + 1..]
    }

    /// The same address with another name, or none.
    pub fn with_name(mut self, name: Option<String>) -> Self {
        self.name = name.filter(|name| !name.trim().is_empty());
        self
    }

    pub(crate) fn lettre_address(&self) -> lettre::Address {
        // Checked in `build`.
        lettre::Address::new(self.local_part(), self.domain())
            .expect("an Address was checked when built")
    }

    pub(crate) fn mailbox(&self) -> lettre::message::Mailbox {
        lettre::message::Mailbox::new(self.name.clone(), self.lettre_address())
    }
}

/// Take the quotes off a quoted display name, with its `\"` and `\\`.
fn unquote(name: &str) -> String {
    let Some(inner) = name
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return name.to_string();
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

impl fmt::Display for Address {
    /// `Ana <ana@example.com>`, for logs that may show it; the header goes through lettre.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.name {
            Some(name) => write!(f, "{name} <{}>", self.email),
            None => f.write_str(&self.email),
        }
    }
}

impl fmt::Debug for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Address({self})")
    }
}

impl std::str::FromStr for Address {
    type Err = AddressError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::parse(input)
    }
}

/// `{"name": "Ana", "email": "ana@example.com"}`: a name with a comma, quotes or `<>` comes back
/// as it went.
#[derive(Serialize, Deserialize)]
struct Wire {
    #[serde(default)]
    name: Option<String>,
    email: String,
}

impl Serialize for Address {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Wire {
            name: self.name.clone(),
            email: self.email.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Address {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = Wire::deserialize(deserializer)?;
        let email = wire.email.trim();
        let name = wire
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty());
        // The error names neither the address nor the name: it may end in a job's error.
        Self::build(name.map(str::to_string), email, email).map_err(|error| {
            serde::de::Error::custom(format!("invalid mail address: {}", error.reason()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_two_forms() {
        let plain = Address::parse("ana@example.com").unwrap();
        assert_eq!(plain.email(), "ana@example.com");
        assert_eq!(plain.name(), None);
        let named = Address::parse("Ana Silva <ana@example.com>").unwrap();
        assert_eq!(named.name(), Some("Ana Silva"));
        assert_eq!(named.local_part(), "ana");
        assert_eq!(named.domain(), "example.com");
        let quoted = Address::parse(r#""Silva, Ana \"A\"" <ana@example.com>"#).unwrap();
        assert_eq!(quoted.name(), Some(r#"Silva, Ana "A""#));
    }

    #[test]
    fn the_domain_goes_to_punycode_and_lower_case() {
        let address = Address::new("ana@Açaí.com.br").unwrap();
        assert_eq!(address.email(), "ana@xn--aa-4iaz.com.br");
        assert_eq!(
            Address::new("Ana@Example.COM").unwrap().email(),
            "Ana@example.com"
        );
    }

    #[test]
    fn refuses_what_a_relay_would_not_take() {
        for (input, reason) in [
            (
                "joão@example.com",
                "the part before @ must be ASCII (it would need SMTPUTF8)",
            ),
            ("ana", "it has no @"),
            ("@example.com", "nothing before the @"),
            ("ana@", "nothing after the @"),
            ("ana@localhost", "the domain has no dot"),
            ("Ana <ana@example.com", "a `<` without its `>` at the end"),
            ("ana smith@example.com", "it is not a valid address"),
        ] {
            assert_eq!(
                Address::parse(input).unwrap_err().reason(),
                reason,
                "{input}"
            );
        }
        assert_eq!(
            Address::named("Ana\r\nBcc: x@evil.com", "ana@example.com")
                .unwrap_err()
                .reason(),
            "the name has a line break"
        );
    }

    #[test]
    fn the_json_comes_back_as_it_went() {
        for name in [
            None,
            Some("Silva, Ana"),
            Some(r#"Ana "the" <boss>"#),
            Some("Joana Açaí"),
        ] {
            let address = Address::named(name.unwrap_or(""), "ana@açaí.com.br").unwrap();
            let json = serde_json::to_string(&address).unwrap();
            let back: Address = serde_json::from_str(&json).unwrap();
            assert_eq!(back, address, "{json}");
        }
        assert_eq!(
            serde_json::to_value(Address::new("ana@example.com").unwrap()).unwrap(),
            serde_json::json!({"name": null, "email": "ana@example.com"})
        );
        let error = serde_json::from_str::<Address>(r#"{"email": "joão@example.com"}"#)
            .unwrap_err()
            .to_string();
        assert!(!error.contains("joão"), "{error}");
    }

    #[test]
    fn the_mailbox_encodes_a_name_outside_ascii() {
        let mailbox = Address::named("Joana Açaí", "ana@example.com")
            .unwrap()
            .mailbox();
        assert_eq!(mailbox.email.to_string(), "ana@example.com");
        assert_eq!(mailbox.name.as_deref(), Some("Joana Açaí"));
    }
}
