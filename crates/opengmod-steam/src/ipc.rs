use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::auth::VAC_SUPPORTED;
use crate::error::{SteamError, SteamResult};
use crate::servers::ServerQueryFilter;
use crate::workshop::{WorkshopBrowseQuery, WorkshopBrowseSort};
use crate::SteamService;

const MAX_REQUEST_BYTES: usize = 64 * 1024;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const DEFAULT_ACTIVITY_WINDOW_SECS: u64 = 60;
const WORKSHOP_PAGE_SIZE: u32 = 30;
const UI_FOCUS_ALLOWED_TABS: [&str; 7] = [
    "dashboard",
    "launch",
    "steam",
    "workshop",
    "addons",
    "logs",
    "settings",
];

/// File name of the loopback IPC discovery document.
pub const IPC_DISCOVERY_FILE_NAME: &str = "ipc.json";

/// Default location of the IPC discovery file.
///
/// Windows: `%LOCALAPPDATA%\org.opengmod.tools\ipc.json`.
/// Other platforms: `$XDG_RUNTIME_DIR/org.opengmod.tools/ipc.json`, falling
/// back to `<temp_dir>/org.opengmod.tools/ipc.json`.
pub fn default_ipc_discovery_path() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
    } else {
        std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
    };
    base.join("org.opengmod.tools").join(IPC_DISCOVERY_FILE_NAME)
}

/// Discovery document written next to the running IPC server.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IpcDiscoveryFile {
    pub version: u32,
    pub pid: u32,
    pub url: String,
    pub token: String,
    pub vac_supported: bool,
}

/// UI focus request delivered through `POST /v1/ui/focus`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiFocusRequest {
    #[serde(default)]
    pub tab: Option<String>,
    #[serde(default)]
    pub workshop_id: Option<String>,
}

/// Snapshot of recent authenticated non-UI game client activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameActivitySnapshot {
    pub connected: bool,
    pub last_seen_unix_ms: Option<u64>,
    pub client_user_agent: Option<String>,
    pub request_count: u64,
}

/// Optional overrides for `start_ipc_server_with_options`.
#[derive(Clone, Default)]
pub struct IpcServerOptions {
    /// Discovery file path; `None` uses `default_ipc_discovery_path()`.
    pub discovery_file: Option<PathBuf>,
    /// Callback invoked for validated `POST /v1/ui/focus` requests.
    pub focus_callback: Option<Arc<dyn Fn(UiFocusRequest) + Send + Sync + 'static>>,
    /// Activity freshness window in seconds; `None` uses 60 seconds.
    pub activity_window_secs: Option<u64>,
}

#[derive(Debug, Default)]
struct ActivityState {
    last_seen_unix_ms: Option<u64>,
    client_user_agent: Option<String>,
    request_count: u64,
}

#[derive(Clone)]
struct RouteContext {
    service: SteamService,
    expected_token: String,
    focus_callback: Option<Arc<dyn Fn(UiFocusRequest) + Send + Sync + 'static>>,
    activity: Arc<Mutex<ActivityState>>,
}

/// Configuration for the loopback-only local HTTP/JSON IPC server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcConfig {
    pub bind_addr: SocketAddr,
}

impl Default for IpcConfig {
    fn default() -> Self {
        Self::loopback_ephemeral()
    }
}

impl IpcConfig {
    /// Bind to `127.0.0.1:0` (OS-assigned ephemeral loopback port).
    pub fn loopback_ephemeral() -> Self {
        Self {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        }
    }

    /// Create a config bound to an explicit loopback address.
    pub fn loopback(addr: SocketAddr) -> SteamResult<Self> {
        if !addr.ip().is_loopback() {
            return Err(SteamError::InvalidInput(format!(
                "IPC server must bind to a loopback address only (refusing {addr})"
            )));
        }
        Ok(Self { bind_addr: addr })
    }
}

/// Public snapshot of the IPC server state (safe for UI status display).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcStatus {
    pub running: bool,
    pub addr: Option<String>,
    pub port: Option<u16>,
    pub url: Option<String>,
    pub vac_supported: bool,
}

/// Running loopback IPC server handle with graceful shutdown support.
pub struct IpcServerHandle {
    addr: SocketAddr,
    bearer_token: String,
    shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
    discovery_file: PathBuf,
    activity: Arc<Mutex<ActivityState>>,
    activity_window_secs: u64,
}

impl IpcServerHandle {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn bearer_token(&self) -> &str {
        &self.bearer_token
    }

    pub fn status(&self) -> IpcStatus {
        IpcStatus {
            running: self.task.as_ref().is_some_and(|task| !task.is_finished()),
            addr: Some(self.addr.to_string()),
            port: Some(self.addr.port()),
            url: Some(self.url()),
            vac_supported: VAC_SUPPORTED,
        }
    }

    /// Path of the discovery document written for this server instance.
    pub fn discovery_file_path(&self) -> PathBuf {
        self.discovery_file.clone()
    }

    /// Snapshot of recent authenticated game client activity.
    pub fn activity(&self) -> GameActivitySnapshot {
        let state = lock_activity(&self.activity);
        let connected = state.last_seen_unix_ms.is_some_and(|last_seen| {
            now_unix_ms().saturating_sub(last_seen)
                <= self.activity_window_secs.saturating_mul(1000)
        });
        GameActivitySnapshot {
            connected,
            last_seen_unix_ms: state.last_seen_unix_ms,
            client_user_agent: state.client_user_agent.clone(),
            request_count: state.request_count,
        }
    }

    /// Signal graceful shutdown and wait for the accept loop to exit.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        remove_discovery_file_if_owned(&self.discovery_file, &self.bearer_token);
    }
}

impl Drop for IpcServerHandle {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        remove_discovery_file_if_owned(&self.discovery_file, &self.bearer_token);
    }
}

#[derive(Debug, Deserialize)]
struct DownloadRequest {
    workshop_id: u64,
    output_dir: String,
    #[serde(default)]
    title: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct TicketRequest {
    #[serde(default)]
    app_id: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct UiFocusBody {
    #[serde(default)]
    tab: Option<String>,
    #[serde(default)]
    workshop_id: Option<serde_json::Value>,
}

/// Start the loopback-only HTTP/JSON IPC server with a random per-launch Bearer token.
pub async fn start_ipc_server(
    service: SteamService,
    config: IpcConfig,
) -> SteamResult<IpcServerHandle> {
    start_ipc_server_with_options(service, config, IpcServerOptions::default()).await
}

/// Start the loopback-only HTTP/JSON IPC server with optional discovery file,
/// UI focus callback, and activity window overrides.
pub async fn start_ipc_server_with_options(
    service: SteamService,
    config: IpcConfig,
    options: IpcServerOptions,
) -> SteamResult<IpcServerHandle> {
    if !config.bind_addr.ip().is_loopback() {
        return Err(SteamError::InvalidInput(format!(
            "IPC server must bind to a loopback address only (refusing {})",
            config.bind_addr
        )));
    }

    let listener = TcpListener::bind(config.bind_addr).await?;
    let addr = listener.local_addr()?;
    if !addr.ip().is_loopback() {
        return Err(SteamError::InvalidInput(format!(
            "bound IPC socket is not loopback: {addr}"
        )));
    }

    let bearer_token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let discovery_file = options
        .discovery_file
        .clone()
        .unwrap_or_else(default_ipc_discovery_path);
    let discovery = IpcDiscoveryFile {
        version: 1,
        pid: std::process::id(),
        url: format!("http://{addr}"),
        token: bearer_token.clone(),
        vac_supported: VAC_SUPPORTED,
    };
    if let Err(err) = write_discovery_file(&discovery_file, &discovery) {
        service.logger().warn(
            "ipc",
            format!(
                "failed to write IPC discovery file {}: {err}",
                discovery_file.display()
            ),
        );
    }

    let activity = Arc::new(Mutex::new(ActivityState::default()));
    let activity_window_secs = options
        .activity_window_secs
        .unwrap_or(DEFAULT_ACTIVITY_WINDOW_SECS);
    let ctx = RouteContext {
        service,
        expected_token: bearer_token.clone(),
        focus_callback: options.focus_callback,
        activity: activity.clone(),
    };
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, _peer)) => {
                            let conn_ctx = ctx.clone();
                            tokio::spawn(async move {
                                let _ = handle_connection(stream, conn_ctx).await;
                            });
                        }
                        Err(_) => {
                            break;
                        }
                    }
                }
            }
        }
    });

    Ok(IpcServerHandle {
        addr,
        bearer_token,
        shutdown_tx,
        task: Some(task),
        discovery_file,
        activity,
        activity_window_secs,
    })
}

async fn handle_connection(mut stream: TcpStream, ctx: RouteContext) -> std::io::Result<()> {
    let parsed = match read_http_request(&mut stream).await {
        Ok(req) => req,
        Err((status, msg)) => {
            let body = serde_json::json!({ "ok": false, "error": { "code": "bad_request", "message": msg } });
            return write_json_response(&mut stream, status, &body).await;
        }
    };

    // Binary preview image endpoint (Bearer-auth protected, no Steam login required).
    if parsed.path.starts_with("/v1/workshop/preview/") {
        if !check_bearer_auth(&parsed.headers, &ctx.expected_token) {
            let body = serde_json::json!({
                "ok": false,
                "error": { "code": "unauthorized", "message": "missing or invalid Bearer token" }
            });
            return write_json_response(&mut stream, 401, &body).await;
        }
        let user_agent = parsed.headers.get("user-agent").cloned();
        record_activity(&ctx.activity, user_agent);
        if parsed.method != "GET" {
            let (status, payload) = method_not_allowed("use GET /v1/workshop/preview/{id}");
            return write_json_response(&mut stream, status, &payload).await;
        }
        let id_str = &parsed.path["/v1/workshop/preview/".len()..];
        let Ok(id) = id_str.parse::<u64>().map(|v| v) else {
            let (status, payload) = error_response(SteamError::InvalidInput(format!(
                "invalid workshop id: {id_str}"
            )));
            return write_json_response(&mut stream, status, &payload).await;
        };
        return match ctx.service.get_workshop_preview(id).await {
            Ok(img) => {
                write_binary_response(&mut stream, 200, &img.content_type, &img.bytes).await
            }
            Err(err) => {
                let (status, payload) = error_response(err);
                write_json_response(&mut stream, status, &payload).await
            }
        };
    }

    let (status, payload) = route_request(&ctx, parsed).await;
    write_json_response(&mut stream, status, &payload).await
}

struct HttpRequest {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn read_http_request(stream: &mut TcpStream) -> Result<HttpRequest, (u16, &'static str)> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let header_end = loop {
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|_| (400, "failed to read request"))?;
        if n == 0 {
            return Err((400, "empty request"));
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return Err((431, "request headers too large"));
        }
    };

    let header_bytes = &buf[..header_end];
    let header_str = std::str::from_utf8(header_bytes).map_err(|_| (400, "invalid header UTF-8"))?;
    let mut lines = header_str.split("\r\n");
    let request_line = lines.next().ok_or((400, "missing request line"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or((400, "missing method"))?.to_owned();
    let target = parts.next().ok_or((400, "missing path"))?;
    let _version = parts.next().ok_or((400, "missing HTTP version"))?;

    let (raw_path, raw_query) = match target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (target, None),
    };
    let path = raw_path.to_owned();
    let query = raw_query.map(parse_query).unwrap_or_default();

    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    let content_length = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    if content_length > MAX_REQUEST_BYTES {
        return Err((413, "request body too large"));
    }

    let body_start = header_end + 4;
    let mut body = Vec::with_capacity(content_length);
    if buf.len() > body_start {
        body.extend_from_slice(&buf[body_start..]);
    }
    while body.len() < content_length {
        let to_read = (content_length - body.len()).min(chunk.len());
        let n = stream
            .read(&mut chunk[..to_read])
            .await
            .map_err(|_| (400, "failed to read request body"))?;
        if n == 0 {
            return Err((400, "truncated request body"));
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_length);

    Ok(HttpRequest {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(percent_decode(k), percent_decode(v));
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(10 + b - b'a'),
        b'A'..=b'F' => Some(10 + b - b'A'),
        _ => None,
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn check_bearer_auth(headers: &HashMap<String, String>, expected: &str) -> bool {
    let Some(header) = headers.get("authorization") else {
        return false;
    };
    let Some(token) = header.strip_prefix("Bearer ").or_else(|| header.strip_prefix("bearer ")) else {
        return false;
    };
    constant_time_eq(token.trim().as_bytes(), expected.as_bytes())
}

fn error_response(err: SteamError) -> (u16, serde_json::Value) {
    let status = match err {
        SteamError::LoginRequired => 403,
        SteamError::InvalidCredentials(_) => 401,
        SteamError::SteamGuardRequired { .. } => 401,
        SteamError::InvalidInput(_) | SteamError::InvalidState(_) => 400,
        SteamError::NotFound(_) => 404,
        SteamError::Unsupported(_) | SteamError::NotImplemented(_) => 501,
        SteamError::Denied(_) => 403,
        SteamError::CmUnavailable(_) => 503,
        SteamError::Network(_) | SteamError::Protocol(_) => 502,
        SteamError::Io(_) | SteamError::Serialization(_) | SteamError::Storage(_) => 500,
        SteamError::Cancelled => 409,
    };
    (
        status,
        serde_json::json!({
            "ok": false,
            "error": {
                "code": err.code(),
                "message": err.to_string(),
            }
        }),
    )
}

fn ok_json<T: Serialize>(data: &T) -> (u16, serde_json::Value) {
    (
        200,
        serde_json::json!({
            "ok": true,
            "data": data,
        }),
    )
}

async fn route_request(ctx: &RouteContext, req: HttpRequest) -> (u16, serde_json::Value) {
    let service = &ctx.service;
    // Public unauthenticated health probe.
    if req.path == "/v1/health" {
        if req.method != "GET" {
            return (
                405,
                serde_json::json!({
                    "ok": false,
                    "error": { "code": "method_not_allowed", "message": "use GET /v1/health" }
                }),
            );
        }
        return (
            200,
            serde_json::json!({
                "ok": true,
                "version": env!("CARGO_PKG_VERSION"),
                "logged_in": service.is_logged_in(),
                "vac_supported": VAC_SUPPORTED,
            }),
        );
    }

    // All remaining endpoints require the per-launch Bearer token.
    if !check_bearer_auth(&req.headers, &ctx.expected_token) {
        return (
            401,
            serde_json::json!({
                "ok": false,
                "error": { "code": "unauthorized", "message": "missing or invalid Bearer token" }
            }),
        );
    }

    if req.path != "/v1/health" {
        let user_agent = req.headers.get("user-agent").cloned();
        record_activity(&ctx.activity, user_agent);
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/v1/status") => ok_json(&service.status()),
        ("POST", "/v1/ui/focus") => handle_ui_focus(&req, ctx.focus_callback.as_ref()),
        (_, "/v1/ui/focus") => method_not_allowed("use POST /v1/ui/focus"),
        ("GET", "/v1/workshop/list") => handle_workshop_list(service, &req).await,
        (_, "/v1/workshop/list") => method_not_allowed("use GET /v1/workshop/list"),
        ("GET", "/v1/profile") => match service.get_profile() {
            Ok(session) => ok_json(&session),
            Err(err) => error_response(err),
        },
        ("GET", path) if path.starts_with("/v1/workshop/info/") => {
            let id_str = &path["/v1/workshop/info/".len()..];
            let Ok(id) = id_str.parse::<u64>() else {
                return error_response(SteamError::InvalidInput(format!(
                    "invalid workshop id: {id_str}"
                )));
            };
            match service.get_workshop_info(id).await {
                Ok(item) => ok_json(&item),
                Err(err) => error_response(err),
            }
        }
        ("POST", "/v1/workshop/download") => {
            let parsed: DownloadRequest = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(err) => {
                    return error_response(SteamError::InvalidInput(format!(
                        "invalid JSON body: {err}"
                    )));
                }
            };
            match service.enqueue_download(
                parsed.workshop_id,
                parsed.title,
                PathBuf::from(parsed.output_dir),
            ) {
                Ok(task) => ok_json(&task),
                Err(err) => error_response(err),
            }
        }
        ("GET", "/v1/workshop/tasks") => ok_json(&service.list_downloads()),
        ("GET", "/v1/servers") => {
            let filter = ServerQueryFilter {
                app_id: req.query.get("app_id").and_then(|v| v.parse().ok()),
                map: req.query.get("map").cloned(),
                gamemode: req.query.get("gamemode").cloned(),
                search: req.query.get("search").cloned(),
                max_players: req.query.get("max_players").and_then(|v| v.parse().ok()),
                not_empty: req
                    .query
                    .get("not_empty")
                    .map(|v| v == "true" || v == "1")
                    .unwrap_or(false),
                not_full: req
                    .query
                    .get("not_full")
                    .map(|v| v == "true" || v == "1")
                    .unwrap_or(false),
                secure_only: req
                    .query
                    .get("secure_only")
                    .and_then(|v| v.parse::<bool>().ok()),
                limit: req.query.get("limit").and_then(|v| v.parse().ok()),
            };
            match service.query_servers(&filter).await {
                Ok(servers) => ok_json(&servers),
                Err(err) => error_response(err),
            }
        }
        ("POST", "/v1/auth/ticket") => {
            let parsed: TicketRequest = if req.body.is_empty() {
                TicketRequest::default()
            } else {
                match serde_json::from_slice(&req.body) {
                    Ok(v) => v,
                    Err(err) => {
                        return error_response(SteamError::InvalidInput(format!(
                            "invalid JSON body: {err}"
                        )));
                    }
                }
            };
            match service.request_auth_ticket(parsed.app_id).await {
                Ok(ticket) => ok_json(&ticket),
                Err(err) => error_response(err),
            }
        }
        _ => (
            404,
            serde_json::json!({
                "ok": false,
                "error": { "code": "not_found", "message": "unknown IPC route" }
            }),
        ),
    }
}

fn method_not_allowed(message: &str) -> (u16, serde_json::Value) {
    (
        405,
        serde_json::json!({
            "ok": false,
            "error": { "code": "method_not_allowed", "message": message }
        }),
    )
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn lock_activity(activity: &Arc<Mutex<ActivityState>>) -> std::sync::MutexGuard<'_, ActivityState> {
    activity
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn record_activity(activity: &Arc<Mutex<ActivityState>>, user_agent: Option<String>) {
    let mut state = lock_activity(activity);
    state.last_seen_unix_ms = Some(now_unix_ms());
    state.client_user_agent = user_agent;
    state.request_count = state.request_count.saturating_add(1);
}

fn write_discovery_file(path: &Path, discovery: &IpcDiscoveryFile) -> SteamResult<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let bytes = serde_json::to_vec_pretty(discovery)
        .map_err(|err| SteamError::Serialization(err.to_string()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(IPC_DISCOVERY_FILE_NAME);
    let tmp_path = path.with_file_name(format!(
        "{file_name}.{}.{}.tmp",
        std::process::id(),
        Uuid::new_v4().simple()
    ));
    std::fs::write(&tmp_path, &bytes)?;
    if std::fs::rename(&tmp_path, path).is_err() {
        let _ = std::fs::remove_file(path);
        if let Err(err) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(SteamError::Io(err));
        }
    }
    Ok(())
}

fn remove_discovery_file_if_owned(path: &Path, token: &str) {
    let Ok(contents) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&contents) else {
        return;
    };
    let token_matches = value
        .get("token")
        .and_then(|v| v.as_str())
        .is_some_and(|stored| constant_time_eq(stored.as_bytes(), token.as_bytes()));
    let pid_matches = value
        .get("pid")
        .and_then(|v| v.as_u64())
        .is_some_and(|pid| pid == std::process::id() as u64);
    if token_matches && pid_matches {
        let _ = std::fs::remove_file(path);
    }
}

fn handle_ui_focus(
    req: &HttpRequest,
    focus_callback: Option<&Arc<dyn Fn(UiFocusRequest) + Send + Sync + 'static>>,
) -> (u16, serde_json::Value) {
    let body = if req.body.iter().all(|b| b.is_ascii_whitespace()) {
        UiFocusBody {
            tab: None,
            workshop_id: None,
        }
    } else {
        match serde_json::from_slice::<UiFocusBody>(&req.body) {
            Ok(v) => v,
            Err(err) => {
                return error_response(SteamError::InvalidInput(format!(
                    "invalid JSON body: {err}"
                )));
            }
        }
    };

    let tab = match body.tab {
        None => None,
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                let normalized = trimmed.to_ascii_lowercase();
                if !UI_FOCUS_ALLOWED_TABS.contains(&normalized.as_str()) {
                    return error_response(SteamError::InvalidInput(format!(
                        "invalid focus tab: {trimmed}"
                    )));
                }
                Some(normalized)
            }
        }
    };

    let workshop_id = match body.workshop_id {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else if !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                return error_response(SteamError::InvalidInput(
                    "workshop_id must be a positive integer".into(),
                ));
            } else {
                match trimmed.parse::<u64>() {
                    Ok(id) if id > 0 => Some(id.to_string()),
                    _ => {
                        return error_response(SteamError::InvalidInput(
                            "workshop_id must be a positive integer".into(),
                        ));
                    }
                }
            }
        }
        Some(serde_json::Value::Number(num)) => match num.as_u64() {
            Some(id) if id > 0 => Some(id.to_string()),
            _ => {
                return error_response(SteamError::InvalidInput(
                    "workshop_id must be a positive integer".into(),
                ));
            }
        },
        Some(_) => {
            return error_response(SteamError::InvalidInput(
                "workshop_id must be a positive integer".into(),
            ));
        }
    };

    let request = UiFocusRequest {
        tab: tab.clone(),
        workshop_id: workshop_id.clone(),
    };
    let delivered = match focus_callback {
        Some(callback) => {
            let func: &(dyn Fn(UiFocusRequest) + Send + Sync) = &**callback;
            func(request);
            true
        }
        None => false,
    };

    ok_json(&serde_json::json!({
        "delivered": delivered,
        "tab": tab,
        "workshop_id": workshop_id,
    }))
}

fn normalize_workshop_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") || trimmed == "全部" {
        return None;
    }
    let mapped = match trimmed.to_ascii_lowercase().as_str() {
        "addon" => "Addon",
        "dupe" => "Dupe",
        "save" => "Save",
        "weapon" => "Weapon",
        "vehicle" => "Vehicle",
        "npc" => "NPC",
        "entity" => "Entity",
        "tool" => "Tool",
        "effects" => "Effects",
        "model" => "Model",
        "map" => "Map",
        "gamemode" => "Gamemode",
        "servercontent" => "ServerContent",
        _ => return Some(trimmed.to_owned()),
    };
    Some(mapped.to_owned())
}

async fn handle_workshop_list(
    service: &SteamService,
    req: &HttpRequest,
) -> (u16, serde_json::Value) {
    let sort_raw = req
        .query
        .get("type")
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "trending".to_owned());
    let (sort, type_name) = match sort_raw.as_str() {
        "trending" | "trend" => (WorkshopBrowseSort::Trend, "trending"),
        "popular" | "mostpopular" => (WorkshopBrowseSort::MostPopular, "popular"),
        "latest" | "mostrecent" | "new" => (WorkshopBrowseSort::MostRecent, "latest"),
        "favorite" | "favourite" => (WorkshopBrowseSort::TopRated, "favorite"),
        "followed" => (WorkshopBrowseSort::MostSubscribed, "followed"),
        other => {
            return error_response(SteamError::InvalidInput(format!(
                "unsupported workshop list type: {other}"
            )));
        }
    };

    let mut tags = Vec::new();
    let mut seen_tags = HashSet::new();
    for source in [req.query.get("tags"), req.query.get("tag")]
        .into_iter()
        .flatten()
    {
        for raw in source.split(',') {
            let Some(tag) = normalize_workshop_tag(raw) else {
                continue;
            };
            if seen_tags.insert(tag.to_lowercase()) {
                tags.push(tag);
            }
        }
    }

    let search_text = req
        .query
        .get("search")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);

    let page = if let Some(page_raw) = req.query.get("page") {
        match page_raw.trim().parse::<u32>() {
            Ok(page) if page >= 1 => page,
            _ => {
                return error_response(SteamError::InvalidInput(
                    "page must be a positive integer".into(),
                ));
            }
        }
    } else if let Some(offset_raw) = req.query.get("offset") {
        let offset = match offset_raw.trim().parse::<u64>() {
            Ok(offset) => offset,
            Err(_) => {
                return error_response(SteamError::InvalidInput(
                    "offset must be a non-negative integer".into(),
                ));
            }
        };
        let computed = offset / u64::from(WORKSHOP_PAGE_SIZE) + 1;
        match u32::try_from(computed) {
            Ok(page) => page,
            Err(_) => {
                return error_response(SteamError::InvalidInput("offset is too large".into()));
            }
        }
    } else {
        1
    };

    let days = if let Some(days_raw) = req.query.get("days") {
        match days_raw.trim().parse::<u32>() {
            Ok(days) if days > 0 => days,
            _ => {
                return error_response(SteamError::InvalidInput(
                    "days must be a positive integer".into(),
                ));
            }
        }
    } else {
        7
    };

    let query = WorkshopBrowseQuery {
        search_text,
        sort,
        tag: None,
        tags: tags.clone(),
        page,
        days: Some(days),
    };

    match service.browse_workshop(&query).await {
        Ok(result) => {
            let total_results = result.total_items.unwrap_or(result.items.len() as u32);
            let num_results = result.items.len();
            let body = serde_json::json!({
                "totalresults": total_results,
                "numresults": num_results,
                "results": &result.items,
                "items": &result.items,
                "source_url": &result.source_url,
                "page": result.page,
                "total_pages": result.total_pages,
                "type": type_name,
                "tags": &tags,
            });
            ok_json(&body)
        }
        Err(err) => error_response(err),
    }
}

async fn write_binary_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let reason = if status == 200 { "OK" } else { "Error" };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: private, max-age=600\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

async fn write_json_response(
    stream: &mut TcpStream,
    status: u16,
    value: &serde_json::Value,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        _ => "Internal Server Error",
    };
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(&body).await?;
    stream.flush().await
}
