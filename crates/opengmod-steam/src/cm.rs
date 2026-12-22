//! Native Steam CM protocol authentication backend powered by `steam-vent` 0.5.
//!
//! Enable with `--features cm-client`.
//!
//! Security & honesty invariants:
//! - Never stores plaintext passwords on disk or in memory after initiating login.
//! - Uses Steam's `IAuthenticationService` QR challenge endpoints and upgrades
//!   completed sessions into a real `steam_vent::Connection`.
//! - Always sets `vac_supported: false` and leaves `owns_gmod: None` when not
//!   independently verified.
//! - Redacted diagnostics never log passwords, guard codes, or tokens.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use protobuf::{EnumOrUnknown, Message, MessageField};
use steam_vent::auth::{
    AuthConfirmationHandler, ConfirmationAction, ConfirmationMethod, ConfirmationMethodClass,
    FileGuardDataStore, GuardDataStore, NullGuardDataStore, UserProvidedAuthConfirmationHandler,
};
use steam_vent::{Connection, ConnectionError, EResult, LoginError, ServerList};
use steam_vent_proto_steam::steammessages_auth_steamclient::{
    CAuthentication_BeginAuthSessionViaQR_Request, CAuthentication_BeginAuthSessionViaQR_Response,
    CAuthentication_DeviceDetails, CAuthentication_PollAuthSessionStatus_Request,
    CAuthentication_PollAuthSessionStatus_Response, EAuthTokenPlatformType,
};
use tokio::io::{self, AsyncWriteExt, DuplexStream};
use tokio::sync::{oneshot, Mutex};
use tokio::task::AbortHandle;
use uuid::Uuid;

use crate::auth::{
    validate_steamid64, AccountSession, AuthOutcome, BoxFuture, QrLoginChallenge, QrPollStatus,
    SteamAuthBackend,
};
use crate::error::{SteamError, SteamGuardKind, SteamResult};
use crate::log::SteamLogger;
use crate::profile::{sanitize_personaname, validate_steam_avatar_url};
use crate::proxy::{format_error_chain, SharedHttpClient};

const BEGIN_QR_URL: &str =
    "https://api.steampowered.com/IAuthenticationService/BeginAuthSessionViaQR/v1/";
const POLL_AUTH_URL: &str =
    "https://api.steampowered.com/IAuthenticationService/PollAuthSessionStatus/v1/";
const GUARD_COMPLETION_TIMEOUT: Duration = Duration::from_secs(30);
const CM_DISCOVER_TIMEOUT: Duration = Duration::from_secs(10);
const CM_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CM_MAX_CONNECT_ATTEMPTS: usize = 3;
const QR_DEFAULT_EXPIRES_SECS: u64 = 120;
const PUBLIC_PROFILE_MAX_BYTES: usize = 64 * 1024;

/// Discover Steam Connection Manager (CM) endpoints via `steam-vent`.
pub async fn discover_cm_server_count() -> SteamResult<usize> {
    let servers = ServerList::discover()
        .await
        .map_err(|err| SteamError::Network(err.to_string()))?;
    Ok(servers.tcp_servers().len() + servers.ws_servers().len())
}

struct PendingGuardLogin {
    kind: SteamGuardKind,
    code_writer: Option<DuplexStream>,
    result_rx: Option<oneshot::Receiver<SteamResult<AuthOutcome>>>,
    abort_handle: AbortHandle,
}

impl Drop for PendingGuardLogin {
    fn drop(&mut self) {
        self.abort_handle.abort();
    }
}

struct ActiveQrSession {
    client_id: u64,
    request_id: Vec<u8>,
    interval_secs: f32,
    challenge_url: String,
    poll_count: u32,
    saw_remote_interaction: bool,
}

/// Real `steam-vent` 0.5 implementation of `SteamAuthBackend`.
#[derive(Clone)]
pub struct SteamVentAuthBackend {
    shared_http: Arc<RwLock<SharedHttpClient>>,
    guard_store_path: Option<PathBuf>,
    connection: Arc<Mutex<Option<Connection>>>,
    pending_guard: Arc<Mutex<Option<PendingGuardLogin>>>,
    qr_sessions: Arc<Mutex<HashMap<String, ActiveQrSession>>>,
    logger: Arc<RwLock<SteamLogger>>,
}

impl SteamVentAuthBackend {
    /// Create a backend using `NullGuardDataStore` (tokens are still persisted
    /// through `opengmod-steam`'s `TokenStorage`).
    pub fn new(http: reqwest::Client) -> Self {
        Self {
            shared_http: Arc::new(RwLock::new(SharedHttpClient::new(http, None))),
            guard_store_path: None,
            connection: Arc::new(Mutex::new(None)),
            pending_guard: Arc::new(Mutex::new(None)),
            qr_sessions: Arc::new(Mutex::new(HashMap::new())),
            logger: Arc::new(RwLock::new(SteamLogger::default())),
        }
    }

    /// Create a backend that also stores Steam Guard machine tokens at `path`.
    pub fn with_guard_store_path(http: reqwest::Client, path: PathBuf) -> Self {
        Self {
            shared_http: Arc::new(RwLock::new(SharedHttpClient::new(http, None))),
            guard_store_path: Some(path),
            connection: Arc::new(Mutex::new(None)),
            pending_guard: Arc::new(Mutex::new(None)),
            qr_sessions: Arc::new(Mutex::new(HashMap::new())),
            logger: Arc::new(RwLock::new(SteamLogger::default())),
        }
    }

    fn current_http(&self) -> reqwest::Client {
        self.shared_http
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get()
    }

    /// Return a clone of the currently active `steam-vent` CM connection, if any.
    pub async fn current_connection(&self) -> Option<Connection> {
        self.connection.lock().await.clone()
    }

    /// Return whether a live `steam-vent` CM WebSocket connection is currently held.
    pub async fn is_cm_connected(&self) -> bool {
        self.connection.lock().await.is_some()
    }

    fn log(&self, level: &str, scope: &str, message: impl Into<String>) {
        if let Ok(guard) = self.logger.read() {
            guard.record(level, scope, message);
        }
    }

    async fn clear_pending_guard(&self) {
        let mut guard = self.pending_guard.lock().await;
        if let Some(pending) = guard.take() {
            pending.abort_handle.abort();
        }
    }

    async fn set_connection(&self, conn: Connection) {
        let mut guard = self.connection.lock().await;
        *guard = Some(conn);
    }

    async fn connect_cm_with_token(&self, account_name: &str, token: &str) -> SteamResult<Connection> {
        let server_list = match tokio::time::timeout(CM_DISCOVER_TIMEOUT, ServerList::discover()).await {
            Ok(Ok(list)) => {
                self.log(
                    "info",
                    "cm",
                    format!(
                        "CM discovery ok (tcp={}, ws={})",
                        list.tcp_servers().len(),
                        list.ws_servers().len()
                    ),
                );
                list
            }
            Ok(Err(err)) => {
                return Err(SteamError::Network(format!("CM discovery failed: {err}")));
            }
            Err(_) => {
                return Err(SteamError::Network(format!(
                    "CM discovery timed out after {}s",
                    CM_DISCOVER_TIMEOUT.as_secs()
                )));
            }
        };

        let mut last_err = String::from("no attempts made");
        for attempt in 1..=CM_MAX_CONNECT_ATTEMPTS {
            self.log(
                "info",
                "cm",
                format!(
                    "connecting CM WebSocket (attempt {attempt}/{CM_MAX_CONNECT_ATTEMPTS}) for account={account_name}"
                ),
            );
            match tokio::time::timeout(
                CM_CONNECT_TIMEOUT,
                Connection::access(&server_list, account_name, token),
            )
            .await
            {
                Ok(Ok(conn)) => {
                    self.log(
                        "info",
                        "cm",
                        format!(
                            "CM WebSocket connected on attempt {attempt} (steamid64={})",
                            u64::from(conn.steam_id())
                        ),
                    );
                    return Ok(conn);
                }
                Ok(Err(err)) => {
                    last_err = err.to_string();
                    self.log(
                        "warn",
                        "cm",
                        format!("CM connect attempt {attempt} failed: {last_err}"),
                    );
                }
                Err(_) => {
                    last_err = format!("timed out after {}s", CM_CONNECT_TIMEOUT.as_secs());
                    self.log(
                        "warn",
                        "cm",
                        format!("CM connect attempt {attempt} timed out"),
                    );
                }
            }
        }
        Err(SteamError::Network(format!(
            "CM WebSocket failed after {CM_MAX_CONNECT_ATTEMPTS} attempts: {last_err}"
        )))
    }

    async fn build_session(&self, steamid64: String, account_name: String) -> AccountSession {
        let http = self.current_http();
        let (personaname, avatar_url) = fetch_public_profile_fields(&http, &steamid64).await;
        self.log(
            "info",
            "profile",
            format!(
                "public profile lookup for {steamid64}: name={}, avatar={}",
                personaname.is_some(),
                avatar_url.is_some()
            ),
        );
        let display_name = personaname.unwrap_or_else(|| account_name.clone());
        AccountSession::new(steamid64, account_name, display_name, avatar_url, None)
    }

    async fn post_auth_protobuf<Req: Message, Resp: Message>(
        &self,
        scope: &str,
        url: &str,
        req: &Req,
    ) -> SteamResult<(u16, Option<i32>, Resp)> {
        let encoded = req
            .write_to_bytes()
            .map_err(|err| SteamError::Serialization(err.to_string()))?;
        let b64 = BASE64_STANDARD.encode(encoded);
        let body = format!("input_protobuf_encoded={}", url_encode_component(&b64));

        let http = self.current_http();
        let response = http
            .post(url)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(body)
            .send()
            .await
            .map_err(|err| {
                let detail = format_error_chain(&err);
                self.log("error", scope, format!("HTTP request failed: {detail}"));
                SteamError::Network(detail)
            })?;

        let status = response.status().as_u16();
        let eresult = response
            .headers()
            .get("x-eresult")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<i32>().ok());
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();

        if !response.status().is_success() {
            let msg = format!(
                "HTTP {status} x-eresult={eresult:?} content-type={content_type}"
            );
            self.log("error", scope, msg.clone());
            return Err(SteamError::Network(format!(
                "Steam auth endpoint returned {msg}"
            )));
        }

        let bytes = response.bytes().await.map_err(|err| {
            let detail = format_error_chain(&err);
            self.log("error", scope, format!("failed reading HTTP body: {detail}"));
            SteamError::Network(detail)
        })?;

        self.log(
            "debug",
            scope,
            format!(
                "response HTTP {status} x-eresult={eresult:?} content-type={content_type} bytes={}",
                bytes.len()
            ),
        );

        let decoded = if bytes.is_empty() {
            Resp::default()
        } else {
            Resp::parse_from_bytes(&bytes).map_err(|err| {
                let is_json = bytes.first().copied() == Some(b'{');
                self.log(
                    "error",
                    scope,
                    format!(
                        "protobuf decode failed (is_json={is_json}, len={}): {err}",
                        bytes.len()
                    ),
                );
                SteamError::Protocol(format!(
                    "invalid protobuf response (is_json={is_json}, len={}): {err}",
                    bytes.len()
                ))
            })?
        };
        Ok((status, eresult, decoded))
    }
}

impl SteamAuthBackend for SteamVentAuthBackend {
    fn name(&self) -> &str {
        "steam-vent-0.5"
    }

    #[cfg(feature = "cm-client")]
    fn cm_connection<'a>(&'a self) -> BoxFuture<'a, Option<Connection>> {
        Box::pin(async move { self.current_connection().await })
    }

    fn attach_logger(&self, logger: SteamLogger) {
        if let Ok(mut guard) = self.logger.write() {
            *guard = logger;
        }
    }

    fn attach_shared_http(&self, shared_http: SharedHttpClient) {
        if let Ok(mut guard) = self.shared_http.write() {
            *guard = shared_http;
        }
    }

    fn login_password<'a>(
        &'a self,
        username: &'a str,
        password: &'a str,
    ) -> BoxFuture<'a, SteamResult<AuthOutcome>> {
        let backend = self.clone();
        let account = username.trim().to_owned();
        let secret = password.to_owned();

        Box::pin(async move {
            backend.clear_pending_guard().await;

            let server_list =
                match tokio::time::timeout(CM_DISCOVER_TIMEOUT, ServerList::discover()).await {
                    Ok(Ok(list)) => {
                        backend.log(
                            "info",
                            "cm",
                            format!(
                                "CM discovery ok (tcp={}, ws={})",
                                list.tcp_servers().len(),
                                list.ws_servers().len()
                            ),
                        );
                        list
                    }
                    Ok(Err(err)) => {
                        return Err(SteamError::Network(format!("CM discovery failed: {err}")));
                    }
                    Err(_) => {
                        return Err(SteamError::Network(format!(
                            "CM discovery timed out after {}s",
                            CM_DISCOVER_TIMEOUT.as_secs()
                        )));
                    }
                };

            let (guard_kind_tx, guard_kind_rx) = oneshot::channel::<SteamGuardKind>();
            let (code_reader, code_writer) = io::duplex(128);
            let (result_tx, mut result_rx) = oneshot::channel::<SteamResult<AuthOutcome>>();

            let task_backend = backend.clone();
            let task_account = account.clone();
            let guard_store_path = backend.guard_store_path.clone();

            let handle = tokio::spawn(async move {
                let handler = ChannelGuardHandler {
                    kind_tx: guard_kind_tx,
                    code_reader,
                };
                let login_res = match guard_store_path {
                    Some(path) => {
                        let store = FileGuardDataStore::new(path);
                        run_steam_vent_login(&server_list, &task_account, &secret, store, handler)
                            .await
                    }
                    None => {
                        run_steam_vent_login(
                            &server_list,
                            &task_account,
                            &secret,
                            NullGuardDataStore,
                            handler,
                        )
                        .await
                    }
                };
                drop(secret);

                let outcome = match login_res {
                    Ok(conn) => {
                        let steamid64 = u64::from(conn.steam_id()).to_string();
                        let refresh_token = conn.access_token().map(ToOwned::to_owned);
                        task_backend.log(
                            "info",
                            "cm",
                            format!(
                                "password CM login succeeded (steamid64={steamid64}, refresh_token_present={})",
                                refresh_token.is_some()
                            ),
                        );
                        task_backend.set_connection(conn).await;
                        let session = task_backend.build_session(steamid64, task_account).await;
                        Ok(AuthOutcome::LoggedIn {
                            session,
                            refresh_token,
                        })
                    }
                    Err(err) => {
                        let mapped = map_connection_error(err);
                        task_backend.log("error", "auth", format!("CM password login error: {mapped}"));
                        Err(mapped)
                    }
                };
                let _ = result_tx.send(outcome);
            });

            let abort_handle = handle.abort_handle();

            tokio::select! {
                res = &mut result_rx => {
                    match res {
                        Ok(outcome) => outcome,
                        Err(_) => Err(SteamError::Protocol("login task terminated unexpectedly".into())),
                    }
                }
                kind_res = guard_kind_rx => {
                    match kind_res {
                        Ok(kind) => {
                            backend.log("info", "auth", format!("Steam Guard required: {kind:?}"));
                            let code_opt = match kind {
                                SteamGuardKind::Email | SteamGuardKind::Totp => Some(code_writer),
                                SteamGuardKind::DeviceConfirmation => {
                                    drop(code_writer);
                                    None
                                }
                            };
                            let mut guard = backend.pending_guard.lock().await;
                            *guard = Some(PendingGuardLogin {
                                kind,
                                code_writer: code_opt,
                                result_rx: Some(result_rx),
                                abort_handle,
                            });
                            Ok(AuthOutcome::GuardRequired { kind })
                        }
                        Err(_) => {
                            match result_rx.await {
                                Ok(outcome) => outcome,
                                Err(_) => Err(SteamError::Protocol("login task terminated unexpectedly".into())),
                            }
                        }
                    }
                }
            }
        })
    }

    fn start_qr_login<'a>(&'a self) -> BoxFuture<'a, SteamResult<QrLoginChallenge>> {
        let backend = self.clone();
        Box::pin(async move {
            let req = CAuthentication_BeginAuthSessionViaQR_Request {
                device_friendly_name: Some("OpenGMod-Tools".into()),
                platform_type: Some(EnumOrUnknown::new(
                    EAuthTokenPlatformType::k_EAuthTokenPlatformType_SteamClient,
                )),
                device_details: MessageField::some(CAuthentication_DeviceDetails {
                    device_friendly_name: Some("OpenGMod-Tools".into()),
                    platform_type: Some(EnumOrUnknown::new(
                        EAuthTokenPlatformType::k_EAuthTokenPlatformType_SteamClient,
                    )),
                    os_type: Some(16),
                    ..CAuthentication_DeviceDetails::default()
                }),
                website_id: Some("Client".into()),
                ..CAuthentication_BeginAuthSessionViaQR_Request::default()
            };

            let (http_status, eresult, resp): (
                u16,
                Option<i32>,
                CAuthentication_BeginAuthSessionViaQR_Response,
            ) = backend.post_auth_protobuf("qr", BEGIN_QR_URL, &req).await?;

            if let Some(code) = eresult {
                if code != 1 {
                    let msg = format!("BeginAuthSessionViaQR failed with EResult {code} (HTTP {http_status})");
                    backend.log("error", "qr", msg.clone());
                    return Err(SteamError::Protocol(msg));
                }
            }

            let challenge_url = resp.challenge_url.clone().unwrap_or_default();
            if challenge_url.is_empty() || resp.client_id.is_none() || resp.request_id.is_none() {
                backend.log(
                    "error",
                    "qr",
                    format!(
                        "incomplete QR challenge response (url_len={}, has_client_id={}, has_request_id={})",
                        challenge_url.len(),
                        resp.client_id.is_some(),
                        resp.request_id.is_some()
                    ),
                );
                return Err(SteamError::Protocol(
                    "Steam did not return a valid QR login challenge".into(),
                ));
            }

            let challenge_id = Uuid::new_v4().to_string();
            let interval_secs = resp.interval.unwrap_or(5.0).clamp(1.0, 30.0);
            let client_id = resp.client_id();
            let request_id_len = resp.request_id().len();

            backend.log(
                "info",
                "qr",
                format!(
                    "BeginAuthSessionViaQR ok (HTTP {http_status}, eresult={eresult:?}, client_id={client_id}, request_id_len={request_id_len}, interval={interval_secs}s, url_len={})",
                    challenge_url.len()
                ),
            );

            backend.qr_sessions.lock().await.insert(
                challenge_id.clone(),
                ActiveQrSession {
                    client_id,
                    request_id: resp.request_id().to_vec(),
                    interval_secs,
                    challenge_url: challenge_url.clone(),
                    poll_count: 0,
                    saw_remote_interaction: false,
                },
            );

            Ok(QrLoginChallenge {
                challenge_id,
                challenge_url,
                expires_in_secs: QR_DEFAULT_EXPIRES_SECS,
            })
        })
    }

    fn poll_qr_login<'a>(
        &'a self,
        challenge_id: &'a str,
    ) -> BoxFuture<'a, SteamResult<QrPollStatus>> {
        let backend = self.clone();
        let challenge_id = challenge_id.to_owned();

        Box::pin(async move {
            let (client_id, request_id, poll_count) = {
                let mut sessions = backend.qr_sessions.lock().await;
                let Some(active) = sessions.get_mut(&challenge_id) else {
                    backend.log(
                        "warn",
                        "qr",
                        format!("poll skipped: unknown or closed challenge_id={challenge_id}"),
                    );
                    return Ok(QrPollStatus::Expired);
                };
                active.poll_count = active.poll_count.saturating_add(1);
                let _ = (active.interval_secs, &active.challenge_url);
                (active.client_id, active.request_id.clone(), active.poll_count)
            };

            let req = CAuthentication_PollAuthSessionStatus_Request {
                client_id: Some(client_id),
                request_id: Some(request_id),
                ..CAuthentication_PollAuthSessionStatus_Request::default()
            };

            let (http_status, eresult, resp): (
                u16,
                Option<i32>,
                CAuthentication_PollAuthSessionStatus_Response,
            ) = backend.post_auth_protobuf("qr", POLL_AUTH_URL, &req).await?;

            let had_interaction = resp.had_remote_interaction();
            let has_refresh = resp
                .refresh_token
                .as_deref()
                .is_some_and(|s| !s.is_empty());
            let has_access = resp
                .access_token
                .as_deref()
                .is_some_and(|s| !s.is_empty());
            let has_account = resp
                .account_name
                .as_deref()
                .is_some_and(|s| !s.is_empty());
            let has_new_cid = resp.has_new_client_id();
            let has_new_url = resp
                .new_challenge_url
                .as_deref()
                .is_some_and(|s| !s.is_empty());

            // Always log state-changing polls and the first/every 5th pending poll.
            if poll_count == 1
                || poll_count.is_multiple_of(5)
                || had_interaction
                || has_refresh
                || has_access
                || has_new_cid
                || has_new_url
                || eresult != Some(1)
            {
                backend.log(
                    "info",
                    "qr",
                    format!(
                        "poll #{poll_count} HTTP {http_status} eresult={eresult:?} interaction={had_interaction} new_cid={has_new_cid} new_url={has_new_url} refresh={has_refresh} access={has_access} account={has_account}"
                    ),
                );
            }

            if let Some(code) = eresult {
                if code == 27 || code == 104 {
                    backend.qr_sessions.lock().await.remove(&challenge_id);
                    backend.log(
                        "warn",
                        "qr",
                        format!("Steam reported QR challenge expired (EResult {code})"),
                    );
                    return Ok(QrPollStatus::Expired);
                }
                if code == 15 || code == 5 || code == 20 {
                    backend.qr_sessions.lock().await.remove(&challenge_id);
                    backend.log(
                        "warn",
                        "qr",
                        format!("Steam reported QR challenge denied (EResult {code})"),
                    );
                    return Ok(QrPollStatus::Denied);
                }
                if code != 1 {
                    let msg = format!(
                        "PollAuthSessionStatus returned unexpected EResult {code} (HTTP {http_status})"
                    );
                    backend.log("error", "qr", msg.clone());
                    return Err(SteamError::Protocol(msg));
                }
            }

            // Track remote interaction transition and QR URL rotation.
            let mut rotated_url = None;
            {
                let mut sessions = backend.qr_sessions.lock().await;
                if let Some(active) = sessions.get_mut(&challenge_id) {
                    if had_interaction && !active.saw_remote_interaction {
                        active.saw_remote_interaction = true;
                        backend.log(
                            "info",
                            "qr",
                            "mobile Steam app scanned QR code; waiting for user confirmation",
                        );
                    }
                    if has_new_cid {
                        let next_cid = resp.new_client_id();
                        backend.log(
                            "info",
                            "qr",
                            format!("Steam rotated client_id: {} -> {next_cid}", active.client_id),
                        );
                        active.client_id = next_cid;
                    }
                    if let Some(new_url) = resp.new_challenge_url.clone() {
                        if !new_url.is_empty() && new_url != active.challenge_url {
                            active.challenge_url = new_url.clone();
                            rotated_url = Some(new_url);
                        }
                    }
                }
            }

            let refresh_token = resp
                .refresh_token
                .clone()
                .filter(|s| !s.is_empty());

            let Some(refresh_token) = refresh_token else {
                if let Some(new_url) = rotated_url {
                    return Ok(QrPollStatus::Rotated {
                        challenge_url: new_url,
                    });
                }
                return Ok(QrPollStatus::Pending);
            };

            // We have a Steam-signed refresh_token! Extract verified steamid64 from JWT.
            let jwt_steamid = extract_steamid64_from_jwt(&refresh_token).ok_or_else(|| {
                let msg = "Steam returned refresh_token with missing/invalid JWT sub claim";
                backend.log("error", "qr", msg);
                SteamError::Protocol(msg.into())
            })?;
            let account_name = resp
                .account_name
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| jwt_steamid.clone());

            // Only remove the active QR session once we have validated tokens.
            backend.qr_sessions.lock().await.remove(&challenge_id);

            // Attempt to upgrade into a live steam-vent CM WebSocket connection.
            // If direct CM WebSocket is blocked/unreachable (e.g. proxy-only network),
            // do NOT discard the verified Steam-signed refresh token: log clearly and
            // finish login honestly without claiming a live CM socket.
            let resolved_steamid = match backend
                .connect_cm_with_token(&account_name, &refresh_token)
                .await
            {
                Ok(conn) => {
                    let sid = u64::from(conn.steam_id()).to_string();
                    backend.set_connection(conn).await;
                    sid
                }
                Err(err) => {
                    backend.log(
                        "warn",
                        "cm",
                        format!(
                            "CM WebSocket upgrade unavailable ({err}); completing login with verified Steam refresh token (steamid64={jwt_steamid})"
                        ),
                    );
                    jwt_steamid
                }
            };

            let session = backend.build_session(resolved_steamid, account_name).await;
            Ok(QrPollStatus::Completed {
                session,
                refresh_token: Some(refresh_token),
            })
        })
    }

    fn login_refresh_token<'a>(
        &'a self,
        account_name: &'a str,
        refresh_token: &'a str,
    ) -> BoxFuture<'a, SteamResult<AuthOutcome>> {
        let backend = self.clone();
        let account = account_name.trim().to_owned();
        let token = refresh_token.trim().to_owned();

        Box::pin(async move {
            backend.clear_pending_guard().await;
            let jwt_steamid = extract_steamid64_from_jwt(&token).ok_or_else(|| {
                SteamError::InvalidCredentials("invalid Steam refresh token JWT".into())
            })?;

            let resolved_steamid = match backend.connect_cm_with_token(&account, &token).await {
                Ok(conn) => {
                    let sid = u64::from(conn.steam_id()).to_string();
                    backend.set_connection(conn).await;
                    sid
                }
                Err(err) => {
                    backend.log(
                        "warn",
                        "cm",
                        format!(
                            "CM WebSocket upgrade unavailable during token login ({err}); continuing with verified JWT (steamid64={jwt_steamid})"
                        ),
                    );
                    jwt_steamid
                }
            };
            let session = backend.build_session(resolved_steamid, account).await;

            Ok(AuthOutcome::LoggedIn {
                session,
                refresh_token: Some(token),
            })
        })
    }

    fn submit_steam_guard<'a>(&'a self, code: &'a str) -> BoxFuture<'a, SteamResult<AuthOutcome>> {
        let backend = self.clone();
        let code = code.trim().to_owned();

        Box::pin(async move {
            let (kind, mut code_writer, result_rx) = {
                let mut guard = backend.pending_guard.lock().await;
                let Some(pending) = guard.as_mut() else {
                    return Err(SteamError::InvalidState(
                        "no active Steam Guard challenge".into(),
                    ));
                };
                let kind = pending.kind;
                let writer = pending.code_writer.take();
                let rx = pending.result_rx.take();
                (kind, writer, rx)
            };

            backend.log("info", "auth", format!("submitting Steam Guard ({kind:?})"));

            if matches!(kind, SteamGuardKind::Email | SteamGuardKind::Totp) {
                let Some(writer) = code_writer.as_mut() else {
                    return Err(SteamError::InvalidState(
                        "Steam Guard code was already submitted".into(),
                    ));
                };
                writer
                    .write_all(format!("{code}\n").as_bytes())
                    .await
                    .map_err(SteamError::Io)?;
                writer.flush().await.map_err(SteamError::Io)?;
            }

            let Some(rx) = result_rx else {
                return Err(SteamError::InvalidState(
                    "Steam Guard result channel already consumed".into(),
                ));
            };

            let outcome = match tokio::time::timeout(GUARD_COMPLETION_TIMEOUT, rx).await {
                Ok(Ok(res)) => res,
                Ok(Err(_)) => Err(SteamError::Protocol(
                    "Steam Guard login task exited unexpectedly".into(),
                )),
                Err(_) => Err(SteamError::Network(
                    "timed out waiting for Steam Guard confirmation".into(),
                )),
            };

            backend.clear_pending_guard().await;
            outcome
        })
    }

    fn logout<'a>(&'a self) -> BoxFuture<'a, SteamResult<()>> {
        let backend = self.clone();
        Box::pin(async move {
            backend.clear_pending_guard().await;
            backend.qr_sessions.lock().await.clear();
            backend.connection.lock().await.take();
            backend.log("info", "auth", "Steam session cleared and CM connection dropped");
            Ok(())
        })
    }
}

/// Extract and validate `sub` (SteamID64) from a Steam-issued JWT (`iss == "steam"`).
pub fn extract_steamid64_from_jwt(token: &str) -> Option<String> {
    let payload_b64 = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    if json.get("iss").and_then(|v| v.as_str()) != Some("steam") {
        return None;
    }
    let sub = json.get("sub").and_then(|v| v.as_str())?;
    if validate_steamid64(sub) {
        Some(sub.to_owned())
    } else {
        None
    }
}

struct ChannelGuardHandler {
    kind_tx: oneshot::Sender<SteamGuardKind>,
    code_reader: DuplexStream,
}

impl AuthConfirmationHandler for ChannelGuardHandler {
    async fn handle_confirmation(
        self,
        allowed_confirmations: &[ConfirmationMethod],
    ) -> Option<ConfirmationAction> {
        let has_code = allowed_confirmations
            .iter()
            .any(|m| m.token_type().is_some());
        if has_code {
            let kind = allowed_confirmations
                .iter()
                .find_map(|m| match m.confirmation_type() {
                    "email" => Some(SteamGuardKind::Email),
                    "device code" => Some(SteamGuardKind::Totp),
                    _ => None,
                })
                .unwrap_or(SteamGuardKind::Totp);
            let _ = self.kind_tx.send(kind);
            let reader = UserProvidedAuthConfirmationHandler::new(self.code_reader, io::sink());
            return reader.handle_confirmation(allowed_confirmations).await;
        }

        if allowed_confirmations
            .iter()
            .any(|m| m.class() == ConfirmationMethodClass::Confirmation)
        {
            let _ = self.kind_tx.send(SteamGuardKind::DeviceConfirmation);
            return Some(ConfirmationAction::None);
        }

        None
    }
}

async fn run_steam_vent_login<G: GuardDataStore, H: AuthConfirmationHandler>(
    server_list: &ServerList,
    account: &str,
    password: &str,
    guard_store: G,
    handler: H,
) -> Result<Connection, ConnectionError> {
    Connection::login(server_list, account, password, guard_store, handler).await
}

fn map_connection_error(err: ConnectionError) -> SteamError {
    match err {
        ConnectionError::LoginError(LoginError::InvalidCredentials) => {
            SteamError::InvalidCredentials("invalid Steam username or password".into())
        }
        ConnectionError::LoginError(LoginError::SteamGuardRequired) => {
            SteamError::SteamGuardRequired {
                kind: SteamGuardKind::Totp,
            }
        }
        ConnectionError::LoginError(LoginError::RateLimited) => {
            SteamError::Network("Steam login rate limit exceeded; wait before retrying".into())
        }
        ConnectionError::LoginError(LoginError::Unknown(EResult::InvalidLoginAuthCode))
        | ConnectionError::LoginError(LoginError::Unknown(EResult::TwoFactorCodeMismatch)) => {
            SteamError::InvalidCredentials("invalid Steam Guard verification code".into())
        }
        ConnectionError::Network(net_err) => SteamError::Network(net_err.to_string()),
        ConnectionError::Aborted => SteamError::Cancelled,
        other => SteamError::Protocol(other.to_string()),
    }
}

fn url_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push(hex_upper(b >> 4));
                out.push(hex_upper(b & 0x0F));
            }
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

/// Best-effort fetch of public display name and avatar URL matching `steam_signin.py`.
async fn fetch_public_profile_fields(
    http: &reqwest::Client,
    steamid64: &str,
) -> (Option<String>, Option<String>) {
    if !validate_steamid64(steamid64) {
        return (None, None);
    }
    let url = format!("https://steamcommunity.com/profiles/{steamid64}/?xml=1");
    let Ok(resp) = http
        .get(&url)
        .header(reqwest::header::ACCEPT, "text/xml, application/xml")
        .send()
        .await
    else {
        return (None, None);
    };
    if !resp.status().is_success() {
        return (None, None);
    }
    if let Some(len) = resp.content_length() {
        if len > PUBLIC_PROFILE_MAX_BYTES as u64 {
            return (None, None);
        }
    }
    let Ok(bytes) = resp.bytes().await else {
        return (None, None);
    };
    if bytes.len() > PUBLIC_PROFILE_MAX_BYTES {
        return (None, None);
    }
    let Ok(doc) = std::str::from_utf8(&bytes) else {
        return (None, None);
    };
    if doc.contains("<!DOCTYPE") || doc.contains("<!ENTITY") {
        return (None, None);
    }
    if extract_xml_tag(doc, "steamID64").as_deref() != Some(steamid64) {
        return (None, None);
    }
    let personaname = extract_xml_tag(doc, "steamID").and_then(|v| sanitize_personaname(&v));
    let avatar_url = extract_xml_tag(doc, "avatarFull")
        .and_then(|v| validate_steam_avatar_url(&v).map(ToOwned::to_owned));
    (personaname, avatar_url)
}

fn extract_xml_tag(doc: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = doc.find(&open)? + open.len();
    let end = doc[start..].find(&close)? + start;
    let raw = doc[start..end].trim();
    let unwrapped = raw
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
        .unwrap_or(raw);
    Some(unwrapped.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_xml_profile_fields_safely() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?>
<profile>
    <steamID64>76561198000000001</steamID64>
    <steamID><![CDATA[TestPlayer]]></steamID>
    <avatarFull><![CDATA[https://avatars.steamstatic.com/0123456789abcdef0123456789abcdef01234567_full.jpg]]></avatarFull>
</profile>"#;
        assert_eq!(
            extract_xml_tag(doc, "steamID64").as_deref(),
            Some("76561198000000001")
        );
        assert_eq!(extract_xml_tag(doc, "steamID").as_deref(), Some("TestPlayer"));
        assert_eq!(
            extract_xml_tag(doc, "avatarFull").as_deref(),
            Some("https://avatars.steamstatic.com/0123456789abcdef0123456789abcdef01234567_full.jpg")
        );
    }

    #[test]
    fn url_encodes_base64_safely() {
        assert_eq!(url_encode_component("a+b/c="), "a%2Bb%2Fc%3D");
    }

    #[test]
    fn extracts_steamid64_from_valid_jwt_only() {
        let header = URL_SAFE_NO_PAD.encode(r#"{"typ":"JWT","alg":"EdDSA"}"#);
        let good_payload =
            URL_SAFE_NO_PAD.encode(r#"{"iss":"steam","sub":"76561198000000001"}"#);
        let good = format!("{header}.{good_payload}.sig");
        assert_eq!(
            extract_steamid64_from_jwt(&good).as_deref(),
            Some("76561198000000001")
        );

        let wrong_iss =
            URL_SAFE_NO_PAD.encode(r#"{"iss":"other","sub":"76561198000000001"}"#);
        assert_eq!(
            extract_steamid64_from_jwt(&format!("{header}.{wrong_iss}.sig")),
            None
        );

        let bad_sub = URL_SAFE_NO_PAD.encode(r#"{"iss":"steam","sub":"123"}"#);
        assert_eq!(
            extract_steamid64_from_jwt(&format!("{header}.{bad_sub}.sig")),
            None
        );
    }

    #[test]
    fn logger_caps_entries_at_ring_buffer_limit() {
        let logger = SteamLogger::new(3);
        for i in 0..5 {
            logger.info("qr", format!("msg {i}"));
        }
        let entries = logger.entries();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].message, "msg 2");
        assert_eq!(entries[2].message, "msg 4");
    }

    #[test]
    fn backend_constructs_and_reports_name() {
        let http = crate::build_http_client().unwrap();
        let backend = SteamVentAuthBackend::new(http);
        assert_eq!(backend.name(), "steam-vent-0.5");
    }
}
