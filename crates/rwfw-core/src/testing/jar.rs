//! The test app's cookies: one host, so `Path`, `Domain` and `Secure` are ignored.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};

#[derive(Debug, Default)]
pub(crate) struct CookieJar {
    cookies: BTreeMap<String, Cookie>,
}

#[derive(Debug, Clone)]
struct Cookie {
    value: String,
    /// From `Max-Age` (on the app's clock) or `Expires`; `None` lasts for the session.
    expires: Option<DateTime<Utc>>,
}

impl CookieJar {
    /// Keep what a `Set-Cookie` header says, as read at `now`. A cookie already past its
    /// time (`Max-Age=0`, `Expires` in the past) is deleted.
    pub fn store(&mut self, set_cookie: &str, now: DateTime<Utc>) {
        let mut parts = set_cookie.split(';');
        let Some((name, value)) = parts.next().and_then(|pair| pair.split_once('=')) else {
            return;
        };
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let mut max_age = None;
        let mut expires = None;
        for attribute in parts {
            let (key, value) = attribute.split_once('=').unwrap_or((attribute, ""));
            match key.trim().to_ascii_lowercase().as_str() {
                "max-age" => max_age = value.trim().parse::<i64>().ok(),
                "expires" => expires = parse_http_date(value.trim()),
                _ => {}
            }
        }
        // `Max-Age` wins over `Expires`, as in browsers.
        let expires = match max_age {
            Some(seconds) => Some(now + chrono::Duration::seconds(seconds)),
            None => expires,
        };
        if expires.is_some_and(|at| at <= now) {
            self.cookies.remove(name);
            return;
        }
        self.cookies.insert(
            name.to_string(),
            Cookie {
                value: value.trim().to_string(),
                expires,
            },
        );
    }

    /// The value of `name`, if it has not expired at `now`.
    pub fn get(&self, name: &str, now: DateTime<Utc>) -> Option<&str> {
        self.cookies
            .get(name)
            .filter(|cookie| cookie.expires.is_none_or(|at| at > now))
            .map(|cookie| cookie.value.as_str())
    }

    pub fn set(&mut self, name: &str, value: &str) {
        self.cookies.insert(
            name.to_string(),
            Cookie {
                value: value.to_string(),
                expires: None,
            },
        );
    }

    pub fn remove(&mut self, name: &str) {
        self.cookies.remove(name);
    }

    /// The `Cookie` header for a request at `now`; `None` without cookies.
    pub fn header(&self, now: DateTime<Utc>) -> Option<String> {
        let pairs: Vec<String> = self
            .cookies
            .iter()
            .filter(|(_, cookie)| cookie.expires.is_none_or(|at| at > now))
            .map(|(name, cookie)| format!("{name}={}", cookie.value))
            .collect();
        (!pairs.is_empty()).then(|| pairs.join("; "))
    }
}

/// `Thu, 01 Jan 1970 00:00:00 GMT`, and the dashed form some servers write.
fn parse_http_date(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc2822(value)
        .ok()
        .or_else(|| DateTime::parse_from_rfc2822(&value.replace('-', " ")).ok())
        .map(|at| at.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-08T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn stores_and_sends_cookies() {
        let mut jar = CookieJar::default();
        jar.store("rwfw_session=abc; Path=/; HttpOnly; SameSite=Lax", now());
        jar.store("rwfw_csrf=xyz; Path=/; Secure", now());
        assert_eq!(jar.get("rwfw_session", now()), Some("abc"));
        assert_eq!(
            jar.header(now()).as_deref(),
            Some("rwfw_csrf=xyz; rwfw_session=abc")
        );
    }

    #[test]
    fn max_age_zero_and_a_past_expires_delete() {
        let mut jar = CookieJar::default();
        jar.store("a=1", now());
        jar.store("b=2", now());
        jar.store("a=; Path=/; Max-Age=0", now());
        jar.store("b=; Expires=Thu, 01 Jan 1970 00:00:00 GMT", now());
        assert_eq!(jar.header(now()), None);
    }

    #[test]
    fn max_age_runs_on_the_given_clock() {
        let mut jar = CookieJar::default();
        jar.store("rwfw_flash=t; Max-Age=300", now());
        assert_eq!(jar.get("rwfw_flash", now()), Some("t"));
        let later = now() + chrono::Duration::seconds(301);
        assert_eq!(jar.get("rwfw_flash", later), None);
        assert_eq!(jar.header(later), None);
    }

    #[test]
    fn max_age_wins_over_expires() {
        let mut jar = CookieJar::default();
        jar.store(
            "a=1; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Max-Age=60",
            now(),
        );
        assert_eq!(jar.get("a", now()), Some("1"));
    }

    #[test]
    fn a_dashed_expires_parses() {
        assert!(parse_http_date("Thu, 01-Jan-1970 00:00:00 GMT").is_some());
    }
}
