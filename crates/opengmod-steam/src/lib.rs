//! Account-gated Steam companion service for OpenGMod.
//!
//! Design invariants:
//! - Account-gated operations (Workshop downloads, player profile/avatar sync,
//!   server list queries, AuthSessionTicket requests) require an authenticated
//!   Steam session and return `SteamError::LoginRequired` when logged out.
//! - Public read-only Workshop browse, item details, and collection details are
//!   accessible without Steam login (IPC still requires the local Bearer token).
//! - Never fabricates remote data or fakes login/downloads.
//! - Honest VAC boundary: `vac_supported` is always `false`.

pub mod auth;
#[cfg(feature = "cm-client")]
pub mod cm;
#[cfg(feature = "cm-client")]
pub mod native;
#[cfg(feature = "cm-client")]
pub use cm::SteamVentAuthBackend;
pub mod error;
pub mod ipc;
pub mod log;
pub mod profile;
pub mod proxy;
pub mod servers;
pub mod workshop;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use auth::{
    validate_steamid64, AccountSession, AuthGate, AuthOutcome, AuthState, LoginMethod,
    MemoryTokenStorage, QrLoginChallenge, QrPollStatus, SteamAuthBackend, TokenStorage,
    UnconfiguredAuthBackend, GARRYSMOD_APP_ID, PUBLIC_INDIVIDUAL_STEAMID64_BASE, VAC_SUPPORTED,
    VAC_UNSUPPORTED_REASON,
};
pub use error::{SteamError, SteamGuardKind, SteamResult};
pub use ipc::{
    default_ipc_discovery_path, start_ipc_server, start_ipc_server_with_options,
    GameActivitySnapshot, IpcConfig, IpcDiscoveryFile, IpcServerHandle, IpcServerOptions, IpcStatus,
    UiFocusRequest, IPC_DISCOVERY_FILE_NAME,
};
pub use log::{SteamLogEntry, SteamLogger, MAX_STEAM_LOG_ENTRIES};
pub use profile::{
    avatar_filename, fetch_avatar_bytes, format_profile_vdf, parse_profile_vdf, read_profile_vdf,
    read_profile_vdf_at, sanitize_personaname, validate_avatar_jpeg, validate_steam_avatar_url,
    write_profile_vdf_atomic, PlayerProfile, MAX_AVATAR_BYTES, PROFILE_VDF_FILENAME,
    STEAM_AVATAR_ORIGINS,
};
pub use proxy::{
    build_http_client_with_proxy, format_error_chain, normalize_proxy_url, probe_connectivity,
    redact_proxy_url, resolve_effective_proxy_label, ProxyConfig, ProxyMode, ProxyProvider,
    ProxyTestResult, SharedHttpClient, DEFAULT_CONNECTIVITY_TEST_URL,
};
pub use servers::{
    AuthTicketResult, ServerClient, ServerEntry, ServerQueryBackend, ServerQueryFilter,
    UnconfiguredServerBackend,
};
pub use workshop::{
    build_workshop_browse_url, decode_maybe_gzip_limited, detect_image_content_type,
    fetch_collection_details, fetch_published_file_details, fetch_published_file_details_batch,
    fetch_workshop_browse, parse_published_file_details_batch_json,
    parse_published_file_details_json, parse_workshop_browse_html, parse_workshop_browse_ssr,
    parse_workshop_input, validate_steam_image_url, CachedPreviewImage, DownloadProgress,
    DownloadQueue, DownloadStatus, DownloadTask, ExternalToolBackend, ExternalToolKind,
    NativeCdnBackend, WorkshopBackend, WorkshopBrowseItem, WorkshopBrowseQuery,
    WorkshopBrowseResult, WorkshopBrowseSort, WorkshopClient, WorkshopCollection, WorkshopItem,
    MAX_PREVIEW_IMAGE_BYTES, STEAM_IMAGE_HOSTS,
};

/// Status snapshot exposed by `SteamService::status` and `GET /v1/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteamServiceStatus {
    pub auth_state: AuthState,
    pub logged_in: bool,
    pub vac_supported: bool,
    pub vac_reason: String,
    pub auth_backend: String,
    pub workshop_backend: String,
    pub server_backend: String,
    pub download_count: usize,
}

/// Build an Android-friendly rustls HTTP client with redirects disabled.
pub fn build_http_client() -> SteamResult<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(45))
        .user_agent(concat!("OpenGMod-Steam/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| SteamError::Network(err.to_string()))
}

/// Thread-safe facade for all account-gated Steam companion functionality.
#[derive(Clone)]
pub struct SteamService {
    auth: AuthGate,
    auth_backend: Arc<dyn SteamAuthBackend>,
    token_storage: Arc<dyn TokenStorage>,
    shared_http: SharedHttpClient,
    workshop: WorkshopClient,
    servers: ServerClient,
    logger: SteamLogger,
}

impl SteamService {
    /// Construct a service with default safe backends (in-memory token store,
    /// honest unconfigured CM backends, native CDN skeleton).
    pub fn new() -> SteamResult<Self> {
        let http = build_http_client()?;
        Self::with_backends(
            Arc::new(UnconfiguredAuthBackend),
            Arc::new(MemoryTokenStorage::new()),
            Arc::new(NativeCdnBackend),
            Arc::new(UnconfiguredServerBackend),
            http,
        )
    }

    /// Construct a service with caller-supplied backends.
    pub fn with_backends(
        auth_backend: Arc<dyn SteamAuthBackend>,
        token_storage: Arc<dyn TokenStorage>,
        workshop_backend: Arc<dyn WorkshopBackend>,
        server_backend: Arc<dyn ServerQueryBackend>,
        http: reqwest::Client,
    ) -> SteamResult<Self> {
        let logger = SteamLogger::default();
        let shared_http = SharedHttpClient::new(http, None);
        shared_http.attach_logger(logger.clone());
        auth_backend.attach_logger(logger.clone());
        auth_backend.attach_shared_http(shared_http.clone());
        let auth = AuthGate::new();
        let workshop = WorkshopClient::with_shared_http(
            auth.clone(),
            shared_http.clone(),
            workshop_backend,
            logger.clone(),
        );
        #[cfg(feature = "cm-client")]
        {
            let auth_for_cm = auth_backend.clone();
            workshop.set_cm_provider(Arc::new(move || -> crate::auth::BoxFuture<
                'static,
                Option<steam_vent::Connection>,
            > {
                let backend = auth_for_cm.clone();
                Box::pin(async move { backend.cm_connection().await })
            }));
        }
        let servers = ServerClient::new(auth.clone(), server_backend);
        logger.info(
            "service",
            format!(
                "initialized SteamService (auth_backend={}, vac_supported={})",
                auth_backend.name(),
                VAC_SUPPORTED
            ),
        );
        Ok(Self {
            auth,
            auth_backend,
            token_storage,
            shared_http,
            workshop,
            servers,
            logger,
        })
    }

    /// Register a dynamic OS system-proxy provider so toggling the system proxy
    /// at runtime takes effect automatically in `ProxyMode::System`.
    pub fn set_system_proxy_provider(&self, provider: ProxyProvider) {
        self.shared_http.set_system_proxy_provider(provider);
        self.shared_http.refresh_system_proxy_now();
    }

    /// Hot-swap the outgoing HTTP proxy configuration used by Workshop, profile,
    /// and auth Web API requests. Returns the redacted effective proxy URL, if any.
    pub fn set_proxy_config(
        &self,
        config: &ProxyConfig,
        system_proxy: Option<&str>,
    ) -> SteamResult<Option<String>> {
        let effective = self.shared_http.set_config(config, system_proxy)?;
        self.logger.info(
            "proxy",
            format!(
                "proxy configured (mode={}, effective={})",
                config.mode.as_str(),
                effective.as_deref().unwrap_or("direct")
            ),
        );
        Ok(effective)
    }

    /// Return the currently active redacted proxy URL, if any.
    pub fn effective_proxy(&self) -> Option<String> {
        self.shared_http.effective_proxy()
    }

    /// Probe connectivity against `url` (or default Workshop browse URL if empty).
    pub async fn test_connectivity(&self, url: &str) -> ProxyTestResult {
        let client = self.shared_http.get();
        let effective = self.shared_http.effective_proxy();
        let result = probe_connectivity(&client, url, effective.clone()).await;
        if result.ok {
            self.logger.info(
                "proxy",
                format!(
                    "connectivity ok (status={:?}, latency={}ms, proxy={})",
                    result.status,
                    result.latency_ms,
                    effective.as_deref().unwrap_or("direct")
                ),
            );
        } else {
            self.logger.warn(
                "proxy",
                format!(
                    "connectivity failed (status={:?}, latency={}ms, proxy={}, err={})",
                    result.status,
                    result.latency_ms,
                    effective.as_deref().unwrap_or("direct"),
                    result.error.as_deref().unwrap_or("unknown")
                ),
            );
        }
        result
    }

    /// Return a snapshot of redacted Steam protocol and login logs.
    pub fn logs(&self) -> Vec<SteamLogEntry> {
        self.logger.entries()
    }

    /// Append a redacted diagnostic log entry.
    pub fn record_log(&self, level: &str, scope: &str, message: impl Into<String>) {
        self.logger.record(level, scope, message);
    }

    /// Access the shared logger handle.
    pub fn logger(&self) -> &SteamLogger {
        &self.logger
    }

    pub fn auth_gate(&self) -> &AuthGate {
        &self.auth
    }

    pub fn auth_state(&self) -> AuthState {
        self.auth.state()
    }

    pub fn is_logged_in(&self) -> bool {
        self.auth.is_logged_in()
    }

    pub fn workshop(&self) -> &WorkshopClient {
        &self.workshop
    }

    pub fn servers(&self) -> &ServerClient {
        &self.servers
    }

    pub fn status(&self) -> SteamServiceStatus {
        let auth_state = self.auth.state();
        let logged_in = matches!(auth_state, AuthState::LoggedIn(_));
        SteamServiceStatus {
            auth_state,
            logged_in,
            vac_supported: VAC_SUPPORTED,
            vac_reason: VAC_UNSUPPORTED_REASON.to_owned(),
            auth_backend: self.auth_backend.name().to_owned(),
            workshop_backend: self.workshop.backend_name().to_owned(),
            server_backend: self.servers.backend_name().to_owned(),
            download_count: self.workshop.queue().len(),
        }
    }

    /// Sign in with account name and password (password is never persisted).
    pub async fn login_password(&self, username: &str, password: &str) -> SteamResult<AuthState> {
        if username.trim().is_empty() || password.is_empty() {
            return Err(SteamError::InvalidInput(
                "username and password must be non-empty".into(),
            ));
        }
        self.logger
            .info("auth", format!("starting password login for account={}", username.trim()));
        self.auth.set_state(AuthState::Connecting);
        match self.auth_backend.login_password(username, password).await {
            Ok(outcome) => self.apply_auth_outcome(outcome),
            Err(err) => {
                self.logger.error("auth", format!("password login failed: {err}"));
                self.auth.set_state(AuthState::LoggedOut);
                Err(err)
            }
        }
    }

    /// Initiate a QR code sign-in challenge.
    pub async fn start_qr_login(&self) -> SteamResult<QrLoginChallenge> {
        self.logger.info("qr", "starting QR login challenge");
        self.auth.set_state(AuthState::Connecting);
        match self.auth_backend.start_qr_login().await {
            Ok(challenge) => {
                self.logger.info(
                    "qr",
                    format!(
                        "QR challenge ready (id={}, expires_in={}s)",
                        challenge.challenge_id, challenge.expires_in_secs
                    ),
                );
                self.auth.set_state(AuthState::AwaitingQr {
                    challenge_url: challenge.challenge_url.clone(),
                });
                Ok(challenge)
            }
            Err(err) => {
                self.logger.error("qr", format!("start_qr_login failed: {err}"));
                self.auth.set_state(AuthState::LoggedOut);
                Err(err)
            }
        }
    }

    /// Poll an active QR code challenge and transition to `LoggedIn` when approved.
    pub async fn poll_qr_login(&self, challenge_id: &str) -> SteamResult<AuthState> {
        if challenge_id.trim().is_empty() {
            return Err(SteamError::InvalidInput(
                "challenge_id must be non-empty".into(),
            ));
        }
        match self.auth_backend.poll_qr_login(challenge_id).await {
            Ok(QrPollStatus::Pending) => Ok(self.auth.state()),
            Ok(QrPollStatus::Rotated { challenge_url }) => {
                self.logger
                    .info("qr", "QR challenge URL rotated by Steam; updating state");
                let next = AuthState::AwaitingQr { challenge_url };
                self.auth.set_state(next.clone());
                Ok(next)
            }
            Ok(QrPollStatus::Completed {
                session,
                refresh_token,
            }) => {
                self.logger.info(
                    "qr",
                    format!(
                        "QR login completed for steamid64={} account={} (refresh_token_present={})",
                        session.steamid64,
                        session.account_name,
                        refresh_token.is_some()
                    ),
                );
                self.apply_auth_outcome(AuthOutcome::LoggedIn {
                    session,
                    refresh_token,
                })
            }
            Ok(QrPollStatus::Expired) => {
                self.logger
                    .warn("qr", format!("QR challenge {challenge_id} expired"));
                self.auth.set_state(AuthState::LoggedOut);
                Ok(AuthState::LoggedOut)
            }
            Ok(QrPollStatus::Denied) => {
                self.logger
                    .warn("qr", format!("QR challenge {challenge_id} denied by user or Steam"));
                self.auth.set_state(AuthState::LoggedOut);
                Ok(AuthState::LoggedOut)
            }
            Err(err) => {
                self.logger
                    .error("qr", format!("poll_qr_login error ({challenge_id}): {err}"));
                Err(err)
            }
        }
    }

    /// Resume a session using a previously saved refresh token.
    pub async fn login_with_saved_token(&self, account_name: &str) -> SteamResult<AuthState> {
        let token = self
            .token_storage
            .load_refresh_token(account_name)?
            .ok_or(SteamError::LoginRequired)?;
        self.login_with_refresh_token(account_name, &token).await
    }

    /// Sign in with an explicit refresh token (never a plaintext password).
    pub async fn login_with_refresh_token(
        &self,
        account_name: &str,
        refresh_token: &str,
    ) -> SteamResult<AuthState> {
        if account_name.trim().is_empty() || refresh_token.trim().is_empty() {
            return Err(SteamError::InvalidInput(
                "account_name and refresh_token must be non-empty".into(),
            ));
        }
        self.auth.set_state(AuthState::Connecting);
        match self
            .auth_backend
            .login_refresh_token(account_name, refresh_token)
            .await
        {
            Ok(outcome) => self.apply_auth_outcome(outcome),
            Err(err) => {
                self.auth.set_state(AuthState::LoggedOut);
                Err(err)
            }
        }
    }

    /// Submit a Steam Guard verification code during `AwaitingSteamGuard`.
    pub async fn submit_steam_guard(&self, code: &str) -> SteamResult<AuthState> {
        if !matches!(self.auth.state(), AuthState::AwaitingSteamGuard { .. }) {
            return Err(SteamError::InvalidState(
                "no Steam Guard challenge is currently active".into(),
            ));
        }
        if code.trim().is_empty() {
            return Err(SteamError::InvalidInput(
                "Steam Guard code must be non-empty".into(),
            ));
        }
        match self.auth_backend.submit_steam_guard(code).await {
            Ok(outcome) => self.apply_auth_outcome(outcome),
            Err(err) => Err(err),
        }
    }

    /// Clear the active session and notify the backend.
    pub async fn logout(&self) -> SteamResult<()> {
        let current = self.auth.session();
        self.auth.logout();
        if let Some(session) = current {
            let _ = self
                .token_storage
                .delete_refresh_token(&session.account_name);
        }
        self.auth_backend.logout().await
    }

    /// Return the active account session (account-gated).
    pub fn get_profile(&self) -> SteamResult<AccountSession> {
        self.auth.require_session()
    }

    /// Write the logged-in account profile to `<game_dir>/cfg/hl2sb_steam_profile.vdf` (account-gated).
    pub async fn sync_profile_vdf(&self, game_dir: &Path) -> SteamResult<PathBuf> {
        let session = self.auth.require_session()?;
        let profile = PlayerProfile::new(
            session.steamid64,
            Some(session.personaname),
            session.avatar_url.clone(),
        )?;
        let avatar_bytes = match profile.avatar_url.as_deref() {
            Some(url) => fetch_avatar_bytes(&self.shared_http.get(), url).await.ok(),
            None => None,
        };
        write_profile_vdf_atomic(game_dir, &profile, avatar_bytes.as_deref())
    }

    /// Parse Workshop IDs, item URLs, collection URLs, or batch lists.
    pub fn parse_workshop_input(&self, input: &str) -> Vec<u64> {
        parse_workshop_input(input)
    }

    /// Fetch Workshop item metadata (public read-only, no login required).
    pub async fn get_workshop_info(&self, workshop_id: u64) -> SteamResult<WorkshopItem> {
        self.workshop.get_item_info(workshop_id).await
    }

    /// Browse and search Garry's Mod Workshop items (public read-only, no login required).
    pub async fn browse_workshop(
        &self,
        query: &WorkshopBrowseQuery,
    ) -> SteamResult<WorkshopBrowseResult> {
        self.workshop.browse_workshop(query).await
    }

    /// Browse Workshop items bypassing the in-memory TTL cache.
    pub async fn browse_workshop_fresh(
        &self,
        query: &WorkshopBrowseQuery,
    ) -> SteamResult<WorkshopBrowseResult> {
        self.workshop.browse_workshop_fresh(query).await
    }

    /// Fetch and cache a Workshop preview thumbnail (public read-only, max 2 MiB).
    pub async fn get_workshop_preview(&self, workshop_id: u64) -> SteamResult<CachedPreviewImage> {
        self.workshop.get_preview_image(workshop_id).await
    }

    /// Fetch Workshop collection metadata (public read-only, no login required).
    pub async fn get_collection_info(&self, collection_id: u64) -> SteamResult<WorkshopCollection> {
        self.workshop.get_collection_info(collection_id).await
    }

    /// Enqueue a Workshop download (account-gated).
    pub fn enqueue_download(
        &self,
        workshop_id: u64,
        title: Option<String>,
        output_dir: PathBuf,
    ) -> SteamResult<DownloadTask> {
        self.workshop.enqueue_download(workshop_id, title, output_dir)
    }

    /// Configure or clear an optional external downloader (`steamcmd.exe` / `DepotDownloader`).
    pub fn set_external_tool(&self, tool: Option<ExternalToolBackend>) {
        self.workshop.set_external_tool(tool);
    }

    /// Convenience helper to configure an external `steamcmd.exe` path (or clear with `None`).
    pub fn set_external_tool_path(&self, path: Option<PathBuf>) {
        let tool = path.map(|exe| {
            ExternalToolBackend::new(ExternalToolKind::SteamCmd, exe, GARRYSMOD_APP_ID)
        });
        self.workshop.set_external_tool(tool);
    }

    pub fn list_downloads(&self) -> Vec<DownloadTask> {
        self.workshop.list_downloads()
    }

    pub fn cancel_download(&self, task_id: &str) -> SteamResult<DownloadTask> {
        self.workshop.cancel_download(task_id)
    }

    pub fn remove_download(&self, task_id: &str) -> SteamResult<DownloadTask> {
        self.workshop.remove_download(task_id)
    }

    pub fn clear_finished_downloads(&self) -> usize {
        self.workshop.clear_finished_downloads()
    }

    /// Retry a `Failed` or `Cancelled` download task (account-gated).
    pub fn retry_download(&self, task_id: &str) -> SteamResult<DownloadTask> {
        self.workshop.retry_download(task_id)
    }

    /// Query community game servers (account-gated).
    pub async fn query_servers(&self, filter: &ServerQueryFilter) -> SteamResult<Vec<ServerEntry>> {
        self.servers.query_servers(filter).await
    }

    /// Request a non-VAC community server AuthSessionTicket (account-gated).
    pub async fn request_auth_ticket(&self, app_id: Option<u32>) -> SteamResult<AuthTicketResult> {
        self.servers.request_auth_ticket(app_id).await
    }

    /// Start the loopback-only HTTP/JSON IPC server.
    pub async fn start_ipc(&self, config: IpcConfig) -> SteamResult<IpcServerHandle> {
        start_ipc_server(self.clone(), config).await
    }

    fn apply_auth_outcome(&self, outcome: AuthOutcome) -> SteamResult<AuthState> {
        match outcome {
            AuthOutcome::LoggedIn {
                session,
                refresh_token,
            } => {
                if let Some(token) = refresh_token {
                    match self
                        .token_storage
                        .save_refresh_token(&session.account_name, &token)
                    {
                        Ok(()) => {
                            self.logger.info(
                                "token",
                                format!("saved refresh token for account={}", session.account_name),
                            );
                        }
                        Err(err) => {
                            // Never drop a verified authenticated session solely because OS token storage failed.
                            self.logger.warn(
                                "token",
                                format!(
                                    "failed to persist refresh token for account={}: {err}",
                                    session.account_name
                                ),
                            );
                        }
                    }
                }
                self.logger.info(
                    "auth",
                    format!(
                        "state -> LoggedIn (steamid64={}, account={}, vac_supported={})",
                        session.steamid64, session.account_name, VAC_SUPPORTED
                    ),
                );
                let next = AuthState::LoggedIn(session);
                self.auth.set_state(next.clone());
                Ok(self.auth.state())
            }
            AuthOutcome::GuardRequired { kind } => {
                self.logger
                    .info("auth", format!("state -> AwaitingSteamGuard ({kind:?})"));
                let next = AuthState::AwaitingSteamGuard { kind };
                self.auth.set_state(next.clone());
                Ok(next)
            }
        }
    }
}
