//! Hot-swappable HTTP/HTTPS proxy configuration and connectivity diagnostics.
//!
//! Cross-platform pure Rust: zero Windows-only hard dependencies and zero
//! extra crates. Supports `system`, `custom` (`http://` / `https://`), and
//! `direct` modes. Proxy credentials are always redacted before display or logging.

use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::{SteamError, SteamResult};
use crate::log::SteamLogger;

/// Dynamic provider returning the current OS system proxy URL, if enabled.
pub type ProxyProvider = Arc<dyn Fn() -> Option<String> + Send + Sync>;

const SYSTEM_PROXY_REFRESH_COOLDOWN: Duration = Duration::from_secs(1);

/// Format an error together with its full `source()` cause chain.
///
/// Useful for turning opaque `reqwest` messages (`error sending request for url (...)`)
/// into actionable diagnostics (`connect timed out`, `connection refused`, etc.).
pub fn format_error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(e) = current {
        let msg = e.to_string();
        if !msg.is_empty() && parts.last().is_none_or(|prev| prev != &msg) {
            parts.push(msg);
        }
        current = e.source();
    }
    if parts.is_empty() {
        "unknown error".to_owned()
    } else {
        parts.join(": ")
    }
}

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

struct SharedHttpState {
    client: reqwest::Client,
    config: ProxyConfig,
    effective_proxy: Option<String>,
    applied_system_proxy: Option<String>,
    system_proxy_provider: Option<ProxyProvider>,
    last_refresh_check: Option<Instant>,
    logger: Option<SteamLogger>,
}

/// Thread-safe hot-swappable holder for the active `reqwest::Client` and its
/// redacted effective proxy description.
///
/// When `ProxyMode::System` is active and a `ProxyProvider` is attached,
/// calling `get()` or `effective_proxy()` automatically detects OS proxy
/// toggles (throttled to at most once per second) and swaps the client.
#[derive(Clone)]
pub struct SharedHttpClient {
    inner: Arc<RwLock<SharedHttpState>>,
}

impl SharedHttpClient {
    pub fn new(client: reqwest::Client, effective_proxy: Option<String>) -> Self {
        Self {
            inner: Arc::new(RwLock::new(SharedHttpState {
                client,
                config: ProxyConfig::default(),
                effective_proxy: effective_proxy.clone(),
                applied_system_proxy: effective_proxy,
                system_proxy_provider: None,
                last_refresh_check: None,
                logger: None,
            })),
        }
    }

    /// Attach a redacted logger for recording dynamic system-proxy changes.
    pub fn attach_logger(&self, logger: SteamLogger) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.logger = Some(logger);
    }

    /// Register a dynamic OS system-proxy provider consulted in `ProxyMode::System`.
    pub fn set_system_proxy_provider(&self, provider: ProxyProvider) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.system_proxy_provider = Some(provider);
        guard.last_refresh_check = None;
    }

    /// Force an immediate system-proxy check when in `ProxyMode::System`.
    pub fn refresh_system_proxy_now(&self) {
        {
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.last_refresh_check = None;
        }
        self.refresh_if_system();
    }

    fn refresh_if_system(&self) {
        let (provider, prev_raw, prev_effective, logger) = {
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.config.mode != ProxyMode::System {
                return;
            }
            let Some(provider) = guard.system_proxy_provider.clone() else {
                return;
            };
            let now = Instant::now();
            if guard
                .last_refresh_check
                .is_some_and(|last| now.duration_since(last) < SYSTEM_PROXY_REFRESH_COOLDOWN)
            {
                return;
            }
            guard.last_refresh_check = Some(now);
            (
                provider,
                guard.applied_system_proxy.clone(),
                guard.effective_proxy.clone(),
                guard.logger.clone(),
            )
        };

        // Call OS provider outside any lock to avoid deadlocks or contention.
        let next_raw = provider()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if next_raw == prev_raw {
            return;
        }

        let cfg = ProxyConfig {
            mode: ProxyMode::System,
            url: None,
        };
        let new_client = match build_http_client_with_proxy(&cfg, next_raw.as_deref()) {
            Ok(c) => c,
            Err(err) => {
                if let Some(log) = logger {
                    log.warn(
                        "proxy",
                        format!("failed to apply detected system proxy change: {err}"),
                    );
                }
                return;
            }
        };
        let new_effective = resolve_effective_proxy_label(&cfg, next_raw.as_deref())
            .ok()
            .flatten();

        let swapped = {
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.config.mode == ProxyMode::System {
                guard.client = new_client;
                guard.effective_proxy = new_effective.clone();
                guard.applied_system_proxy = next_raw;
                true
            } else {
                false
            }
        };

        if swapped {
            if let Some(log) = logger {
                log.info(
                    "proxy",
                    format!(
                        "system proxy changed ({} -> {})",
                        prev_effective.as_deref().unwrap_or("direct"),
                        new_effective.as_deref().unwrap_or("direct")
                    ),
                );
            }
        }
    }

    pub fn set_config(
        &self,
        config: &ProxyConfig,
        system_proxy: Option<&str>,
    ) -> SteamResult<Option<String>> {
        let client = build_http_client_with_proxy(config, system_proxy)?;
        let effective = resolve_effective_proxy_label(config, system_proxy)?;
        let applied_sys = if config.mode == ProxyMode::System {
            system_proxy
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        } else {
            None
        };
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.client = client;
        guard.config = config.clone();
        guard.effective_proxy = effective.clone();
        guard.applied_system_proxy = applied_sys;
        guard.last_refresh_check = Some(Instant::now());
        Ok(effective)
    }

    pub fn get(&self) -> reqwest::Client {
        self.refresh_if_system();
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .client
            .clone()
    }

    pub fn effective_proxy(&self) -> Option<String> {
        self.refresh_if_system();
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .effective_proxy
            .clone()
    }

    pub fn replace(&self, client: reqwest::Client, effective_proxy: Option<String>) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.client = client;
        guard.effective_proxy = effective_proxy;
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
        .map_err(|err| SteamError::Network(format_error_chain(&err)))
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
            error: Some(format_error_chain(&err)),
        },
    }
}
