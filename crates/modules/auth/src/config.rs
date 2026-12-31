use rwfw_core::app::AppState;
use rwfw_core::auth::EmailConfirmation;
use rwfw_core::config::AppConfig;
use rwfw_macros::route;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct AuthConfig {
    #[serde(default = "default_session_ttl")]
    pub session_ttl: i64,
    /// `POST /auth/login` with email and password. Off: the route answers 404
    /// and the default login page hides the form.
    #[serde(default = "enabled")]
    pub password_login: bool,
    /// `POST /auth/register`. Off: the route answers 404 and the default pages
    /// hide the form and the link to it.
    #[serde(default = "enabled")]
    pub registration: bool,
    /// `/auth/sso/*`. Off: the routes answer 404 and the login page shows no
    /// provider, even when `oidc.providers` lists some.
    #[serde(default = "enabled")]
    pub sso: bool,
    /// "Sign in with your company's account": `/auth/sso`, with the provider each organization
    /// connected (`org_sso::connect`). It asks for `sso`, `oidc.redirect_base_url` and the app's
    /// `org_sso::OnSignIn`.
    #[serde(default)]
    pub org_sso: bool,
    /// "Forgot your password?": `/auth/password/forgot` and the mails of the reset. Only with
    /// `password_login`.
    #[serde(default)]
    pub password_reset: bool,
    /// The app sends links that start an account it made (`links::send_invite`): with
    /// `password_login` they set its password; without it, and with `login_link`, they sign in.
    #[serde(default)]
    pub invites: bool,
    /// "Send me a link to sign in": `/auth/link` and its mail. It does not ask for
    /// `password_login`; an account that signs in only by SSO does not enter by it.
    #[serde(default)]
    pub login_link: bool,
    /// The app gives a guest one resource by a link in an email (`guests::invite`): `/auth/guest`,
    /// its mail, and the routes marked with `.guests()`. It asks for no other way in.
    #[serde(default)]
    pub guests: bool,
    /// `/auth/email/change` and the undo link to the old address. Only with `password_login`.
    #[serde(default)]
    pub email_change: bool,
    /// An account that signs in only by SSO gets a password by "Forgot your password?".
    #[serde(default)]
    pub password_reset_for_sso: bool,
    /// Seconds a reset link works: 300 to 86400.
    #[serde(default = "default_password_reset_ttl")]
    pub password_reset_ttl: u64,
    /// Seconds a sign-in link works: 300 to 3600.
    #[serde(default = "default_login_link_ttl")]
    pub login_link_ttl: u64,
    /// Seconds an invite works: 3600 to 604800.
    #[serde(default = "default_invite_ttl")]
    pub invite_ttl: u64,
    /// Seconds a confirmation link (and a sign-up's) works: 3600 to 604800.
    #[serde(default = "default_email_confirmation_ttl")]
    pub email_confirmation_ttl: u64,
    /// Seconds the link to a new address works: 600 to 86400.
    #[serde(default = "default_email_change_ttl")]
    pub email_change_ttl: u64,
    /// Seconds a guest's link works: 3600 to 604800.
    #[serde(default = "default_guest_link_ttl")]
    pub guest_link_ttl: u64,
    /// Seconds a browser keeps a guest's access after the link was opened, never past the grant's
    /// end: 3600 to 2592000.
    #[serde(default = "default_guest_session_ttl")]
    pub guest_session_ttl: u64,
    /// The guest links one email address gets in 24 hours, whoever asks: 1 to 1000.
    #[serde(default = "default_guest_links_per_email")]
    pub guest_links_per_email: u32,
    /// The guest links one `invited_by` sends in 24 hours: 1 to 100000.
    #[serde(default = "default_guest_links_per_inviter")]
    pub guest_links_per_inviter: u32,
    /// Where the links in the mails point, for an app with a front of its own.
    #[serde(default)]
    pub links: Links,
    /// The code of an authenticator app after the first step (R39). The core reads who has to have
    /// one (`required_roles`) and `auth.confirm_ttl` (`AppConfig::second_factor`).
    #[serde(default)]
    pub second_factor: SecondFactor,
    /// `auth.email_confirmation`, as the core reads it.
    #[serde(skip)]
    pub email_confirmation: EmailConfirmation,
    #[serde(default)]
    pub oidc: OidcConfig,
}

/// `auth.second_factor`, as mod-auth reads it.
#[derive(Debug, Clone, Default, Deserialize)]
#[non_exhaustive]
pub struct SecondFactor {
    /// People may turn it on. Off, who has one still gives the code.
    #[serde(default)]
    pub enabled: bool,
    /// The name the authenticator shows. The app's title when absent.
    #[serde(default)]
    pub issuer: Option<String>,
}

/// `auth.links`: a path that starts with `/` (after `app.url`) or an `https://` URL, with
/// `{token}` once.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Links {
    pub password_reset: Option<String>,
    pub email_confirmation: Option<String>,
    pub email_change: Option<String>,
    pub email_revert: Option<String>,
    pub login: Option<String>,
    /// The invite of an app without `password_login`; with it, the invite goes to
    /// `password_reset`.
    pub invite: Option<String>,
    pub guest: Option<String>,
}

/// What a link in a mail opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LinkKind {
    /// The page of a new password: a reset, an invite, the end of an undo.
    PasswordReset,
    /// A sign-up's link and a confirmation's.
    EmailConfirmation,
    EmailChange,
    EmailRevert,
    /// The page that signs in (R34).
    Login,
    /// The page that accepts an invite and signs in, without `password_login`.
    Invite,
    /// The page that opens a guest's access.
    Guest,
}

impl LinkKind {
    fn key(self) -> &'static str {
        match self {
            LinkKind::PasswordReset => "password_reset",
            LinkKind::EmailConfirmation => "email_confirmation",
            LinkKind::EmailChange => "email_change",
            LinkKind::EmailRevert => "email_revert",
            LinkKind::Login => "login",
            LinkKind::Invite => "invite",
            LinkKind::Guest => "guest",
        }
    }

    fn default_path(self) -> &'static str {
        match self {
            LinkKind::PasswordReset => "/auth/password/reset/{token}",
            LinkKind::EmailConfirmation => "/auth/email/confirm/{token}",
            LinkKind::EmailChange => "/auth/email/change/{token}",
            LinkKind::EmailRevert => "/auth/email/revert/{token}",
            LinkKind::Login => "/auth/link/{token}",
            LinkKind::Invite => "/auth/invite/{token}",
            LinkKind::Guest => "/auth/guest/{token}",
        }
    }
}

/// The undo link to the old address works 7 days.
pub const EMAIL_REVERT_TTL: u64 = 7 * 86_400;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct OidcConfig {
    pub redirect_base_url: Option<String>,
    #[serde(default)]
    pub providers: BTreeMap<String, OidcProviderConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OidcProviderConfig {
    #[serde(default = "default_provider_kind")]
    pub provider: String,
    pub display_name: Option<String>,
    pub issuer_url: String,
    pub client_id_env: String,
    pub client_secret_env: String,
    #[serde(default = "default_scopes")]
    pub scopes: Vec<String>,
    #[serde(default = "default_require_verified_email")]
    pub require_verified_email: bool,
}

#[derive(Debug, Serialize)]
pub struct LoginProvider {
    pub name: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
    #[serde(rename = "loginUrl")]
    pub login_url: String,
}

impl AuthConfig {
    /// The config mod-auth read at the boot (`Module::services`).
    ///
    /// The section was checked then: one that does not read stopped the boot. A state built
    /// without the module reads it here, with the sign-in routes **off** when it does not read.
    pub fn from_state(state: &AppState) -> Arc<Self> {
        match state.get::<AuthConfig>() {
            Ok(config) => config,
            Err(_) => Arc::new(Self::from_config(&state.config)),
        }
    }

    /// The section for code that has the config but no state, as [`AuthConfig::read`]; one that
    /// does not read gives the defaults with every route off.
    pub fn from_config(config: &AppConfig) -> Self {
        match Self::read(config) {
            Ok(config) => config,
            Err(error) => {
                tracing::error!(
                    error = %format!("{error:#}"),
                    "Invalid `auth` config; password login, registration and SSO are off until it is fixed"
                );
                Self {
                    password_login: false,
                    registration: false,
                    sso: false,
                    ..Self::default()
                }
            }
        }
    }

    /// The `auth:` section, or the defaults when there is none: an error when it does not read,
    /// when a time is out of its range or a link is not valid. `password_reset` and
    /// `email_change` are off without `password_login`, and `invites` without it and without
    /// `login_link`.
    pub fn read(config: &AppConfig) -> anyhow::Result<Self> {
        let mut auth = match config.module_config::<AuthConfig>("auth") {
            Ok(auth) => auth,
            Err(error) if is_missing(&error) => Self::default(),
            Err(error) => anyhow::bail!("the `auth` section does not read: {error:#}"),
        };
        auth.email_confirmation = config.email_confirmation()?;
        for (key, value, range) in [
            ("password_reset_ttl", auth.password_reset_ttl, 300..=86_400),
            ("login_link_ttl", auth.login_link_ttl, 300..=3_600),
            ("invite_ttl", auth.invite_ttl, 3_600..=604_800),
            (
                "email_confirmation_ttl",
                auth.email_confirmation_ttl,
                3_600..=604_800,
            ),
            ("email_change_ttl", auth.email_change_ttl, 600..=86_400),
            ("guest_link_ttl", auth.guest_link_ttl, 3_600..=604_800),
            (
                "guest_session_ttl",
                auth.guest_session_ttl,
                3_600..=2_592_000,
            ),
        ] {
            if !range.contains(&value) {
                anyhow::bail!(
                    "auth.{key} is {value}: it goes from {} to {} seconds",
                    range.start(),
                    range.end()
                );
            }
        }
        for (key, value, most) in [
            ("guest_links_per_email", auth.guest_links_per_email, 1_000),
            (
                "guest_links_per_inviter",
                auth.guest_links_per_inviter,
                100_000,
            ),
        ] {
            if !(1..=most).contains(&value) {
                anyhow::bail!("auth.{key} is {value}: it goes from 1 to {most}");
            }
        }
        let production = config.env() == "production";
        for kind in [
            LinkKind::PasswordReset,
            LinkKind::EmailConfirmation,
            LinkKind::EmailChange,
            LinkKind::EmailRevert,
            LinkKind::Login,
            LinkKind::Invite,
            LinkKind::Guest,
        ] {
            if let Some(link) = auth.links.get(kind) {
                check_link(kind, link, production)?;
            }
        }
        if !auth.password_login {
            auth.password_reset = false;
            auth.invites &= auth.login_link;
            auth.email_change = false;
        }
        Ok(auth)
    }

    /// The boot's checks: the section reads (see [`AuthConfig::read`]); a feature that sends
    /// mail in production asks for `RWFW_SECRET_KEY`, which keys the limits and the throttle.
    pub fn check(config: &AppConfig) -> anyhow::Result<()> {
        let auth = Self::read(config)?;
        if let Ok(raw) = config.module_config::<RawSwitches>("auth")
            && !raw.password_login.unwrap_or(true)
        {
            for (key, on) in [
                ("password_reset", raw.password_reset),
                ("email_change", raw.email_change),
            ] {
                if on.unwrap_or(false) {
                    tracing::warn!(
                        "auth.{key} is on and auth.password_login is off: {key} stays off"
                    );
                }
            }
            if raw.invites.unwrap_or(false) && !auth.login_link {
                tracing::warn!(
                    "auth.invites is on, and auth.password_login and auth.login_link are off: \
                     invites stays off"
                );
            }
        }
        if config.env() == "production" && auth.sends_mail() && config.secret_key().is_none() {
            anyhow::bail!(
                "auth.password_reset, auth.invites, auth.email_confirmation, auth.email_change, \
                 auth.login_link and auth.guests need RWFW_SECRET_KEY in production: it keys the \
                 limits of the requests"
            );
        }
        // `guests::link` makes its token from the secret: without one, whoever reads the log could.
        // A server that does not say its environment is refused by `guests::check_key`, at the boot.
        if auth.guests
            && config.secret_key().is_none()
            && !matches!(config.env().as_str(), "development" | "test")
        {
            anyhow::bail!(
                "auth.guests needs RWFW_SECRET_KEY outside development and test: the links in the \
                 app's own mails are made with it"
            );
        }
        // The secrets of the authenticators, and of the organizations' providers, are encrypted
        // with a key made from it.
        let weak = |secret: Vec<u8>| secret.len() < rwfw_core::seal::LEAST_SECRET;
        if auth.org_sso {
            auth.check_org_sso()?;
            // Declared: a server that does not say its environment is `development` by default.
            if !config.is_local_declared() && config.secret_key().is_none_or(weak) {
                anyhow::bail!(
                    "auth.org_sso needs RWFW_SECRET_KEY with {} characters or more outside \
                     a declared development or test (RWFW_ENV): the secrets of the organizations' \
                     providers are encrypted with it",
                    rwfw_core::seal::LEAST_SECRET
                );
            }
        }
        if auth.second_factor.enabled
            && !matches!(config.env().as_str(), "development" | "test")
            && config.secret_key().is_none_or(weak)
        {
            anyhow::bail!(
                "auth.second_factor needs RWFW_SECRET_KEY with {} characters or more outside \
                 development and test: the secrets of the authenticators are encrypted with it",
                rwfw_core::seal::LEAST_SECRET
            );
        }
        Ok(())
    }

    /// What `auth.org_sso` asks of the rest of the section.
    fn check_org_sso(&self) -> anyhow::Result<()> {
        if !cfg!(feature = "oidc") {
            anyhow::bail!("auth.org_sso is on, and mod-auth was built without the `oidc` feature");
        }
        if !self.sso {
            anyhow::bail!("auth.org_sso is on and auth.sso is off: turn auth.sso on");
        }
        let base = self.oidc.redirect_base_url.as_deref().unwrap_or_default();
        if !(base.starts_with("https://") || base.starts_with("http://")) {
            anyhow::bail!(
                "auth.org_sso needs auth.oidc.redirect_base_url, the app's address \
                 (https://app.example.com): each organization registers it at its provider"
            );
        }
        // The id of a connection stands where the name of a provider does.
        if let Some(name) = self
            .oidc
            .providers
            .keys()
            .find(|name| crate::org_sso::connection_id(name).is_some())
        {
            anyhow::bail!(
                "auth.oidc.providers.{name}: with auth.org_sso, a provider's name is not a UUID"
            );
        }
        Ok(())
    }

    /// "Sign in with your company's account" is on.
    pub fn org_sso_on(&self) -> bool {
        self.sso && self.org_sso
    }

    /// The address a provider sends the browser back to: of a provider of the file, by its name; of
    /// an organization's, by the id of its connection.
    pub(crate) fn callback_url(&self, provider: &str) -> String {
        let base = self
            .oidc
            .redirect_base_url
            .as_deref()
            .unwrap_or("http://localhost:3000")
            .trim_end_matches('/');
        format!("{base}/auth/sso/{provider}/callback")
    }

    /// Whether any feature that sends mail is on.
    pub fn sends_mail(&self) -> bool {
        self.password_reset
            || self.invites
            || self.email_change
            || self.login_link
            || self.guests
            || self.confirmation_on()
    }

    pub fn confirmation_on(&self) -> bool {
        self.email_confirmation != EmailConfirmation::Off
    }

    /// The page of a new password: the reset, the invite and the end of an undo. Only with
    /// `password_login`.
    pub fn password_page_on(&self) -> bool {
        self.password_login && (self.password_reset || self.invites || self.email_change)
    }

    /// The page of an invite that signs in: the invites of an app without `password_login`.
    pub fn invite_page_on(&self) -> bool {
        self.invites && !self.password_login
    }

    /// The providers an account may sign in with now, of the ones it has an identity of. The
    /// identity of an organization's connection goes with the connection, so one that is there works.
    pub(crate) fn signs_in_with(&self, provider: &str) -> bool {
        (self.sso && self.oidc.providers.contains_key(provider))
            || (self.org_sso_on() && crate::org_sso::connection_id(provider).is_some())
    }

    /// The display names of the providers that hold `account` to SSO: it has no password that
    /// signs in, and an identity whose provider confirmed the email and is on now. Empty when
    /// nothing holds it. A link never goes past the provider's own block and second factor. An
    /// organization's provider is "SSO" here: its name is in the database.
    pub fn held_by_sso(
        &self,
        account: &crate::accounts::Account,
        identities: &[crate::accounts::Identity],
    ) -> Vec<String> {
        self.provider_names(&self.holding(account, identities))
    }

    /// The providers behind [`held_by_sso`](Self::held_by_sso), as the identities keep them.
    pub(crate) fn holding(
        &self,
        account: &crate::accounts::Account,
        identities: &[crate::accounts::Identity],
    ) -> Vec<String> {
        if self.password_login && account.has_password() {
            return Vec::new();
        }
        identities
            .iter()
            .filter(|identity| identity.confirms(account) && self.signs_in_with(&identity.provider))
            .map(|identity| identity.provider.clone())
            .collect()
    }

    /// The seconds a token of `purpose` works.
    pub fn ttl(&self, purpose: crate::tokens::Purpose) -> u64 {
        use crate::tokens::Purpose;
        match purpose {
            Purpose::PasswordReset => self.password_reset_ttl,
            Purpose::Invite => self.invite_ttl,
            Purpose::Signup | Purpose::EmailConfirmation => self.email_confirmation_ttl,
            Purpose::EmailChange => self.email_change_ttl,
            Purpose::EmailRevert => EMAIL_REVERT_TTL,
            Purpose::Login => self.login_link_ttl,
        }
    }

    /// The link a mail carries: `auth.links`, or the module's page. A path goes after the
    /// mail's `app.url` (`absolute_url(link)` in the template).
    pub fn link(&self, kind: LinkKind, token: &str) -> String {
        let template = self.links.get(kind).unwrap_or(kind.default_path());
        template.replace("{token}", token)
    }
}

impl Links {
    fn get(&self, kind: LinkKind) -> Option<&str> {
        match kind {
            LinkKind::PasswordReset => self.password_reset.as_deref(),
            LinkKind::EmailConfirmation => self.email_confirmation.as_deref(),
            LinkKind::EmailChange => self.email_change.as_deref(),
            LinkKind::EmailRevert => self.email_revert.as_deref(),
            LinkKind::Login => self.login.as_deref(),
            LinkKind::Invite => self.invite.as_deref(),
            LinkKind::Guest => self.guest.as_deref(),
        }
    }
}

fn check_link(kind: LinkKind, link: &str, production: bool) -> anyhow::Result<()> {
    let key = kind.key();
    if link.matches("{token}").count() != 1 {
        anyhow::bail!("auth.links.{key} is `{link}`: it carries `{{token}}` exactly once");
    }
    let path = link.starts_with('/') && !link.starts_with("//");
    let https = link.starts_with("https://") && link.len() > "https://".len();
    let http = !production && link.starts_with("http://") && link.len() > "http://".len();
    if !(path || https || http) {
        anyhow::bail!(
            "auth.links.{key} is `{link}`: it is a path that starts with `/` or an https:// URL"
        );
    }
    Ok(())
}

/// The switches as written, for the warning on the ones `password_login: false` turns off.
#[derive(Deserialize)]
struct RawSwitches {
    password_login: Option<bool>,
    password_reset: Option<bool>,
    invites: Option<bool>,
    email_change: Option<bool>,
}

/// `when` of `auth.password_reset`.
pub fn password_reset_on(config: &AppConfig) -> bool {
    AuthConfig::from_config(config).password_reset
}

/// `when` of `auth.login_link`.
pub fn login_link_on(config: &AppConfig) -> bool {
    AuthConfig::from_config(config).login_link
}

/// `when` of `auth.sso_only`: the reset or the sign-in link, asked for by an account of SSO.
pub fn sso_only_on(config: &AppConfig) -> bool {
    let auth = AuthConfig::from_config(config);
    auth.password_reset || auth.login_link
}

/// `when` of `auth.invite`.
pub fn invites_on(config: &AppConfig) -> bool {
    AuthConfig::from_config(config).invites
}

/// `when` of `auth.guest_invite`.
pub fn guests_on(config: &AppConfig) -> bool {
    AuthConfig::from_config(config).guests
}

/// `when` of `auth.password_changed`: a page sets a new password, the one of a link included.
pub fn password_page_on(config: &AppConfig) -> bool {
    let auth = AuthConfig::from_config(config);
    auth.password_page_on() || (auth.password_login && auth.login_link)
}

/// `when` of `auth.email_confirmation`.
pub fn confirmation_on(config: &AppConfig) -> bool {
    AuthConfig::from_config(config).confirmation_on()
}

/// `when` of `auth.email_change`, `auth.email_change_requested` and `auth.email_changed`.
pub fn email_change_on(config: &AppConfig) -> bool {
    AuthConfig::from_config(config).email_change
}

/// `when` of `auth.account_exists`: the confirmation or the change of email.
pub fn account_exists_on(config: &AppConfig) -> bool {
    let auth = AuthConfig::from_config(config);
    auth.confirmation_on() || auth.email_change
}

/// `when` of the job `auth.link_request`: a feature whose requests go by the worker.
pub fn any_mail_on(config: &AppConfig) -> bool {
    let auth = AuthConfig::from_config(config);
    auth.password_reset
        || auth.login_link
        || auth.confirmation_on()
        || auth.email_change
        || second_factor_mail_on(config)
}

/// `when` of `auth.second_factor`: on in an app that sends mail. One that sends none has the second
/// factor without the notices. With `enabled: false`, whoever has one still gets them, where mod-auth
/// sends mail.
pub fn second_factor_mail_on(config: &AppConfig) -> bool {
    let auth = AuthConfig::from_config(config);
    auth.sends_mail()
        || (auth.second_factor.enabled
            && config
                .module_config::<serde_json::Value>("mail.transports")
                .is_ok_and(|transports| !transports.is_null()))
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            session_ttl: default_session_ttl(),
            password_login: true,
            registration: true,
            sso: true,
            org_sso: false,
            password_reset: false,
            invites: false,
            login_link: false,
            guests: false,
            email_change: false,
            password_reset_for_sso: false,
            password_reset_ttl: default_password_reset_ttl(),
            login_link_ttl: default_login_link_ttl(),
            invite_ttl: default_invite_ttl(),
            email_confirmation_ttl: default_email_confirmation_ttl(),
            email_change_ttl: default_email_change_ttl(),
            guest_link_ttl: default_guest_link_ttl(),
            guest_session_ttl: default_guest_session_ttl(),
            guest_links_per_email: default_guest_links_per_email(),
            guest_links_per_inviter: default_guest_links_per_inviter(),
            links: Links::default(),
            second_factor: SecondFactor::default(),
            email_confirmation: EmailConfirmation::Off,
            oidc: OidcConfig::default(),
        }
    }
}

fn is_missing(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<config::ConfigError>(),
        Some(config::ConfigError::NotFound(_))
    )
}

impl OidcProviderConfig {
    pub fn display_name(&self, fallback: &str) -> String {
        self.display_name
            .clone()
            .unwrap_or_else(|| titleize_provider_name(fallback))
    }
}

/// The SSO buttons for the login page; none when `sso` is off.
pub fn login_providers(state: &AppState) -> Vec<LoginProvider> {
    AuthConfig::from_state(state).login_providers()
}

impl AuthConfig {
    pub fn login_providers(&self) -> Vec<LoginProvider> {
        if !self.sso {
            return Vec::new();
        }
        self.oidc
            .providers
            .iter()
            .map(|(name, provider)| LoginProvider {
                display_name: provider.display_name(name),
                login_url: route!("/auth/sso/{provider}/start", provider = name),
                name: name.clone(),
            })
            .collect()
    }

    /// The display names of the providers, for the mails to an account that signs in by SSO.
    pub fn provider_names(&self, providers: &[String]) -> Vec<String> {
        providers
            .iter()
            .map(|name| match self.oidc.providers.get(name) {
                Some(provider) => provider.display_name(name),
                // An organization's: `org_sso::provider_names` reads its name.
                None if crate::org_sso::connection_id(name).is_some() => "SSO".to_string(),
                None => titleize_provider_name(name),
            })
            .collect()
    }
}

fn titleize_provider_name(name: &str) -> String {
    name.split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn default_session_ttl() -> i64 {
    86_400
}

fn enabled() -> bool {
    true
}

fn default_password_reset_ttl() -> u64 {
    3_600
}

fn default_login_link_ttl() -> u64 {
    900
}

fn default_invite_ttl() -> u64 {
    259_200
}

fn default_email_confirmation_ttl() -> u64 {
    86_400
}

fn default_email_change_ttl() -> u64 {
    86_400
}

fn default_guest_link_ttl() -> u64 {
    259_200
}

fn default_guest_session_ttl() -> u64 {
    604_800
}

fn default_guest_links_per_email() -> u32 {
    10
}

fn default_guest_links_per_inviter() -> u32 {
    200
}

fn default_provider_kind() -> String {
    "oidc".to_string()
}

fn default_scopes() -> Vec<String> {
    vec![
        "openid".to_string(),
        "profile".to_string(),
        "email".to_string(),
    ]
}

fn default_require_verified_email() -> bool {
    true
}

/// Extractor of `POST /auth/login`: answers 404 with no body when `auth.password_login` is off,
/// the same as a route that does not exist. It goes before the form's input in the handler, so
/// the body is not read.
pub struct PasswordLoginOn;

impl axum::extract::FromRequestParts<AppState> for PasswordLoginOn {
    type Rejection = axum::http::StatusCode;

    async fn from_request_parts(
        _parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if AuthConfig::from_state(state).password_login {
            Ok(Self)
        } else {
            Err(axum::http::StatusCode::NOT_FOUND)
        }
    }
}

/// Extractor of `POST /auth/register`: answers 404 with no body when `auth.registration` is off.
pub struct RegistrationOpen;

impl axum::extract::FromRequestParts<AppState> for RegistrationOpen {
    type Rejection = axum::http::StatusCode;

    async fn from_request_parts(
        _parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if AuthConfig::from_state(state).registration {
            Ok(Self)
        } else {
            Err(axum::http::StatusCode::NOT_FOUND)
        }
    }
}

/// An extractor that answers 404 with no body when a feature of the `auth:` config is off, the
/// same as a route that does not exist. It goes before the form's input in the handler, so the
/// body is not read.
macro_rules! feature_on {
    ($(#[$doc:meta])* $name:ident, |$config:ident| $on:expr) => {
        $(#[$doc])*
        pub struct $name;

        impl axum::extract::FromRequestParts<AppState> for $name {
            type Rejection = axum::http::StatusCode;

            async fn from_request_parts(
                _parts: &mut axum::http::request::Parts,
                state: &AppState,
            ) -> Result<Self, Self::Rejection> {
                let $config = AuthConfig::from_state(state);
                if $on {
                    Ok(Self)
                } else {
                    Err(axum::http::StatusCode::NOT_FOUND)
                }
            }
        }
    };
}

feature_on!(
    /// `/auth/password/forgot`: `auth.password_reset`.
    PasswordResetOn,
    |config| config.password_reset
);
feature_on!(
    /// `/auth/link` and `/auth/link/{token}`: `auth.login_link`.
    LoginLinkOn,
    |config| config.login_link
);
feature_on!(
    /// `/auth/sso`: `auth.org_sso`.
    OrgSsoOn,
    |config| config.org_sso_on()
);
feature_on!(
    /// `/auth/invite/{token}`: `auth.invites` without `auth.password_login`.
    InvitePageOn,
    |config| config.invite_page_on()
);
feature_on!(
    /// `/auth/guest` and what is under it: `auth.guests`.
    GuestsOn,
    |config| config.guests
);
feature_on!(
    /// The page of a new password: the reset, the invite or the end of an undo.
    PasswordPageOn,
    |config| config.password_page_on()
);
feature_on!(
    /// The routes of the confirmation: `auth.email_confirmation` other than `off`.
    ConfirmationOn,
    |config| config.confirmation_on()
);
feature_on!(
    /// `/auth/email/change*` and `/auth/email/revert/*`: `auth.email_change`.
    EmailChangeOn,
    |config| config.email_change
);

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> AppConfig {
        AppConfig::for_test("sqlite::memory:").expect("config")
    }

    #[test]
    fn sem_secao_auth_tudo_ligado() {
        let auth = AuthConfig::from_config(&config());
        assert!(auth.password_login && auth.registration && auth.sso);
        assert_eq!(auth.session_ttl, 86_400);
    }

    #[test]
    fn cada_rota_desliga_sozinha() {
        let config = config()
            .with_override("auth.password_login", false)
            .and_then(|c| c.with_override("auth.sso", false))
            .expect("override");
        let auth = AuthConfig::from_config(&config);
        assert!(!auth.password_login);
        assert!(auth.registration);
        assert!(!auth.sso);
    }

    #[test]
    fn secao_invalida_desliga_as_rotas_em_vez_de_cair_no_padrao() {
        let config = config()
            .with_override("auth.session_ttl", "um dia")
            .expect("override");
        let auth = AuthConfig::from_config(&config);
        assert!(!auth.password_login && !auth.registration && !auth.sso);
    }

    #[test]
    fn os_recursos_novos_vem_desligados_e_os_prazos_tem_faixa() {
        let auth = AuthConfig::read(&config()).unwrap();
        assert!(!auth.password_reset && !auth.invites && !auth.email_change);
        assert!(!auth.sends_mail());
        let longo = config()
            .with_override("auth.password_reset_ttl", 90_000)
            .unwrap();
        let erro = AuthConfig::read(&longo).unwrap_err().to_string();
        assert_eq!(
            erro,
            "auth.password_reset_ttl is 90000: it goes from 300 to 86400 seconds"
        );
        let invalida = config().with_override("auth.invites", "talvez").unwrap();
        assert!(
            AuthConfig::read(&invalida)
                .unwrap_err()
                .to_string()
                .starts_with("the `auth` section does not read"),
        );
    }

    #[test]
    fn sem_login_por_senha_os_links_ficam_desligados() {
        let config = config()
            .with_override("auth.password_login", false)
            .and_then(|c| c.with_override("auth.password_reset", true))
            .and_then(|c| c.with_override("auth.email_change", true))
            .unwrap();
        let auth = AuthConfig::read(&config).unwrap();
        assert!(!auth.password_reset && !auth.email_change);
        assert!(AuthConfig::check(&config).is_ok());
    }

    #[test]
    fn os_links_pedem_o_token_uma_vez_e_um_caminho_ou_https() {
        let with = |link: &str| {
            config()
                .with_override("auth.links.password_reset", link)
                .map(|config| AuthConfig::read(&config))
                .unwrap()
        };
        let auth = with("/reset?t={token}").unwrap();
        assert_eq!(auth.link(LinkKind::PasswordReset, "abc"), "/reset?t=abc");
        assert_eq!(
            auth.link(LinkKind::EmailRevert, "abc"),
            "/auth/email/revert/abc"
        );
        assert!(with("https://app.example.com/r/{token}").is_ok());
        assert_eq!(
            with("/reset").unwrap_err().to_string(),
            "auth.links.password_reset is `/reset`: it carries `{token}` exactly once"
        );
        assert!(with("/a/{token}/{token}").is_err());
        assert!(with("//evil.example/{token}").is_err());
        assert!(with("javascript:{token}").is_err());
    }

    #[test]
    fn the_guests_ask_for_the_secret_outside_development() {
        let with = |env: &str, secret: &str| {
            let config = config()
                .with_override("env", env)
                .and_then(|c| c.with_override("secret_key", secret))
                .and_then(|c| c.with_override("auth.guests", true))
                .unwrap();
            AuthConfig::check(&config)
        };
        assert!(with("staging", "").is_err());
        assert!(with("staging", "s3cret").is_ok());
        assert!(with("development", "").is_ok());
        assert!(with("test", "").is_ok());
    }

    #[test]
    fn em_producao_um_recurso_que_manda_email_pede_a_chave() {
        let config = config()
            .with_override("env", "production")
            .and_then(|c| c.with_override("secret_key", ""))
            .and_then(|c| c.with_override("auth.password_reset", true))
            .unwrap();
        assert!(
            AuthConfig::check(&config)
                .unwrap_err()
                .to_string()
                .contains("need RWFW_SECRET_KEY in production")
        );
        let com_chave = config.with_override("secret_key", "s3cret").unwrap();
        assert!(AuthConfig::check(&com_chave).is_ok());
    }

    /// The secrets of the organizations' providers ask for a key that serves wherever the
    /// environment was not declared as the developer's.
    #[test]
    fn org_sso_asks_for_a_strong_key_outside_a_declared_development() {
        let config = |env: &str, key: Option<&str>| {
            let config = AppConfig::for_test("sqlite::memory:")
                .unwrap()
                .with_override("env", env)
                .unwrap()
                .with_override("auth.org_sso", true)
                .unwrap()
                .with_override("auth.oidc.redirect_base_url", "https://app.example.com")
                .unwrap();
            match key {
                Some(key) => config.with_override("secret_key", key).unwrap(),
                None => config,
            }
        };
        assert!(AuthConfig::check(&config("test", None)).is_ok());
        // Nobody said the environment: `development` by default, and maybe a server.
        if std::env::var_os("RWFW_ENV").is_none() {
            let error = AuthConfig::check(&config("", None)).unwrap_err();
            assert!(error.to_string().contains("RWFW_SECRET_KEY"), "{error}");
        }
        for (env, key) in [("production", None), ("production", Some("abc"))] {
            let error = AuthConfig::check(&config(env, key)).unwrap_err();
            assert!(error.to_string().contains("RWFW_SECRET_KEY"), "{error}");
        }
        let strong = "0123456789abcdef0123456789abcdef";
        assert!(AuthConfig::check(&config("production", Some(strong))).is_ok());
    }

    #[test]
    fn sso_desligado_esconde_os_provedores() {
        let provider = OidcProviderConfig {
            provider: "oidc".into(),
            display_name: None,
            issuer_url: "https://idp.test".into(),
            client_id_env: "ID".into(),
            client_secret_env: "SECRET".into(),
            scopes: default_scopes(),
            require_verified_email: true,
        };
        let mut auth = AuthConfig::default();
        auth.oidc.providers.insert("acme-id".into(), provider);
        assert_eq!(auth.login_providers().len(), 1);
        auth.sso = false;
        assert!(auth.login_providers().is_empty());
    }

    #[test]
    fn o_prazo_do_link_de_login_vai_de_300_a_3600_e_o_padrao_e_900() {
        assert_eq!(AuthConfig::read(&config()).unwrap().login_link_ttl, 900);
        let with = |ttl: i64| {
            AuthConfig::read(&config().with_override("auth.login_link_ttl", ttl).unwrap())
        };
        for ttl in [299, 3_601] {
            assert_eq!(
                with(ttl).unwrap_err().to_string(),
                format!("auth.login_link_ttl is {ttl}: it goes from 300 to 3600 seconds")
            );
        }
        for ttl in [300, 3_600] {
            assert_eq!(with(ttl).unwrap().login_link_ttl, ttl as u64);
        }
    }

    #[test]
    fn invites_pede_senha_ou_link_de_login_e_cada_um_tem_a_sua_pagina() {
        let with = |password_login: bool, login_link: bool| {
            let config = config()
                .with_override("auth.invites", true)
                .and_then(|c| c.with_override("auth.password_login", password_login))
                .and_then(|c| c.with_override("auth.login_link", login_link))
                .unwrap();
            assert!(AuthConfig::check(&config).is_ok());
            AuthConfig::read(&config).unwrap()
        };
        for login_link in [false, true] {
            let auth = with(true, login_link);
            assert!(auth.invites && auth.password_page_on());
            assert!(!auth.invite_page_on());
        }
        let auth = with(false, true);
        assert!(auth.invites && auth.invite_page_on());
        assert!(!auth.password_page_on());
        let auth = with(false, false);
        assert!(!auth.invites && !auth.invite_page_on() && !auth.password_page_on());
    }

    #[test]
    fn os_links_de_login_e_de_convite_seguem_a_mesma_regra() {
        for (key, kind, default) in [
            ("auth.links.login", LinkKind::Login, "/auth/link/abc"),
            ("auth.links.invite", LinkKind::Invite, "/auth/invite/abc"),
        ] {
            let with = |link: &str| AuthConfig::read(&config().with_override(key, link).unwrap());
            assert_eq!(
                AuthConfig::read(&config()).unwrap().link(kind, "abc"),
                default
            );
            assert_eq!(
                with("/go?t={token}").unwrap().link(kind, "abc"),
                "/go?t=abc"
            );
            assert!(with("https://app.example.com/g/{token}").is_ok());
            assert_eq!(
                with("/go").unwrap_err().to_string(),
                format!("{key} is `/go`: it carries `{{token}}` exactly once")
            );
            assert!(with("/a/{token}/{token}").is_err());
            assert!(with("//evil.example/{token}").is_err());
            assert!(with("javascript:{token}").is_err());
        }
    }

    #[test]
    fn so_o_link_de_login_ja_manda_email() {
        let config = config().with_override("auth.login_link", true).unwrap();
        assert!(AuthConfig::read(&config).unwrap().sends_mail());
    }

    #[test]
    fn a_conta_so_de_sso_e_a_que_nao_tem_senha_que_sirva() {
        let provider = OidcProviderConfig {
            provider: "oidc".into(),
            display_name: Some("Acme".into()),
            issuer_url: "https://idp.test".into(),
            client_id_env: "ID".into(),
            client_secret_env: "SECRET".into(),
            scopes: default_scopes(),
            require_verified_email: true,
        };
        let mut auth = AuthConfig::default();
        auth.oidc.providers.insert("acme".into(), provider);
        let account = |password: bool| crate::accounts::Account {
            id: uuid::Uuid::nil(),
            name: "Ana".into(),
            email: "ana@example.com".into(),
            password_hash: password.then(|| "hash".into()),
            verified: true,
            blocked: false,
        };
        let identity = |provider: &str, email_verified: bool| crate::accounts::Identity {
            id: uuid::Uuid::nil(),
            provider: provider.into(),
            email: Some("ana@example.com".into()),
            email_verified,
        };
        let confirmed = [identity("acme", true)];

        for (password_login, password, held) in [
            (true, true, false),
            (true, false, true),
            (false, true, true),
            (false, false, true),
        ] {
            auth.password_login = password_login;
            assert_eq!(
                !auth.held_by_sso(&account(password), &confirmed).is_empty(),
                held,
                "password_login {password_login}, password {password}"
            );
        }
        assert_eq!(auth.held_by_sso(&account(false), &confirmed), ["Acme"]);
        for other in [identity("acme", false), identity("gone", true)] {
            assert!(auth.held_by_sso(&account(false), &[other]).is_empty());
        }
        assert!(auth.held_by_sso(&account(false), &[]).is_empty());

        // The provider confirmed another address: it holds only an account that has the mark.
        let mut elsewhere = identity("acme", true);
        elsewhere.email = Some("stranger@example.com".into());
        let mut unproved = account(false);
        assert_eq!(auth.held_by_sso(&unproved, &[elsewhere.clone()]), ["Acme"]);
        unproved.verified = false;
        assert!(auth.held_by_sso(&unproved, &[elsewhere]).is_empty());
        assert_eq!(auth.held_by_sso(&unproved, &confirmed), ["Acme"]);

        auth.sso = false;
        assert!(auth.held_by_sso(&account(false), &confirmed).is_empty());
    }
}
