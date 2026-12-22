use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::auth::{AuthGate, BoxFuture, GARRYSMOD_APP_ID, VAC_SUPPORTED, VAC_UNSUPPORTED_REASON};
use crate::error::{SteamError, SteamResult};

/// Filter parameters for community server list queries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerQueryFilter {
    pub app_id: Option<u32>,
    pub map: Option<String>,
    pub gamemode: Option<String>,
    pub search: Option<String>,
    pub max_players: Option<u32>,
    pub not_empty: bool,
    pub not_full: bool,
    pub secure_only: Option<bool>,
    pub limit: Option<u32>,
}

/// Entry returned from a Steam server browser query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerEntry {
    pub addr: String,
    pub name: String,
    pub map: String,
    pub gamemode: Option<String>,
    pub players: u32,
    pub max_players: u32,
    pub bots: u32,
    pub ping_ms: Option<u32>,
    pub vac_secured: bool,
    pub joinable_without_vac: bool,
    pub app_id: u32,
}

/// Honest AuthSessionTicket result for non-VAC community server authentication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthTicketResult {
    pub granted: bool,
    pub ticket_hex: Option<String>,
    pub steamid64: Option<String>,
    pub app_id: u32,
    pub owns_app: Option<bool>,
    pub vac_supported: bool,
    pub reason: String,
}

/// Pluggable backend for server list queries and non-VAC auth tickets.
pub trait ServerQueryBackend: Send + Sync {
    fn name(&self) -> &str;

    fn query_servers<'a>(
        &'a self,
        filter: &'a ServerQueryFilter,
    ) -> BoxFuture<'a, SteamResult<Vec<ServerEntry>>>;

    fn request_auth_ticket<'a>(
        &'a self,
        app_id: u32,
    ) -> BoxFuture<'a, SteamResult<Option<String>>>;
}

/// Default backend that reports honestly when no Steam CM session is active.
#[derive(Debug, Default)]
pub struct UnconfiguredServerBackend;

impl ServerQueryBackend for UnconfiguredServerBackend {
    fn name(&self) -> &str {
        "unconfigured"
    }

    fn query_servers<'a>(
        &'a self,
        _filter: &'a ServerQueryFilter,
    ) -> BoxFuture<'a, SteamResult<Vec<ServerEntry>>> {
        Box::pin(async {
            Err(SteamError::NotImplemented(
                "server list query requires an active Steam CM backend (enable feature `cm-client` or inject a ServerQueryBackend)".into(),
            ))
        })
    }

    fn request_auth_ticket<'a>(
        &'a self,
        _app_id: u32,
    ) -> BoxFuture<'a, SteamResult<Option<String>>> {
        Box::pin(async { Ok(None) })
    }
}

/// Account-gated server query and non-VAC auth ticket client.
#[derive(Clone)]
pub struct ServerClient {
    auth: AuthGate,
    backend: Arc<dyn ServerQueryBackend>,
}

impl ServerClient {
    pub fn new(auth: AuthGate, backend: Arc<dyn ServerQueryBackend>) -> Self {
        Self { auth, backend }
    }

    pub fn backend_name(&self) -> &str {
        self.backend.name()
    }

    /// Query game servers (account-gated).
    pub async fn query_servers(&self, filter: &ServerQueryFilter) -> SteamResult<Vec<ServerEntry>> {
        self.auth.require_session()?;
        self.backend.query_servers(filter).await
    }

    /// Request an AuthSessionTicket for non-VAC community servers (account-gated).
    ///
    /// Always reports `vac_supported: false` honestly.
    pub async fn request_auth_ticket(&self, app_id: Option<u32>) -> SteamResult<AuthTicketResult> {
        let session = self.auth.require_session()?;
        let target_app = app_id.unwrap_or(GARRYSMOD_APP_ID);
        let owns_app = if target_app == GARRYSMOD_APP_ID {
            session.owns_gmod
        } else {
            None
        };

        if owns_app == Some(false) {
            return Ok(AuthTicketResult {
                granted: false,
                ticket_hex: None,
                steamid64: Some(session.steamid64),
                app_id: target_app,
                owns_app,
                vac_supported: VAC_SUPPORTED,
                reason: format!(
                    "Account does not own app {target_app}. {VAC_UNSUPPORTED_REASON}"
                ),
            });
        }

        match self.backend.request_auth_ticket(target_app).await? {
            Some(ticket_hex) => Ok(AuthTicketResult {
                granted: true,
                ticket_hex: Some(ticket_hex),
                steamid64: Some(session.steamid64),
                app_id: target_app,
                owns_app,
                vac_supported: VAC_SUPPORTED,
                reason: format!(
                    "Ticket issued for non-VAC community servers only. {VAC_UNSUPPORTED_REASON}"
                ),
            }),
            None => Ok(AuthTicketResult {
                granted: false,
                ticket_hex: None,
                steamid64: Some(session.steamid64),
                app_id: target_app,
                owns_app,
                vac_supported: VAC_SUPPORTED,
                reason: format!(
                    "AuthSessionTicket issuance requires an active Steam CM session (feature `cm-client`). {VAC_UNSUPPORTED_REASON}"
                ),
            }),
        }
    }
}
