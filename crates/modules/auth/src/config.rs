use rwfw_core::app::AppState;
use rwfw_core::config::AppConfig;
use rwfw_macros::route;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize)]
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
    #[serde(default)]
    pub oidc: OidcConfig,
}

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
    /// The `auth:` section, or the defaults when there is none.
    ///
    /// A section that is present but does not parse logs an error and keeps
    /// the defaults with the sign-in routes **off**: a typo must not turn back
    /// on a route the app meant to disable.
    pub fn from_state(state: &AppState) -> Self {
        Self::from_config(&state.config)
    }

    /// [`AuthConfig::from_state`] for code that has the config but no state.
    pub fn from_config(config: &AppConfig) -> Self {
        match config.module_config::<AuthConfig>("auth") {
            Ok(config) => config,
            Err(error) if is_missing(&error) => Self::default(),
            Err(error) => {
                tracing::error!(
                    error = %error,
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
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            session_ttl: default_session_ttl(),
            password_login: true,
            registration: true,
            sso: true,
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
    pub fn login_providers(self) -> Vec<LoginProvider> {
        if !self.sso {
            return Vec::new();
        }
        self.oidc
            .providers
            .into_iter()
            .map(|(name, provider)| LoginProvider {
                display_name: provider.display_name(&name),
                login_url: route!("/auth/sso/{provider}/start", provider = name),
                name,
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
        assert_eq!(auth.clone().login_providers().len(), 1);
        auth.sso = false;
        assert!(auth.login_providers().is_empty());
    }
}
