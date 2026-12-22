use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::auth::VAC_SUPPORTED;
use crate::error::{SteamError, SteamResult};
use crate::servers::ServerQueryFilter;
use crate::SteamService;

const MAX_REQUEST_BYTES: usize = 64 * 1024;
const MAX_HEADER_BYTES: usize = 16 * 1024;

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
    task: JoinHandle<()>,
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
            running: !self.task.is_finished(),
            addr: Some(self.addr.to_string()),
            port: Some(self.addr.port()),
            url: Some(self.url()),
            vac_supported: VAC_SUPPORTED,
        }
    }

    /// Signal graceful shutdown and wait for the accept loop to exit.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.task.await;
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

/// Start the loopback-only HTTP/JSON IPC server with a random per-launch Bearer token.
pub async fn start_ipc_server(
    service: SteamService,
    config: IpcConfig,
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
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let token_clone = bearer_token.clone();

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
                            let svc = service.clone();
                            let tok = token_clone.clone();
                            tokio::spawn(async move {
                                let _ = handle_connection(stream, svc, tok).await;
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
        task,
    })
}

async fn handle_connection(
    mut stream: TcpStream,
    service: SteamService,
    expected_token: String,
) -> std::io::Result<()> {
    let parsed = match read_http_request(&mut stream).await {
        Ok(req) => req,
        Err((status, msg)) => {
            let body = serde_json::json!({ "ok": false, "error": { "code": "bad_request", "message": msg } });
            return write_json_response(&mut stream, status, &body).await;
        }
    };

    let (status, payload) = route_request(&service, &expected_token, parsed).await;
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

async fn route_request(
    service: &SteamService,
    expected_token: &str,
    req: HttpRequest,
) -> (u16, serde_json::Value) {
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
    if !check_bearer_auth(&req.headers, expected_token) {
        return (
            401,
            serde_json::json!({
                "ok": false,
                "error": { "code": "unauthorized", "message": "missing or invalid Bearer token" }
            }),
        );
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/v1/status") => ok_json(&service.status()),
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
