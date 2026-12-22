use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Kind of Steam Guard second-factor challenge required to complete login.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteamGuardKind {
    Email,
    Totp,
    DeviceConfirmation,
}

/// Errors returned by `opengmod-steam`.
#[derive(Debug, Error)]
pub enum SteamError {
    #[error("Steam login is required before accessing online features")]
    LoginRequired,

    #[error("invalid Steam credentials: {0}")]
    InvalidCredentials(String),

    #[error("Steam Guard verification is required ({kind:?})")]
    SteamGuardRequired { kind: SteamGuardKind },

    #[error("invalid login state transition: {0}")]
    InvalidState(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("network error: {0}")]
    Network(String),

    #[error("Steam rejected the request: {0}")]
    Denied(String),

    #[error("Steam CM connection is unavailable: {0}")]
    CmUnavailable(String),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("unsupported operation: {0}")]
    Unsupported(String),

    #[error("not implemented: {0}")]
    NotImplemented(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("serialization error: {0}")]
    Serialization(String),

    #[error("token storage error: {0}")]
    Storage(String),

    #[error("operation cancelled")]
    Cancelled,
}

impl SteamError {
    /// Stable machine-readable error code for IPC and UI integration.
    pub fn code(&self) -> &'static str {
        match self {
            Self::LoginRequired => "login_required",
            Self::InvalidCredentials(_) => "invalid_credentials",
            Self::SteamGuardRequired { .. } => "steam_guard_required",
            Self::InvalidState(_) => "invalid_state",
            Self::InvalidInput(_) => "invalid_input",
            Self::Network(_) => "network_error",
            Self::Denied(_) => "steam_denied",
            Self::CmUnavailable(_) => "cm_unavailable",
            Self::Protocol(_) => "protocol_error",
            Self::NotFound(_) => "not_found",
            Self::Unsupported(_) => "unsupported",
            Self::NotImplemented(_) => "not_implemented",
            Self::Io(_) => "io_error",
            Self::Serialization(_) => "serialization_error",
            Self::Storage(_) => "storage_error",
            Self::Cancelled => "cancelled",
        }
    }
}

pub type SteamResult<T> = Result<T, SteamError>;
