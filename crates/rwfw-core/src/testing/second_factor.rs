//! The authenticator of a person in a test (R39), as if they had set it up on the app's pages.

use std::future::Future;
use std::panic::Location;
use std::sync::Mutex;

use ring::hmac;
use serde_json::json;
use uuid::Uuid;

use super::TestApp;
use crate::clock::Clock;

const STEP: i64 = 30;

/// The authenticator app and the recovery codes of a person: [`TestApp::second_factor`].
pub struct TestAuthenticator {
    clock: Clock,
    key: Vec<u8>,
    /// The step of the last code given: a code works once.
    given: Mutex<i64>,
    recovery: Mutex<Vec<String>>,
}

impl std::fmt::Debug for TestAuthenticator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TestAuthenticator(..)")
    }
}

impl TestAuthenticator {
    /// A code that works now and was not given before. There are two of them without moving the
    /// clock, the one of now and the next; `app.travel(30.seconds())` gives another.
    #[track_caller]
    pub fn code(&self) -> String {
        let now = self.clock.now().timestamp().div_euclid(STEP);
        let mut given = self.given.lock().unwrap_or_else(|e| e.into_inner());
        let step = now.max(*given + 1);
        assert!(
            step <= now + 1,
            "no other code works yet: app.travel(30.seconds()) first"
        );
        *given = step;
        self.code_of(step)
    }

    /// The code the authenticator shows now, given before or not: to try one twice.
    pub fn shown(&self) -> String {
        self.code_of(self.clock.now().timestamp().div_euclid(STEP))
    }

    /// A recovery code not given before.
    #[track_caller]
    pub fn recovery(&self) -> String {
        let mut codes = self.recovery.lock().unwrap_or_else(|e| e.into_inner());
        codes.pop().expect("a recovery code left")
    }

    fn code_of(&self, step: i64) -> String {
        let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &self.key);
        let tag = hmac::sign(&key, &step.to_be_bytes());
        let tag = tag.as_ref();
        let at = usize::from(tag[19] & 0x0f);
        let cut = u32::from_be_bytes([tag[at] & 0x7f, tag[at + 1], tag[at + 2], tag[at + 3]]);
        format!("{:06}", cut % 1_000_000)
    }
}

/// The bytes of a base32 text (RFC 4648), its spaces aside.
fn base32(text: &str) -> Option<Vec<u8>> {
    let (mut bytes, mut bits, mut held) = (Vec::new(), 0u32, 0u32);
    for letter in text.bytes().filter(|byte| *byte != b' ') {
        let value = match letter {
            b'A'..=b'Z' => letter - b'A',
            b'2'..=b'7' => letter - b'2' + 26,
            _ => return None,
        };
        held = (held << 5) | u32::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push((held >> bits) as u8);
            held &= (1 << bits) - 1;
        }
    }
    Some(bytes)
}

impl TestApp {
    fn with_key(&self, key: Vec<u8>) -> TestAuthenticator {
        TestAuthenticator {
            clock: self.clock(),
            key,
            given: Mutex::new(0),
            recovery: Mutex::default(),
        }
    }

    /// An authenticator with the `secret` a setup page shows, spaces and all, for a test that goes
    /// through that page. It has no recovery codes.
    #[track_caller]
    pub fn authenticator(&self, secret: &str) -> TestAuthenticator {
        match base32(secret) {
            Some(key) if !key.is_empty() => self.with_key(key),
            _ => panic!("authenticator: {secret:?} is no secret of a setup page"),
        }
    }

    /// Turn the second factor of `user_id` on by the pages of mod-auth, in a browser of its own,
    /// and give the authenticator. It needs `auth.second_factor.enabled`, and the person's email
    /// confirmed in an app that asks for it.
    ///
    /// As on the page, the other sessions of the person go: call it before
    /// [`sign_in`](Self::sign_in).
    ///
    /// ```ignore
    /// let ana_phone = app.second_factor(ana).await;
    /// app.post("/auth/login").form(&[("email", "ana@example.com"), ("password", "...")]).await;
    /// app.post("/auth/second-factor/code").form(&[("one_time_code", ana_phone.code())]).await;
    /// ```
    #[track_caller]
    pub fn second_factor(&self, user_id: Uuid) -> impl Future<Output = TestAuthenticator> + '_ {
        let caller = Location::caller();
        async move {
            let browser = std::mem::take(&mut *self.jar());
            self.sign_in(user_id).await;
            let page = self.get("/auth/second-factor/setup").accept_json().await;
            let asked = (page.status(), page.text());
            let Some(key) = page
                .status()
                .is_success()
                .then(|| page.json_value())
                .and_then(|page| base32(page["secret"].as_str()?))
            else {
                panic!("{caller}: second_factor({user_id}): the setup answered {asked:?}");
            };
            let authenticator = self.with_key(key);
            let now = self.now().timestamp().div_euclid(STEP);
            // The code of the step before: the one of now still works for the test.
            let set = self
                .post("/auth/second-factor/setup")
                .accept_json()
                .json(&json!({ "one_time_code": authenticator.code_of(now - 1) }))
                .await;
            let answer = (set.status(), set.text());
            let codes = set
                .status()
                .is_success()
                .then(|| set.json_value())
                .and_then(|set| serde_json::from_value(set["recovery_codes"].clone()).ok());
            let Some(codes) = codes else {
                panic!("{caller}: second_factor({user_id}): the setup answered {answer:?}");
            };
            *authenticator
                .recovery
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = codes;
            *self.jar() = browser;
            authenticator
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base32_as_the_rfc() {
        assert_eq!(base32("MZXW 6YTB OI").as_deref(), Some(&b"foobar"[..]));
        assert_eq!(base32("mzxw"), None);
    }

    #[test]
    fn the_vector_of_rfc_6238() {
        let clock = Clock::system();
        let authenticator = TestAuthenticator {
            clock,
            key: b"12345678901234567890".to_vec(),
            given: Mutex::new(0),
            recovery: Mutex::default(),
        };
        assert_eq!(authenticator.code_of(1), "287082");
        assert_eq!(authenticator.code_of(1_111_111_109 / 30), "081804");
    }
}
