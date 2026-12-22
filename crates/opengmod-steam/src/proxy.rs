//! Hot-swappable HTTP/HTTPS proxy configuration and connectivity diagnostics.
//!
//! Cross-platform pure Rust: zero Windows-only hard dependencies and zero
//! extra crates. Supports `system`, `custom` (`http://` / `https://`), and
//! `direct` modes. Proxy credentials are always redacted before display or logging.

use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::{SteamError, SteamResult};

/// Default Steam Workshop URL used for connectivity testing.
pub const DEFAULT_CONNECTIVITY_TEST_URL: &str =
    "https://steamcommunity.com/workshop/browse/?appid=4000&browsesort=trend&section=readytouseitems&p=1";

/// Proxy selection mode for outgoing Steam HTTP requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    #[default]
    System,
    Custom,
    Direct,
}

impl ProxyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Custom => "custom",
            Self::Direct => "direct",
        }
    }
}

/// Proxy configuration passed to `SteamService::set_proxy_config`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyConfig {
    #[serde(default)]
    pub mode: ProxyMode,
    #[serde(default)]
    pub url: Option<String>,
}

/// Result returned by `SteamService::test_connectivity`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyTestResult {
    pub ok: bool,
    pub status: Option<u16>,
    pub latency_ms: u64,
    pub effective_proxy: Option<String>,
    pub error: Option<String>,
}

/// Thread-safe hot-swappable holder for the active `reqwest::Client` and its
/// redacted effective proxy description.
#[derive(Clone)]
pub struct SharedHttpClient {
    inner: Arc<RwLock<(reqwest::Client, Option<String>)>>,
}

impl SharedHttpClient {
    pub fn new(client: reqwest::Client, effective_proxy: Option<String>) -> Self {
        Self {
            inner: Arc::new(RwLock::new((client, effective_proxy))),
        }
    }

    pub fn get(&self) -> reqwest::Client {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .0
            .clone()
    }

    pub fn effective_proxy(&self) -> Option<String> {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .1
            .clone()
    }

    pub fn replace(&self, client: reqwest::Client, effective_proxy: Option<String>) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = (client, effective_proxy);
    }
}

/// Normalize and validate a user-supplied proxy URL.
///
/// Accepts bare `host:port` (normalized to `http://host:port`), `http://`, and
/// `https://`. Rejects SOCKS schemes explicitly because `reqwest` is built
/// without the `socks` feature to stay lean and cross-platform.
pub fn normalize_proxy_url(raw: &str) -> SteamResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SteamError::InvalidInput(
            "proxy URL must not be empty".into(),
        ));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(SteamError::InvalidInput(
            "proxy URL must not contain whitespace".into(),
        ));
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("socks5://")
        || lower.starts_with("socks5h://")
        || lower.starts_with("socks4://")
        || lower.starts_with("socks4a://")
        || lower.starts_with("socks://")
    {
        return Err(SteamError::Unsupported(
            "SOCKS proxies are not supported in this build; please use an http:// or https:// proxy (e.g. http://127.0.0.1:7897)".into(),
        ));
    }

    let candidate = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("http://{trimmed}")
    };

    let (scheme, rest) = candidate
        .split_once("://")
        .ok_or_else(|| SteamError::InvalidInput("invalid proxy URL format".into()))?;
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "http" && scheme_lower != "https" {
        return Err(SteamError::Unsupported(format!(
            "unsupported proxy scheme '{scheme}'; only http:// and https:// are supported"
        )));
    }

    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err(SteamError::InvalidInput(
            "proxy URL is missing host".into(),
        ));
    }

    let host_port = authority
        .rsplit_once('@')
        .map(|(_, hp)| hp)
        .unwrap_or(authority);
    validate_host_port(host_port)?;

    // Preserve canonical lowercase scheme and strip redundant trailing slash.
    let without_trailing = candidate.trim_end_matches('/');
    let (_, after_scheme) = without_trailing
        .split_once("://")
        .ok_or_else(|| SteamError::InvalidInput("invalid proxy URL format".into()))?;
    Ok(format!("{scheme_lower}://{after_scheme}"))
}

fn validate_host_port(host_port: &str) -> SteamResult<()> {
    if host_port.is_empty() {
        return Err(SteamError::InvalidInput(
            "proxy URL is missing host".into(),
        ));
    }
    let (host, port_opt) = if host_port.starts_with('[') {
        let Some(end) = host_port.find(']') else {
            return Err(SteamError::InvalidInput(
                "invalid IPv6 literal in proxy URL".into(),
            ));
        };
        let host = &host_port[1..end];
        let tail = &host_port[end + 1..];
        if tail.is_empty() {
            (host, None)
        } else if let Some(port_str) = tail.strip_prefix(':') {
            (host, Some(port_str))
        } else {
            return Err(SteamError::InvalidInput(
                "invalid IPv6 host:port in proxy URL".into(),
            ));
        }
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        if h.contains(':') {
            return Err(SteamError::InvalidInput(
                "IPv6 proxy hosts must be enclosed in brackets".into(),
            ));
        }
        (h, Some(p))
    } else {
        (host_port, None)
    };

    if host.is_empty() {
        return Err(SteamError::InvalidInput(
            "proxy URL is missing host".into(),
        ));
    }
    if let Some(port_str) = port_opt {
        let port = port_str.parse::<u16>().map_err(|_| {
            SteamError::InvalidInput(format!("invalid proxy port: {port_str}"))
        })?;
        if port == 0 {
            return Err(SteamError::InvalidInput(
                "proxy port must be between 1 and 65535".into(),
            ));
        }
    }
    Ok(())
}

/// Remove any embedded `user:pass@` credentials from a proxy URL before display or logging.
pub fn redact_proxy_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let (authority, path_tail) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let clean_authority = authority
        .rsplit_once('@')
        .map(|(_, host_port)| host_port)
        .unwrap_or(authority);
    format!("{scheme}://{clean_authority}{path_tail}")
}

fn read_env_proxy() -> Option<String> {
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// Resolve the redacted effective proxy URL label for logging and UI display.
pub fn resolve_effective_proxy_label(
    config: &ProxyConfig,
    system_proxy: Option<&str>,
) -> SteamResult<Option<String>> {
    match config.mode {
        ProxyMode::Direct => Ok(None),
        ProxyMode::Custom => {
            let raw = config.url.as_deref().unwrap_or("");
            let normalized = normalize_proxy_url(raw)?;
            Ok(Some(redact_proxy_url(&normalized)))
        }
        ProxyMode::System => {
            let candidate = system_proxy
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or_else(read_env_proxy);
            match candidate {
                Some(raw) => match normalize_proxy_url(&raw) {
                    Ok(norm) => Ok(Some(redact_proxy_url(&norm))),
                    Err(_) => Ok(Some(redact_proxy_url(&raw))),
                },
                None => Ok(None),
            }
        }
    }
}

/// Build an Android-friendly rustls `reqwest::Client` configured according to `ProxyConfig`.
pub fn build_http_client_with_proxy(
    config: &ProxyConfig,
    system_proxy: Option<&str>,
) -> SteamResult<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(45))
        .user_agent(concat!("OpenGMod-Steam/", env!("CARGO_PKG_VERSION")));

    match config.mode {
        ProxyMode::Direct => {
            builder = builder.no_proxy();
        }
        ProxyMode::Custom => {
            let raw = config.url.as_deref().unwrap_or("");
            let normalized = normalize_proxy_url(raw)?;
            let proxy = reqwest::Proxy::all(&normalized)
                .map_err(|err| SteamError::InvalidInput(format!("invalid proxy URL: {err}")))?;
            builder = builder.proxy(proxy);
        }
        ProxyMode::System => {
            if let Some(raw) = system_proxy.map(str::trim).filter(|s| !s.is_empty()) {
                let normalized = normalize_proxy_url(raw)?;
                let proxy = reqwest::Proxy::all(&normalized).map_err(|err| {
                    SteamError::InvalidInput(format!("invalid system proxy URL: {err}"))
                })?;
                builder = builder.proxy(proxy);
            }
            // If no explicit system_proxy string is provided, reqwest honors standard env vars.
        }
    }

    builder
        .build()
        .map_err(|err| SteamError::Network(err.to_string()))
}

/// Execute a short connectivity probe using the provided client.
pub async fn probe_connectivity(
    client: &reqwest::Client,
    url: &str,
    effective_proxy: Option<String>,
) -> ProxyTestResult {
    let target = if url.trim().is_empty() {
        DEFAULT_CONNECTIVITY_TEST_URL
    } else {
        url.trim()
    };
    let start = Instant::now();
    let result = client
        .get(target)
        .timeout(Duration::from_secs(10))
        .header(reqwest::header::ACCEPT, "text/html,application/xhtml+xml")
        .send()
        .await;
    let latency_ms = start.elapsed().as_millis() as u64;

    match result {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let ok = resp.status().is_success() || resp.status().is_redirection();
            let error = if ok {
                None
            } else {
                Some(format!("HTTP {status}"))
            };
            // Drop body immediately without downloading the full page.
            drop(resp);
            ProxyTestResult {
                ok,
                status: Some(status),
                latency_ms,
                effective_proxy,
                error,
            }
        }
        Err(err) => ProxyTestResult {
            ok: false,
            status: None,
            latency_ms,
            effective_proxy,
            error: Some(err.to_string()),
        },
    }
}
