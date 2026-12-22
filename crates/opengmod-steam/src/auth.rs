use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};

use crate::error::{SteamError, SteamGuardKind, SteamResult};

/// Base SteamID64 for public individual Steam accounts.
pub const PUBLIC_INDIVIDUAL_STEAMID64_BASE: u64 = 76_561_197_960_265_728;

/// Garry's Mod Steam application ID.
pub const GARRYSMOD_APP_ID: u32 = 4000;

/// VAC is not supported by OpenGMod because client modules are unsigned.
pub const VAC_SUPPORTED: bool = false;

/// Honest user-facing explanation of the VAC limitation.
pub const VAC_UNSUPPORTED_REASON: &str = "VAC-secured servers require Valve's signed Steam runtime and signed game modules; opengmod runs unsigned client modules, so access to VAC-secured servers is disabled.";

/// Convenience boxed future alias for object-safe async traits.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Authenticated Steam account session summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSession {
    pub steamid64: String,
    pub account_name: String,
    pub personaname: String,
    pub avatar_url: Option<String>,
    pub owns_gmod: Option<bool>,
    pub vac_supported: bool,
}

impl AccountSession {
    /// Create a new account session with `vac_supported` locked to `false`.
    pub fn new(
        steamid64: impl Into<String>,
        account_name: impl Into<String>,
        personaname: impl Into<String>,
        avatar_url: Option<String>,
        owns_gmod: Option<bool>,
    ) -> Self {
        Self {
            steamid64: steamid64.into(),
            account_name: account_name.into(),
            personaname: personaname.into(),
            avatar_url,
            owns_gmod,
            vac_supported: VAC_SUPPORTED,
        }
    }

    fn normalized(mut self) -> Self {
        self.vac_supported = VAC_SUPPORTED;
        self
    }
}

/// Current authentication state machine state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AuthState {
    LoggedOut,
    Connecting,
    AwaitingQr { challenge_url: String },
    AwaitingSteamGuard { kind: SteamGuardKind },
    LoggedIn(AccountSession),
}

/// Supported login methods. Secrets are redacted in `Debug` output.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum LoginMethod {
    Password {
        username: String,
        password: String,
    },
    QrCode,
    RefreshToken {
        account_name: String,
        refresh_token: String,
    },
}

impl fmt::Debug for LoginMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Password { username, .. } => f
                .debug_struct("Password")
                .field("username", username)
                .field("password", &"[REDACTED]")
                .finish(),
            Self::QrCode => f.write_str("QrCode"),
            Self::RefreshToken { account_name, .. } => f
                .debug_struct("RefreshToken")
                .field("account_name", account_name)
                .field("refresh_token", &"[REDACTED]")
                .finish(),
        }
    }
}

/// Challenge returned when starting a Steam QR code login session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QrLoginChallenge {
    pub challenge_id: String,
    pub challenge_url: String,
    pub expires_in_secs: u64,
}

/// Result of polling an active QR login challenge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QrPollStatus {
    Pending,
    /// Steam rotated the challenge URL for the active QR login session.
    Rotated {
        challenge_url: String,
    },
    Completed {
        session: AccountSession,
        refresh_token: Option<String>,
    },
    Expired,
    Denied,
}

/// Result of a password, refresh-token, or Steam Guard auth attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthOutcome {
    LoggedIn {
        session: AccountSession,
        refresh_token: Option<String>,
    },
    GuardRequired {
        kind: SteamGuardKind,
    },
}

/// Secure persistence seam for Steam refresh/machine tokens ONLY.
///
/// Implementations must never persist plaintext passwords on disk.
pub trait TokenStorage: Send + Sync {
    fn load_refresh_token(&self, account_name: &str) -> SteamResult<Option<String>>;
    fn save_refresh_token(&self, account_name: &str, token: &str) -> SteamResult<()>;
    fn delete_refresh_token(&self, account_name: &str) -> SteamResult<()>;
    fn list_accounts(&self) -> SteamResult<Vec<String>> {
        Ok(Vec::new())
    }
}

/// In-memory token storage used by default and in unit tests.
#[derive(Debug, Default)]
pub struct MemoryTokenStorage {
    tokens: Mutex<HashMap<String, String>>,
}

impl MemoryTokenStorage {
    pub fn new() -> Self {
        Self::default()
    }
}

impl TokenStorage for MemoryTokenStorage {
    fn load_refresh_token(&self, account_name: &str) -> SteamResult<Option<String>> {
        let guard = self
            .tokens
            .lock()
            .map_err(|_| SteamError::Storage("token storage lock poisoned".into()))?;
        Ok(guard.get(account_name).cloned())
    }

    fn save_refresh_token(&self, account_name: &str, token: &str) -> SteamResult<()> {
        if account_name.trim().is_empty() || token.trim().is_empty() {
            return Err(SteamError::InvalidInput(
                "account_name and refresh token must be non-empty".into(),
            ));
        }
        let mut guard = self
            .tokens
            .lock()
            .map_err(|_| SteamError::Storage("token storage lock poisoned".into()))?;
        guard.insert(account_name.to_owned(), token.to_owned());
        Ok(())
    }

    fn delete_refresh_token(&self, account_name: &str) -> SteamResult<()> {
        let mut guard = self
            .tokens
            .lock()
            .map_err(|_| SteamError::Storage("token storage lock poisoned".into()))?;
        guard.remove(account_name);
        Ok(())
    }

    fn list_accounts(&self) -> SteamResult<Vec<String>> {
        let guard = self
            .tokens
            .lock()
            .map_err(|_| SteamError::Storage("token storage lock poisoned".into()))?;
        let mut accounts: Vec<String> = guard.keys().cloned().collect();
        accounts.sort();
        Ok(accounts)
    }
}

/// Shared login gate checked before every online Steam operation.
#[derive(Debug, Clone)]
pub struct AuthGate {
    state: Arc<RwLock<AuthState>>,
}

impl Default for AuthGate {
    fn default() -> Self {
        Self::new()
    }
}

impl AuthGate {
    /// Create a gate initialized to `AuthState::LoggedOut`.
    pub fn new() -> Self {
        Self {
            state: Arc::new(RwLock::new(AuthState::LoggedOut)),
        }
    }

    /// Return a snapshot of the current authentication state.
    pub fn state(&self) -> AuthState {
        self.state
            .read()
            .map(|guard| guard.clone())
            .unwrap_or(AuthState::LoggedOut)
    }

    /// Return `true` only when a verified session is active.
    pub fn is_logged_in(&self) -> bool {
        matches!(self.state(), AuthState::LoggedIn(_))
    }

    /// Return the current session if logged in.
    pub fn session(&self) -> Option<AccountSession> {
        match self.state() {
            AuthState::LoggedIn(session) => Some(session.normalized()),
            _ => None,
        }
    }

    /// Enforce login before executing an online operation.
    pub fn require_session(&self) -> SteamResult<AccountSession> {
        self.session().ok_or(SteamError::LoginRequired)
    }

    /// Update the current state. Forces `vac_supported` to `false` on sessions.
    pub fn set_state(&self, next: AuthState) {
        let normalized = match next {
            AuthState::LoggedIn(session) => AuthState::LoggedIn(session.normalized()),
            other => other,
        };
        if let Ok(mut guard) = self.state.write() {
            *guard = normalized;
        }
    }

    /// Transition back to `AuthState::LoggedOut`.
    pub fn logout(&self) {
        self.set_state(AuthState::LoggedOut);
    }
}

/// Validate a public individual SteamID64 string (matches `steam_signin.py`).
pub fn validate_steamid64(steamid: &str) -> bool {
    if steamid.len() != 17 || !steamid.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(parsed) = steamid.parse::<u64>() else {
        return false;
    };
    parsed
        .checked_sub(PUBLIC_INDIVIDUAL_STEAMID64_BASE)
        .map(|account_id| account_id > 0 && account_id <= u32::MAX as u64)
        .unwrap_or(false)
}

/// Pluggable backend for native Steam CM authentication.
pub trait SteamAuthBackend: Send + Sync {
    fn name(&self) -> &str;

    /// Optionally attach the service's redacted diagnostic logger.
    fn attach_logger(&self, _logger: crate::log::SteamLogger) {}

    /// Optionally attach the service's hot-swappable HTTP client.
    fn attach_shared_http(&self, _shared_http: crate::proxy::SharedHttpClient) {}

    fn login_password<'a>(
        &'a self,
        username: &'a str,
        password: &'a str,
    ) -> BoxFuture<'a, SteamResult<AuthOutcome>>;

    fn start_qr_login<'a>(&'a self) -> BoxFuture<'a, SteamResult<QrLoginChallenge>>;

    fn poll_qr_login<'a>(
        &'a self,
        challenge_id: &'a str,
    ) -> BoxFuture<'a, SteamResult<QrPollStatus>>;

    fn login_refresh_token<'a>(
        &'a self,
        account_name: &'a str,
        refresh_token: &'a str,
    ) -> BoxFuture<'a, SteamResult<AuthOutcome>>;

    fn submit_steam_guard<'a>(&'a self, code: &'a str) -> BoxFuture<'a, SteamResult<AuthOutcome>>;

    fn logout<'a>(&'a self) -> BoxFuture<'a, SteamResult<()>>;

    /// Return a clone of the active Steam CM connection, when the backend holds one.
    ///
    /// Used by the native depot CDN downloader. Defaults to `None` for backends
    /// that do not maintain a live CM session.
    #[cfg(feature = "cm-client")]
    fn cm_connection<'a>(&'a self) -> BoxFuture<'a, Option<steam_vent::Connection>> {
        Box::pin(async { None })
    }
}

/// Default backend when no CM client implementation is attached.
///
/// Always fails honestly rather than fabricating a logged-in session.
#[derive(Debug, Default)]
pub struct UnconfiguredAuthBackend;

impl UnconfiguredAuthBackend {
    const MSG: &'static str = "native Steam CM authentication backend is not configured; compile with feature `cm-client` (steam-vent) or inject a custom SteamAuthBackend";
}

impl SteamAuthBackend for UnconfiguredAuthBackend {
    fn name(&self) -> &str {
        "unconfigured"
    }

    fn login_password<'a>(
        &'a self,
        _username: &'a str,
        _password: &'a str,
    ) -> BoxFuture<'a, SteamResult<AuthOutcome>> {
        Box::pin(async { Err(SteamError::NotImplemented(Self::MSG.into())) })
    }

    fn start_qr_login<'a>(&'a self) -> BoxFuture<'a, SteamResult<QrLoginChallenge>> {
        Box::pin(async { Err(SteamError::NotImplemented(Self::MSG.into())) })
    }

    fn poll_qr_login<'a>(
        &'a self,
        _challenge_id: &'a str,
    ) -> BoxFuture<'a, SteamResult<QrPollStatus>> {
        Box::pin(async { Err(SteamError::NotImplemented(Self::MSG.into())) })
    }

    fn login_refresh_token<'a>(
        &'a self,
        _account_name: &'a str,
        _refresh_token: &'a str,
    ) -> BoxFuture<'a, SteamResult<AuthOutcome>> {
        Box::pin(async { Err(SteamError::NotImplemented(Self::MSG.into())) })
    }

    fn submit_steam_guard<'a>(&'a self, _code: &'a str) -> BoxFuture<'a, SteamResult<AuthOutcome>> {
        Box::pin(async { Err(SteamError::NotImplemented(Self::MSG.into())) })
    }

    fn logout<'a>(&'a self) -> BoxFuture<'a, SteamResult<()>> {
        Box::pin(async { Ok(()) })
    }
}
