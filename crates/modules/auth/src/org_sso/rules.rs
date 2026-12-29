//! What an organization's provider may say (R36), apart from the network and the database.
//!
//! Whoever runs the Acme's provider makes it say anything, that the person is `bruno@other.com`
//! included. So at each sign-in the domain of the email has to be one that was confirmed for that
//! connection.

use rwfw_core::auth::email_key;

/// What a provider answered, with the signature of its `id_token` already checked.
#[derive(Debug, Clone)]
pub(crate) struct Answer {
    pub subject: String,
    pub email: Option<String>,
    /// `None` when the provider does not say, as Microsoft Entra.
    pub email_verified: Option<bool>,
    pub name: Option<String>,
    /// Every field of the `id_token`.
    pub claims: serde_json::Value,
}

/// Why the answer opens nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Denied {
    NoEmail,
    NotVerified,
    OtherDomain,
    /// Google signs in the whole world by one issuer: this account is not of the company.
    NotOfTheCompany,
}

/// The email of `answer`, when the provider at `issuer` may speak for it: its domain is one of
/// `domains`, the confirmed ones of the connection.
pub(crate) fn speaks_for(
    issuer: &str,
    answer: &Answer,
    domains: &[String],
) -> Result<String, Denied> {
    let email = answer.email.as_deref().map(str::trim).unwrap_or_default();
    if email.len() > 255 || !validator::ValidateEmail::validate_email(&email) {
        return Err(Denied::NoEmail);
    }
    // Where people edit their own email, an employee would type the boss's.
    if answer.email_verified == Some(false) {
        return Err(Denied::NotVerified);
    }
    if !in_domains(email, domains) {
        return Err(Denied::OtherDomain);
    }
    // A personal Google account may use an `@acme.com` address, also of who already left. `hd` is
    // the company that owns the account.
    if is_google(issuer) {
        let company = answer.claims.get("hd").and_then(|hd| hd.as_str());
        let ours = company
            .and_then(canonical_domain)
            .is_some_and(|company| domains.contains(&company));
        if !ours {
            return Err(Denied::NotOfTheCompany);
        }
    }
    Ok(email.to_string())
}

/// Whether the domain of `email` is one of `domains`. `acme.com` is not `branch.acme.com`.
pub(crate) fn in_domains(email: &str, domains: &[String]) -> bool {
    domain_of(email).is_some_and(|domain| domains.contains(&domain))
}

/// The domain of an email, in the canonical form of `email_key`.
pub(crate) fn domain_of(email: &str) -> Option<String> {
    let key = email_key(email);
    let (_, domain) = key.rsplit_once('@')?;
    (!domain.is_empty()).then(|| domain.to_string())
}

/// `typed` as the database keeps a domain: ASCII, lower case. `None` when it is not one.
pub(crate) fn canonical_domain(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.contains('@') {
        return None;
    }
    let domain = domain_of(&format!("a@{typed}"))?;
    let label = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    };
    let named = domain
        .rsplit('.')
        .next()
        .is_some_and(|last| last.bytes().any(|byte| byte.is_ascii_lowercase()));
    (domain.len() <= 253 && domain.contains('.') && named && domain.split('.').all(label))
        .then_some(domain)
}

/// Mailboxes anybody opens: no organization owns one of these.
const PUBLIC: &[&str] = &[
    "126.com",
    "163.com",
    "aol.com",
    "bol.com.br",
    "btinternet.com",
    "comcast.net",
    "duck.com",
    "fastmail.com",
    "free.fr",
    "globo.com",
    "globomail.com",
    "gmail.com",
    "gmx.com",
    "gmx.de",
    "gmx.net",
    "googlemail.com",
    "hey.com",
    "hotmail.com",
    "hotmail.com.br",
    "hotmail.co.uk",
    "hotmail.fr",
    "icloud.com",
    "ig.com.br",
    "laposte.net",
    "libero.it",
    "live.com",
    "mac.com",
    "mail.com",
    "mail.ru",
    "me.com",
    "msn.com",
    "naver.com",
    "oi.com.br",
    "orange.fr",
    "outlook.com",
    "outlook.com.br",
    "pm.me",
    "proton.me",
    "protonmail.com",
    "qq.com",
    "r7.com",
    "rocketmail.com",
    "terra.com.br",
    "tuta.io",
    "tutanota.com",
    "uol.com.br",
    "web.de",
    "yahoo.com",
    "yahoo.com.br",
    "yahoo.co.uk",
    "yahoo.fr",
    "yandex.com",
    "yandex.ru",
    "ymail.com",
    "zipmail.com.br",
    "zoho.com",
    "zohomail.com",
];

pub(crate) fn is_public(domain: &str) -> bool {
    PUBLIC.contains(&domain)
}

fn is_google(issuer: &str) -> bool {
    host_of(issuer) == Some("accounts.google.com")
}

/// Providers with one issuer for everybody: whoever has an account there may have an email of the
/// company in it, and nothing in the answer says that the company owns the account. Google is one
/// too, and passes for its `hd` ([`speaks_for`]).
const SHARED: &[&str] = &[
    "access.line.me",
    "api.login.yahoo.com",
    "appleid.apple.com",
    "discord.com",
    "gitlab.com",
    "id.twitch.tv",
    "login.live.com",
    "login.salesforce.com",
    "login.yahoo.com",
    "slack.com",
    "test.salesforce.com",
    "www.facebook.com",
    "www.linkedin.com",
    "www.paypal.com",
];

/// Whether no company runs the provider at `issuer`: one of [`SHARED`], or Microsoft's personal
/// accounts, which are a tenant of their own.
pub(crate) fn is_shared(issuer: &str) -> bool {
    let Some(host) = host_of(issuer) else {
        return false;
    };
    // By any of the hosts it answers at, such as `sts.windows.net`.
    let personal = "/9188040d-6c67-4c5b-b112-36a304b66dad";
    SHARED.contains(&host) || issuer.to_ascii_lowercase().contains(personal)
}

/// The host of an issuer [`canonical_issuer`] passed, which has it in lower case.
fn host_of(issuer: &str) -> Option<&str> {
    let rest = issuer.split_once("://")?.1;
    let host = rest.split('/').next()?;
    Some(host.split(':').next().unwrap_or(host))
}

/// `typed` as an issuer: `http` or `https`, a host in lower case, and no user, query or fragment.
/// ASCII only: whoever confirms a domain reads this address, and `асме.com` in Cyrillic letters
/// looks like `acme.com`. A provider at an international domain is typed as `xn--..`.
/// The path stays as it is, since a provider's answer has to match it letter by letter. Whether
/// `http` serves is for who connects.
pub(crate) fn canonical_issuer(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.len() > 300
        || !typed.is_ascii()
        || typed
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#' | '@' | '\\'))
    {
        return None;
    }
    let (scheme, rest) = typed.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return None;
    }
    let (host, path) = match rest.find('/') {
        Some(at) => rest.split_at(at),
        None => (rest, ""),
    };
    let host = host.to_ascii_lowercase();
    (!host.is_empty()).then(|| format!("{scheme}://{host}{path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISSUER: &str = "https://login.acme.com/realms/acme";
    const GOOGLE: &str = "https://accounts.google.com";

    fn answer(email: Option<&str>) -> Answer {
        Answer {
            subject: "1".into(),
            email: email.map(str::to_string),
            email_verified: Some(true),
            name: None,
            claims: serde_json::json!({}),
        }
    }

    fn acme() -> Vec<String> {
        vec!["acme.com".to_string(), "acme.com.br".to_string()]
    }

    #[test]
    fn a_provider_speaks_only_for_its_domains() {
        for email in ["ana@acme.com", "ANA@Acme.COM", " ana@acme.com.br "] {
            let said = speaks_for(ISSUER, &answer(Some(email)), &acme());
            assert_eq!(said.as_deref(), Ok(email.trim()), "{email}");
        }
        for email in [
            "bruno@other.com",
            "ana@branch.acme.com",
            "ana@notacme.com",
            "ana@acme.com.evil.net",
            "ana@acme.co",
        ] {
            let said = speaks_for(ISSUER, &answer(Some(email)), &acme());
            assert_eq!(said, Err(Denied::OtherDomain), "{email}");
        }
        // Without a confirmed domain it speaks for nobody.
        let said = speaks_for(ISSUER, &answer(Some("ana@acme.com")), &[]);
        assert_eq!(said, Err(Denied::OtherDomain));
    }

    #[test]
    fn an_answer_without_a_usable_email_opens_nothing() {
        let long = format!("{}@acme.com", "a".repeat(260));
        for email in [
            None,
            Some(""),
            Some("ana"),
            Some("@acme.com"),
            Some("ana@"),
            Some("\"bruno@other.com\"@acme.com"),
            Some("ana@other.com@acme.com"),
            Some("ana smith@acme.com"),
            Some("ana@acme.com\n"),
            Some(long.as_str()),
        ] {
            // The ends are trimmed, as in every email of the app.
            if email == Some("ana@acme.com\n") {
                assert!(speaks_for(ISSUER, &answer(email), &acme()).is_ok());
                continue;
            }
            let said = speaks_for(ISSUER, &answer(email), &acme());
            assert_eq!(said, Err(Denied::NoEmail), "{email:?}");
        }
    }

    #[test]
    fn an_email_the_provider_says_is_not_verified_is_refused() {
        let mut said = answer(Some("ana@acme.com"));
        said.email_verified = Some(false);
        assert_eq!(speaks_for(ISSUER, &said, &acme()), Err(Denied::NotVerified));
        // Microsoft Entra does not say.
        said.email_verified = None;
        assert!(speaks_for(ISSUER, &said, &acme()).is_ok());
    }

    #[test]
    fn a_google_account_has_to_be_of_the_company() {
        for (hd, passes) in [
            (serde_json::json!({ "hd": "acme.com" }), true),
            (serde_json::json!({ "hd": "ACME.com.br" }), true),
            (serde_json::json!({ "hd": "other.com" }), false),
            (serde_json::json!({ "hd": 1 }), false),
            (serde_json::json!({}), false),
        ] {
            let mut said = answer(Some("ana@acme.com"));
            said.claims = hd.clone();
            let expected = match passes {
                true => Ok("ana@acme.com".to_string()),
                false => Err(Denied::NotOfTheCompany),
            };
            assert_eq!(speaks_for(GOOGLE, &said, &acme()), expected, "{hd}");
            // Another provider's `hd` says nothing.
            assert!(speaks_for(ISSUER, &said, &acme()).is_ok());
        }
    }

    #[test]
    fn a_domain_has_one_form() {
        for (typed, kept) in [
            ("acme.com", Some("acme.com")),
            (" ACME.com ", Some("acme.com")),
            ("bücher.de", Some("xn--bcher-kva.de")),
            ("a-b.acme.com.br", Some("a-b.acme.com.br")),
            ("acme", None),
            ("", None),
            ("ana@acme.com", None),
            ("@acme.com", None),
            ("acme.com/x", None),
            ("acme..com", None),
            (".acme.com", None),
            ("-acme.com", None),
            ("10.0.0.1", None),
            ("%.com", None),
        ] {
            assert_eq!(canonical_domain(typed).as_deref(), kept, "{typed:?}");
        }
    }

    #[test]
    fn the_public_mailboxes_are_in_their_canonical_form_and_once() {
        for domain in PUBLIC {
            assert_eq!(canonical_domain(domain).as_deref(), Some(*domain));
        }
        let mut once: Vec<&str> = PUBLIC.to_vec();
        once.sort_unstable();
        once.dedup();
        assert_eq!(once.len(), PUBLIC.len());
        assert!(is_public("gmail.com") && !is_public("acme.com"));
    }

    #[test]
    fn an_issuer_keeps_its_path_and_nothing_else() {
        for (typed, kept) in [
            (
                " https://Login.Acme.com/realms/Acme ",
                Some("https://login.acme.com/realms/Acme"),
            ),
            ("https://acme.okta.com", Some("https://acme.okta.com")),
            ("HTTPS://acme.com/", Some("https://acme.com/")),
            (
                "http://localhost:8081/realms/a",
                Some("http://localhost:8081/realms/a"),
            ),
            ("acme.com", None),
            ("ftp://acme.com", None),
            ("https://", None),
            ("https://user@acme.com", None),
            ("https://acme.com/?x=1", None),
            ("https://acme.com/#x", None),
            ("https://acme.com\\@evil.net", None),
            ("https://acme .com", None),
        ] {
            assert_eq!(canonical_issuer(typed).as_deref(), kept, "{typed:?}");
        }
        assert!(canonical_issuer(&format!("https://a.com/{}", "x".repeat(300))).is_none());
        // `асме` in Cyrillic, and a mark that turns the direction of the text.
        for looks_like in ["https://login.асме.com", "https://login.acme.com/\u{202e}a"] {
            assert!(canonical_issuer(looks_like).is_none(), "{looks_like:?}");
        }
        assert!(canonical_issuer("https://login.xn--80akut.com").is_some());
    }

    #[test]
    fn a_provider_of_everybody_is_of_no_company() {
        for (issuer, shared) in [
            (
                "https://login.microsoftonline.com/9188040d-6c67-4c5b-b112-36a304b66dad/v2.0",
                true,
            ),
            (
                "https://login.microsoftonline.com/9188040D-6C67-4C5B-B112-36A304B66DAD/v2.0",
                true,
            ),
            ("https://login.live.com", true),
            (
                "https://login.microsoftonline.com/11111111-2222-3333-4444-555555555555/v2.0",
                false,
            ),
            ("https://login.acme.com", false),
            (
                "https://sts.windows.net/9188040D-6c67-4c5b-b112-36a304b66dad/",
                true,
            ),
            ("https://gitlab.com", true),
            ("https://slack.com", true),
            ("https://gitlab.acme.com", false),
            (GOOGLE, false),
        ] {
            assert_eq!(is_shared(issuer), shared, "{issuer}");
        }
    }
}
