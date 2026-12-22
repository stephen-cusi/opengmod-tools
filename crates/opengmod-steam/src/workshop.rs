use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, watch};
use uuid::Uuid;

use crate::auth::{AuthGate, BoxFuture, GARRYSMOD_APP_ID};
use crate::error::{SteamError, SteamResult};
use crate::log::SteamLogger;
use crate::proxy::{format_error_chain, SharedHttpClient};

const PUBLISHED_FILE_DETAILS_URL: &str =
    "https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/";
const COLLECTION_DETAILS_URL: &str =
    "https://api.steampowered.com/ISteamRemoteStorage/GetCollectionDetails/v1/";
const WORKSHOP_BROWSE_BASE_URL: &str = "https://steamcommunity.com/workshop/browse/";
const MAX_BROWSE_HTML_BYTES: usize = 4 * 1024 * 1024;
const BROWSE_ITEMS_PER_PAGE: u32 = 30;
const BROWSE_CACHE_TTL: Duration = Duration::from_secs(300);
const BROWSE_CACHE_MAX_ENTRIES: usize = 64;
const ITEM_CACHE_TTL: Duration = Duration::from_secs(900);
const ITEM_CACHE_MAX_ENTRIES: usize = 500;
const PREVIEW_CACHE_TTL: Duration = Duration::from_secs(600);
const PREVIEW_CACHE_MAX_ENTRIES: usize = 64;
pub const MAX_PREVIEW_IMAGE_BYTES: usize = 2 * 1024 * 1024;

/// Allow-listed official Steam Workshop image CDN hosts.
pub const STEAM_IMAGE_HOSTS: &[&str] = &[
    "images.steamusercontent.com",
    "steamuserimages-a.akamaihd.net",
    "images.steamstatic.com",
    "media.steampowered.com",
    "cdn.cloudflare.steamstatic.com",
    "cdn.akamai.steamstatic.com",
    "shared.fastly.steamstatic.com",
    "shared.cloudflare.steamstatic.com",
    "shared.akamai.steamstatic.com",
    "steamcdn-a.akamaihd.net",
];

/// Cached Workshop preview image bytes with validated image MIME type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedPreviewImage {
    pub content_type: String,
    pub bytes: Vec<u8>,
}

/// Bounded in-memory TTL cache used for browse pages, item details, and preview images.
#[derive(Clone)]
struct TtlCache<K, V> {
    inner: Arc<Mutex<HashMap<K, (Instant, V)>>>,
    ttl: Duration,
    max_entries: usize,
}

impl<K: Eq + std::hash::Hash + Clone, V: Clone> TtlCache<K, V> {
    fn new(ttl: Duration, max_entries: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            ttl,
            max_entries: max_entries.max(1),
        }
    }

    fn get(&self, key: &K) -> Option<V> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        if let Some((inserted_at, val)) = guard.get(key) {
            if now.duration_since(*inserted_at) <= self.ttl {
                return Some(val.clone());
            }
            guard.remove(key);
        }
        None
    }

    fn insert(&self, key: K, value: V) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        if guard.len() >= self.max_entries && !guard.contains_key(&key) {
            let ttl = self.ttl;
            guard.retain(|_, (ts, _)| now.duration_since(*ts) <= ttl);
            while guard.len() >= self.max_entries {
                let oldest = guard
                    .iter()
                    .min_by_key(|(_, (ts, _))| *ts)
                    .map(|(k, _)| k.clone());
                match oldest {
                    Some(k) => {
                        guard.remove(&k);
                    }
                    None => break,
                }
            }
        }
        guard.insert(key, (now, value));
    }
}

/// Validate that `url` is an HTTPS URL pointing to an exact allow-listed Steam image host.
pub fn validate_steam_image_url(url: &str) -> Option<&str> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return None;
    }
    let rest = trimmed.strip_prefix("https://")?;
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = authority
        .split_once(':')
        .map(|(h, _)| h)
        .unwrap_or(authority);
    if STEAM_IMAGE_HOSTS.iter().any(|allowed| host.eq_ignore_ascii_case(allowed)) {
        Some(trimmed)
    } else {
        None
    }
}

/// Detect and validate supported preview image MIME types from magic bytes or content-type header.
pub fn detect_image_content_type(bytes: &[u8], header_ct: Option<&str>) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    let media = header_ct
        .and_then(|s| s.split(';').next())
        .map(str::trim)
        .unwrap_or("");
    if media.eq_ignore_ascii_case("image/jpeg") {
        Some("image/jpeg")
    } else if media.eq_ignore_ascii_case("image/png") {
        Some("image/png")
    } else if media.eq_ignore_ascii_case("image/webp") {
        Some("image/webp")
    } else if media.eq_ignore_ascii_case("image/gif") {
        Some("image/gif")
    } else {
        None
    }
}

/// Metadata for a Steam Workshop item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkshopItem {
    pub published_file_id: u64,
    pub title: String,
    pub description: String,
    pub creator_steamid64: Option<String>,
    pub file_size: u64,
    pub preview_url: Option<String>,
    #[serde(default)]
    pub file_url: Option<String>,
    /// Depot manifest id (`hcontent_file`) for native CM/CDN downloads.
    #[serde(default)]
    pub hcontent_file: u64,
    pub tags: Vec<String>,
    pub required_items: Vec<u64>,
    pub consumer_app_id: Option<u32>,
    pub time_updated: Option<u64>,
}

/// Metadata for a Steam Workshop collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkshopCollection {
    pub published_file_id: u64,
    pub title: String,
    pub description: String,
    pub children: Vec<u64>,
}

/// Progress update emitted by a `WorkshopBackend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
}

/// Lifecycle state of a Workshop download task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DownloadStatus {
    Queued,
    Downloading {
        bytes_downloaded: u64,
        total_bytes: u64,
    },
    Completed {
        output_path: String,
    },
    Failed {
        error: String,
    },
    Cancelled,
}

/// Tracked download task entry in `DownloadQueue`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownloadTask {
    pub task_id: String,
    pub workshop_id: u64,
    pub title: Option<String>,
    pub output_dir: String,
    pub status: DownloadStatus,
    pub progress_percent: f32,
    /// Bytes transferred so far, kept for every lifecycle state.
    pub bytes_downloaded: u64,
    /// Total payload size in bytes, `0` while unknown.
    pub total_bytes: u64,
    pub created_at_epoch_ms: u64,
    pub updated_at_epoch_ms: u64,
}

/// Best-effort recursive byte size of a downloaded payload path.
fn measure_path_bytes(path: &Path) -> u64 {
    measure_path_bytes_depth(path, 0)
}

fn measure_path_bytes_depth(path: &Path, depth: u32) -> u64 {
    if depth > 16 {
        return 0;
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let Ok(rd) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in rd.flatten() {
        total = total.saturating_add(measure_path_bytes_depth(&entry.path(), depth + 1));
    }
    total
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Parse user-supplied Workshop IDs, single item URLs, collection URLs, or batch lists.
///
/// Deduplicates IDs while preserving first-seen order.
pub fn parse_workshop_input(input: &str) -> Vec<u64> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        for token in trimmed.split(|ch: char| ch.is_whitespace() || ch == ',' || ch == ';') {
            let tok = token.trim().trim_matches('"').trim_matches('\'');
            if tok.is_empty() {
                continue;
            }
            if let Some(id) = parse_single_workshop_token(tok) {
                if seen.insert(id) {
                    out.push(id);
                }
            }
        }
    }

    out
}

fn parse_single_workshop_token(token: &str) -> Option<u64> {
    if !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit()) {
        return token.parse::<u64>().ok().filter(|&id| id > 0);
    }

    let lower = token.to_ascii_lowercase();
    if lower.contains("steamcommunity.com/") && lower.contains("filedetails") {
        let query = token.split_once('?').map(|(_, q)| q)?;
        let query = query.split('#').next().unwrap_or(query);
        for pair in query.split('&') {
            if let Some((key, value)) = pair.split_once('=') {
                if key.eq_ignore_ascii_case("id")
                    && !value.is_empty()
                    && value.bytes().all(|b| b.is_ascii_digit())
                {
                    return value.parse::<u64>().ok().filter(|&id| id > 0);
                }
            }
        }
    }
    None
}

/// Pluggable backend for downloading Steam Workshop item payloads.
pub trait WorkshopBackend: Send + Sync {
    fn name(&self) -> &str;

    fn download<'a>(
        &'a self,
        workshop_id: u64,
        output_dir: &'a Path,
        progress: mpsc::Sender<DownloadProgress>,
        cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, SteamResult<PathBuf>>;
}

/// Native Steam CM/CDN download backend placeholder.
///
/// Honest boundary: never fabricates downloaded bytes. Requires an active CM
/// session with depot manifest/decryption key retrieval (`cm-client` feature).
#[derive(Debug, Default)]
pub struct NativeCdnBackend;

impl WorkshopBackend for NativeCdnBackend {
    fn name(&self) -> &str {
        "native_cdn"
    }

    fn download<'a>(
        &'a self,
        workshop_id: u64,
        output_dir: &'a Path,
        progress: mpsc::Sender<DownloadProgress>,
        cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, SteamResult<PathBuf>> {
        Box::pin(async move {
            #[cfg(feature = "cm-client")]
            {
                let http = crate::build_http_client()?;
                let runtime = crate::native::NativeDownloadRuntime::new(
                    SharedHttpClient::new(http.clone(), None),
                    SteamLogger::default(),
                    Arc::new(RwLock::new(Some(crate::native::anonymous_cm_provider()))),
                );
                let details = fetch_published_file_details(&http, workshop_id).await?;
                crate::native::download_native_workshop_item(
                    &runtime,
                    &details,
                    output_dir,
                    progress,
                    cancel,
                )
                .await
            }
            #[cfg(not(feature = "cm-client"))]
            {
                let _ = (workshop_id, output_dir, progress, cancel);
                Err(SteamError::NotImplemented(
                    "native Steam CDN download requires feature `cm-client`".into(),
                ))
            }
        })
    }
}

/// Kind of optional external downloader binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalToolKind {
    SteamCmd,
    DepotDownloader,
}

/// Optional adapter for an explicitly configured external downloader tool.
#[derive(Debug, Clone)]
pub struct ExternalToolBackend {
    pub kind: ExternalToolKind,
    pub executable: PathBuf,
    pub app_id: u32,
}

impl ExternalToolBackend {
    pub fn new(kind: ExternalToolKind, executable: PathBuf, app_id: u32) -> Self {
        Self {
            kind,
            executable,
            app_id,
        }
    }

    /// Build command-line arguments for the configured external tool.
    pub fn build_args(&self, workshop_id: u64, output_dir: &Path) -> Vec<String> {
        match self.kind {
            ExternalToolKind::SteamCmd => vec![
                "+force_install_dir".into(),
                output_dir.display().to_string(),
                "+login".into(),
                "anonymous".into(),
                "+workshop_download_item".into(),
                self.app_id.to_string(),
                workshop_id.to_string(),
                "+quit".into(),
            ],
            ExternalToolKind::DepotDownloader => vec![
                "-app".into(),
                self.app_id.to_string(),
                "-pubfile".into(),
                workshop_id.to_string(),
                "-dir".into(),
                output_dir.display().to_string(),
            ],
        }
    }
}

impl WorkshopBackend for ExternalToolBackend {
    fn name(&self) -> &str {
        match self.kind {
            ExternalToolKind::SteamCmd => "external_steamcmd",
            ExternalToolKind::DepotDownloader => "external_depot_downloader",
        }
    }

    fn download<'a>(
        &'a self,
        workshop_id: u64,
        output_dir: &'a Path,
        _progress: mpsc::Sender<DownloadProgress>,
        mut cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, SteamResult<PathBuf>> {
        Box::pin(async move {
            if !self.executable.is_file() {
                return Err(SteamError::NotFound(format!(
                    "configured external tool executable not found: {}",
                    self.executable.display()
                )));
            }
            if *cancel.borrow() {
                return Err(SteamError::Cancelled);
            }

            #[cfg(target_os = "android")]
            {
                let _ = (workshop_id, output_dir, &mut cancel);
                Err(SteamError::Unsupported(
                    "external downloader executables are not supported on Android".into(),
                ))
            }

            #[cfg(not(target_os = "android"))]
            {
                let args = self.build_args(workshop_id, output_dir);
                tokio::fs::create_dir_all(output_dir).await?;
                let mut cmd = tokio::process::Command::new(&self.executable);
                cmd.args(&args)
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped());
                #[cfg(windows)]
                {
                    cmd.creation_flags(0x0800_0000);
                }
                let mut child = cmd.spawn().map_err(SteamError::Io)?;

                let status = tokio::select! {
                    status = child.wait() => {
                        let status = status.map_err(SteamError::Io)?;
                        Ok::<_, SteamError>(status)
                    }
                    _ = cancel.changed() => {
                        if *cancel.borrow() {
                            let _ = child.kill().await;
                            return Err(SteamError::Cancelled);
                        }
                        let status = child.wait().await.map_err(SteamError::Io)?;
                        Ok::<_, SteamError>(status)
                    }
                }?;

                let mut combined_out = String::new();
                if let Some(mut stdout) = child.stdout.take() {
                    let mut buf = Vec::new();
                    let _ = tokio::io::AsyncReadExt::read_to_end(&mut stdout, &mut buf).await;
                    combined_out.push_str(&String::from_utf8_lossy(&buf));
                }
                if let Some(mut stderr) = child.stderr.take() {
                    let mut buf = Vec::new();
                    let _ = tokio::io::AsyncReadExt::read_to_end(&mut stderr, &mut buf).await;
                    if !buf.is_empty() {
                        combined_out.push('\n');
                        combined_out.push_str(&String::from_utf8_lossy(&buf));
                    }
                }

                // Locate downloaded payload in standard SteamCMD or DepotDownloader locations.
                let direct = output_dir.join(workshop_id.to_string());
                let steamcmd_nested = output_dir
                    .join("steamapps")
                    .join("workshop")
                    .join("content")
                    .join(self.app_id.to_string())
                    .join(workshop_id.to_string());
                let exe_dir_nested = self
                    .executable
                    .parent()
                    .map(|p| {
                        p.join("steamapps")
                            .join("workshop")
                            .join("content")
                            .join(self.app_id.to_string())
                            .join(workshop_id.to_string())
                    });

                let found = if steamcmd_nested.exists() {
                    Some(steamcmd_nested)
                } else if direct.exists() {
                    Some(direct)
                } else {
                    exe_dir_nested.filter(|p| p.exists())
                };

                if let Some(path) = found {
                    if *cancel.borrow() {
                        return Err(SteamError::Cancelled);
                    }
                    if status.success() {
                        return Ok(path);
                    }
                }

                let tail: String = combined_out
                    .lines()
                    .rev()
                    .take(4)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join(" | ");
                let detail = if tail.trim().is_empty() {
                    format!("{} exited with status {status}", self.name())
                } else {
                    format!("{} failed ({status}): {tail}", self.name())
                };
                Err(SteamError::Protocol(detail))
            }
        })
    }
}

struct QueueInner {
    tasks: HashMap<String, DownloadTask>,
    order: Vec<String>,
    cancels: HashMap<String, watch::Sender<bool>>,
}

/// Thread-safe Workshop download queue with progress broadcast and cancellation.
#[derive(Clone)]
pub struct DownloadQueue {
    inner: Arc<RwLock<QueueInner>>,
    updates: broadcast::Sender<DownloadTask>,
}

impl Default for DownloadQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl DownloadQueue {
    pub fn new() -> Self {
        let (updates, _) = broadcast::channel(128);
        Self {
            inner: Arc::new(RwLock::new(QueueInner {
                tasks: HashMap::new(),
                order: Vec::new(),
                cancels: HashMap::new(),
            })),
            updates,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DownloadTask> {
        self.updates.subscribe()
    }

    /// Enqueue a new task in `Queued` state and return its cancel receiver.
    pub fn enqueue(
        &self,
        workshop_id: u64,
        title: Option<String>,
        output_dir: PathBuf,
    ) -> (DownloadTask, watch::Receiver<bool>) {
        let now = now_epoch_ms();
        let task_id = Uuid::new_v4().to_string();
        let task = DownloadTask {
            task_id: task_id.clone(),
            workshop_id,
            title,
            output_dir: output_dir.display().to_string(),
            status: DownloadStatus::Queued,
            progress_percent: 0.0,
            bytes_downloaded: 0,
            total_bytes: 0,
            created_at_epoch_ms: now,
            updated_at_epoch_ms: now,
        };
        let (cancel_tx, cancel_rx) = watch::channel(false);

        if let Ok(mut guard) = self.inner.write() {
            guard.order.push(task_id.clone());
            guard.tasks.insert(task_id.clone(), task.clone());
            guard.cancels.insert(task_id, cancel_tx);
        }
        let _ = self.updates.send(task.clone());
        (task, cancel_rx)
    }

    pub fn get(&self, task_id: &str) -> Option<DownloadTask> {
        self.inner
            .read()
            .ok()
            .and_then(|guard| guard.tasks.get(task_id).cloned())
    }

    pub fn list(&self) -> Vec<DownloadTask> {
        self.inner
            .read()
            .ok()
            .map(|guard| {
                guard
                    .order
                    .iter()
                    .filter_map(|id| guard.tasks.get(id).cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.inner
            .read()
            .map(|guard| guard.tasks.len())
            .unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn update_progress(&self, task_id: &str, bytes_downloaded: u64, total_bytes: u64) {
        let updated = if let Ok(mut guard) = self.inner.write() {
            if let Some(task) = guard.tasks.get_mut(task_id) {
                if matches!(
                    task.status,
                    DownloadStatus::Cancelled
                        | DownloadStatus::Completed { .. }
                        | DownloadStatus::Failed { .. }
                ) {
                    return;
                }
                task.status = DownloadStatus::Downloading {
                    bytes_downloaded,
                    total_bytes,
                };
                task.bytes_downloaded = bytes_downloaded;
                task.total_bytes = total_bytes;
                task.progress_percent = if total_bytes > 0 {
                    ((bytes_downloaded as f64 / total_bytes as f64) * 100.0).clamp(0.0, 100.0) as f32
                } else {
                    0.0
                };
                task.updated_at_epoch_ms = now_epoch_ms();
                Some(task.clone())
            } else {
                None
            }
        } else {
            None
        };
        if let Some(task) = updated {
            let _ = self.updates.send(task);
        }
    }

    pub fn mark_completed(&self, task_id: &str, output_path: PathBuf) {
        // Never overwrite a Cancelled or already-terminal task.
        if let Ok(guard) = self.inner.read() {
            if let Some(task) = guard.tasks.get(task_id) {
                if matches!(
                    task.status,
                    DownloadStatus::Cancelled
                        | DownloadStatus::Completed { .. }
                        | DownloadStatus::Failed { .. }
                ) {
                    return;
                }
            } else {
                return;
            }
        }
        // Backends that do not stream progress still need a truthful final size.
        let measured = measure_path_bytes(&output_path);
        if let Ok(mut guard) = self.inner.write() {
            if let Some(task) = guard.tasks.get_mut(task_id) {
                if matches!(
                    task.status,
                    DownloadStatus::Cancelled
                        | DownloadStatus::Completed { .. }
                        | DownloadStatus::Failed { .. }
                ) {
                    return;
                }
                if measured > 0 {
                    task.total_bytes = measured;
                }
                if task.total_bytes > 0 {
                    task.bytes_downloaded = task.total_bytes;
                }
            }
        }
        self.transition_terminal(
            task_id,
            DownloadStatus::Completed {
                output_path: output_path.display().to_string(),
            },
            100.0,
        );
    }

    pub fn mark_failed(&self, task_id: &str, error: String) {
        self.transition_terminal(task_id, DownloadStatus::Failed { error }, 0.0);
    }

    pub fn cancel(&self, task_id: &str) -> SteamResult<DownloadTask> {
        let updated = {
            let mut guard = self
                .inner
                .write()
                .map_err(|_| SteamError::InvalidState("download queue lock poisoned".into()))?;
            if !guard.tasks.contains_key(task_id) {
                return Err(SteamError::NotFound(format!("download task not found: {task_id}")));
            }
            if let Some(tx) = guard.cancels.remove(task_id) {
                let _ = tx.send(true);
            }
            let task = guard
                .tasks
                .get_mut(task_id)
                .ok_or_else(|| SteamError::NotFound(format!("download task not found: {task_id}")))?;
            if !matches!(
                task.status,
                DownloadStatus::Completed { .. } | DownloadStatus::Failed { .. }
            ) {
                task.status = DownloadStatus::Cancelled;
                task.updated_at_epoch_ms = now_epoch_ms();
            }
            task.clone()
        };
        let _ = self.updates.send(updated.clone());
        Ok(updated)
    }

    /// Cancel (if active) and remove a download task from the queue.
    pub fn remove(&self, task_id: &str) -> SteamResult<DownloadTask> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| SteamError::InvalidState("download queue lock poisoned".into()))?;
        if let Some(tx) = guard.cancels.remove(task_id) {
            let _ = tx.send(true);
        }
        let Some(mut task) = guard.tasks.remove(task_id) else {
            return Err(SteamError::NotFound(format!(
                "download task not found: {task_id}"
            )));
        };
        guard.order.retain(|id| id != task_id);
        if !matches!(
            task.status,
            DownloadStatus::Completed { .. } | DownloadStatus::Failed { .. }
        ) {
            task.status = DownloadStatus::Cancelled;
            task.updated_at_epoch_ms = now_epoch_ms();
        }
        Ok(task)
    }

    /// Remove all finished (`Completed`, `Failed`, `Cancelled`) tasks and return count removed.
    pub fn clear_finished(&self) -> usize {
        let Ok(mut guard) = self.inner.write() else {
            return 0;
        };
        let to_remove: Vec<String> = guard
            .order
            .iter()
            .filter(|id| {
                guard.tasks.get(id.as_str()).is_some_and(|task| {
                    matches!(
                        task.status,
                        DownloadStatus::Completed { .. }
                            | DownloadStatus::Failed { .. }
                            | DownloadStatus::Cancelled
                    )
                })
            })
            .cloned()
            .collect();
        for id in &to_remove {
            guard.tasks.remove(id);
            guard.cancels.remove(id);
        }
        if !to_remove.is_empty() {
            let set: HashSet<&str> = to_remove.iter().map(String::as_str).collect();
            guard.order.retain(|id| !set.contains(id.as_str()));
        }
        to_remove.len()
    }

    fn transition_terminal(&self, task_id: &str, status: DownloadStatus, progress_percent: f32) {
        let updated = if let Ok(mut guard) = self.inner.write() {
            guard.cancels.remove(task_id);
            if let Some(task) = guard.tasks.get_mut(task_id) {
                if matches!(task.status, DownloadStatus::Cancelled) {
                    return;
                }
                task.status = status;
                if progress_percent > 0.0 {
                    task.progress_percent = progress_percent;
                }
                task.updated_at_epoch_ms = now_epoch_ms();
                Some(task.clone())
            } else {
                None
            }
        } else {
            None
        };
        if let Some(task) = updated {
            let _ = self.updates.send(task);
        }
    }
}

/// Account-gated Steam Workshop metadata and download client.
#[derive(Clone)]
pub struct WorkshopClient {
    auth: AuthGate,
    shared_http: SharedHttpClient,
    #[cfg_attr(feature = "cm-client", allow(dead_code))]
    backend: Arc<dyn WorkshopBackend>,
    external_tool: Arc<RwLock<Option<ExternalToolBackend>>>,
    queue: DownloadQueue,
    logger: SteamLogger,
    browse_cache: TtlCache<String, WorkshopBrowseResult>,
    item_cache: TtlCache<u64, WorkshopItem>,
    preview_url_cache: TtlCache<u64, String>,
    preview_image_cache: TtlCache<u64, CachedPreviewImage>,
    #[cfg(feature = "cm-client")]
    cm_provider: Arc<RwLock<Option<crate::native::CmConnectionProvider>>>,
    #[cfg(feature = "cm-client")]
    native_depot_id: Arc<RwLock<u32>>,
}

impl WorkshopClient {
    pub fn new(
        auth: AuthGate,
        http: reqwest::Client,
        backend: Arc<dyn WorkshopBackend>,
    ) -> Self {
        Self::with_shared_http(
            auth,
            SharedHttpClient::new(http, None),
            backend,
            SteamLogger::default(),
        )
    }

    /// Create a client sharing an existing redacted logger.
    pub fn with_logger(
        auth: AuthGate,
        http: reqwest::Client,
        backend: Arc<dyn WorkshopBackend>,
        logger: SteamLogger,
    ) -> Self {
        Self::with_shared_http(auth, SharedHttpClient::new(http, None), backend, logger)
    }

    /// Create a client sharing both a hot-swappable HTTP client and logger.
    pub fn with_shared_http(
        auth: AuthGate,
        shared_http: SharedHttpClient,
        backend: Arc<dyn WorkshopBackend>,
        logger: SteamLogger,
    ) -> Self {
        Self {
            auth,
            shared_http,
            backend,
            external_tool: Arc::new(RwLock::new(None)),
            queue: DownloadQueue::new(),
            logger,
            browse_cache: TtlCache::new(BROWSE_CACHE_TTL, BROWSE_CACHE_MAX_ENTRIES),
            item_cache: TtlCache::new(ITEM_CACHE_TTL, ITEM_CACHE_MAX_ENTRIES),
            preview_url_cache: TtlCache::new(ITEM_CACHE_TTL, ITEM_CACHE_MAX_ENTRIES),
            preview_image_cache: TtlCache::new(PREVIEW_CACHE_TTL, PREVIEW_CACHE_MAX_ENTRIES),
            #[cfg(feature = "cm-client")]
            cm_provider: Arc::new(RwLock::new(None)),
            #[cfg(feature = "cm-client")]
            native_depot_id: Arc::new(RwLock::new(GARRYSMOD_APP_ID)),
        }
    }

    pub fn backend_name(&self) -> &str {
        #[cfg(feature = "cm-client")]
        {
            if let Ok(guard) = self.external_tool.read() {
                if let Some(tool) = guard.as_ref() {
                    return match tool.kind {
                        ExternalToolKind::SteamCmd => "native_cdn+external_steamcmd",
                        ExternalToolKind::DepotDownloader => "native_cdn+external_depot_downloader",
                    };
                }
            }
            return "native_cdn";
        }
        #[cfg(not(feature = "cm-client"))]
        {
            if let Ok(guard) = self.external_tool.read() {
                if let Some(tool) = guard.as_ref() {
                    return match tool.kind {
                        ExternalToolKind::SteamCmd => "external_steamcmd",
                        ExternalToolKind::DepotDownloader => "external_depot_downloader",
                    };
                }
            }
            self.backend.name()
        }
    }

    /// Configure or clear an optional external downloader (`steamcmd.exe` / `DepotDownloader`).
    pub fn set_external_tool(&self, tool: Option<ExternalToolBackend>) {
        if let Ok(mut guard) = self.external_tool.write() {
            *guard = tool;
        }
    }

    /// Attach the provider that resolves the active `steam-vent` CM connection.
    #[cfg(feature = "cm-client")]
    pub fn set_cm_provider(&self, provider: crate::native::CmConnectionProvider) {
        if let Ok(mut guard) = self.cm_provider.write() {
            *guard = Some(provider);
        }
    }

    /// Override the depot id used by the native CDN downloader (default 4000).
    #[cfg(feature = "cm-client")]
    pub fn set_native_depot_id(&self, depot_id: u32) {
        if depot_id > 0 {
            if let Ok(mut guard) = self.native_depot_id.write() {
                *guard = depot_id;
            }
        }
    }

    #[cfg(feature = "cm-client")]
    fn native_runtime(&self) -> crate::native::NativeDownloadRuntime {
        let depot_id = self
            .native_depot_id
            .read()
            .map(|guard| *guard)
            .unwrap_or(GARRYSMOD_APP_ID);
        crate::native::NativeDownloadRuntime::new(
            self.shared_http.clone(),
            self.logger.clone(),
            self.cm_provider.clone(),
        )
        .with_depot_id(depot_id)
    }

    /// Return the currently cached title for `workshop_id`, if available.
    pub fn cached_item_title(&self, workshop_id: u64) -> Option<String> {
        self.item_cache
            .get(&workshop_id)
            .map(|item| item.title)
            .filter(|t| !t.trim().is_empty())
    }

    pub fn queue(&self) -> &DownloadQueue {
        &self.queue
    }

    /// Browse and search Garry's Mod Workshop items as structured cards (uses 5-min TTL cache).
    ///
    /// Public read-only Steam metadata; does not require Steam login.
    pub async fn browse_workshop(
        &self,
        query: &WorkshopBrowseQuery,
    ) -> SteamResult<WorkshopBrowseResult> {
        self.browse_workshop_inner(query, false).await
    }

    /// Browse Workshop items bypassing the in-memory TTL cache.
    pub async fn browse_workshop_fresh(
        &self,
        query: &WorkshopBrowseQuery,
    ) -> SteamResult<WorkshopBrowseResult> {
        self.browse_workshop_inner(query, true).await
    }

    async fn browse_workshop_inner(
        &self,
        query: &WorkshopBrowseQuery,
        force_refresh: bool,
    ) -> SteamResult<WorkshopBrowseResult> {
        let cache_key = build_workshop_browse_url(query)?;
        if !force_refresh {
            if let Some(cached) = self.browse_cache.get(&cache_key) {
                self.logger.debug(
                    "workshop",
                    format!("browse cache hit (page={}, items={})", cached.page, cached.items.len()),
                );
                return Ok(cached);
            }
        }

        let http = self.shared_http.get();
        let result = fetch_workshop_browse(&http, query, Some(&self.logger)).await?;
        for item in &result.items {
            if let Some(url) = item.preview_url.as_deref() {
                if validate_steam_image_url(url).is_some() {
                    self.preview_url_cache.insert(item.id, url.to_owned());
                }
            }
        }
        self.browse_cache.insert(cache_key, result.clone());

        // Best-effort batch-warm item details cache in 1 HTTP POST so game menu
        // FileInfo fan-out hits memory in <1ms instead of 24 serial round-trips.
        let ids: Vec<u64> = result.items.iter().map(|i| i.id).collect();
        if !ids.is_empty() {
            let uncached: Vec<u64> = ids
                .into_iter()
                .filter(|id| self.item_cache.get(id).is_none())
                .collect();
            if !uncached.is_empty() {
                match fetch_published_file_details_batch(&http, &uncached).await {
                    Ok(items) => {
                        let count = items.len();
                        for detail in items {
                            if let Some(url) = detail.preview_url.as_deref() {
                                if validate_steam_image_url(url).is_some() {
                                    self.preview_url_cache
                                        .insert(detail.published_file_id, url.to_owned());
                                }
                            }
                            self.item_cache.insert(detail.published_file_id, detail);
                        }
                        self.logger.info(
                            "workshop",
                            format!("batch-warmed {count} Workshop item details into cache"),
                        );
                    }
                    Err(err) => {
                        self.logger.warn(
                            "workshop",
                            format!("batch detail warm skipped: {err}"),
                        );
                    }
                }
            }
        }

        Ok(result)
    }

    /// Fetch Workshop item details from Steam Web API (uses 15-min TTL cache).
    ///
    /// Public read-only Steam metadata; does not require Steam login.
    pub async fn get_item_info(&self, workshop_id: u64) -> SteamResult<WorkshopItem> {
        if workshop_id == 0 {
            return Err(SteamError::InvalidInput(
                "workshop_id must be greater than 0".into(),
            ));
        }
        if let Some(cached) = self.item_cache.get(&workshop_id) {
            return Ok(cached);
        }
        let http = self.shared_http.get();
        let item = fetch_published_file_details(&http, workshop_id).await?;
        if let Some(url) = item.preview_url.as_deref() {
            if validate_steam_image_url(url).is_some() {
                self.preview_url_cache.insert(workshop_id, url.to_owned());
            }
        }
        self.item_cache.insert(workshop_id, item.clone());
        Ok(item)
    }

    /// Fetch and cache a Workshop item's preview thumbnail bytes (max 2 MiB,
    /// strict official Steam image host allowlist). Public read-only.
    pub async fn get_preview_image(&self, workshop_id: u64) -> SteamResult<CachedPreviewImage> {
        if workshop_id == 0 {
            return Err(SteamError::InvalidInput(
                "workshop_id must be greater than 0".into(),
            ));
        }
        if let Some(cached) = self.preview_image_cache.get(&workshop_id) {
            return Ok(cached);
        }

        let preview_url = if let Some(url) = self.preview_url_cache.get(&workshop_id) {
            url
        } else if let Some(item) = self.item_cache.get(&workshop_id) {
            item.preview_url
                .ok_or_else(|| SteamError::NotFound(format!("no preview image for {workshop_id}")))?
        } else {
            let item = self.get_item_info(workshop_id).await?;
            item.preview_url
                .ok_or_else(|| SteamError::NotFound(format!("no preview image for {workshop_id}")))?
        };

        let validated = validate_steam_image_url(&preview_url).ok_or_else(|| {
            SteamError::InvalidInput(format!(
                "preview URL host is not an allow-listed Steam image CDN for {workshop_id}"
            ))
        })?;

        let http = self.shared_http.get();
        let mut resp = http
            .get(validated)
            .timeout(Duration::from_secs(15))
            .header(reqwest::header::ACCEPT, "image/jpeg,image/png,image/webp,image/gif,*/*")
            .send()
            .await
            .map_err(|err| SteamError::Network(format_error_chain(&err)))?;

        if !resp.status().is_success() {
            return Err(SteamError::Network(format!(
                "preview image returned HTTP {}",
                resp.status()
            )));
        }
        if let Some(len) = resp.content_length() {
            if len > MAX_PREVIEW_IMAGE_BYTES as u64 {
                return Err(SteamError::Protocol(format!(
                    "preview image exceeds {MAX_PREVIEW_IMAGE_BYTES} bytes"
                )));
            }
        }
        let header_ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);

        let mut bytes = Vec::with_capacity(64 * 1024);
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|err| SteamError::Network(format_error_chain(&err)))?
        {
            if bytes.len() + chunk.len() > MAX_PREVIEW_IMAGE_BYTES {
                return Err(SteamError::Protocol(format!(
                    "preview image exceeded {MAX_PREVIEW_IMAGE_BYTES} bytes"
                )));
            }
            bytes.extend_from_slice(&chunk);
        }

        let content_type = detect_image_content_type(&bytes, header_ct.as_deref())
            .ok_or_else(|| {
                SteamError::Protocol("preview response is not a supported image format".into())
            })?
            .to_owned();

        let cached = CachedPreviewImage {
            content_type,
            bytes,
        };
        self.preview_image_cache.insert(workshop_id, cached.clone());
        Ok(cached)
    }

    /// Fetch Workshop collection details from Steam Web API.
    ///
    /// Public read-only Steam metadata; does not require Steam login.
    pub async fn get_collection_info(&self, collection_id: u64) -> SteamResult<WorkshopCollection> {
        let http = self.shared_http.get();
        fetch_collection_details(&http, collection_id).await
    }

    /// Enqueue a download task (account-gated). Always spawns execution even
    /// when invoked from a non-Tokio thread (such as a sync Tauri command).
    pub fn enqueue_download(
        &self,
        workshop_id: u64,
        title: Option<String>,
        output_dir: PathBuf,
    ) -> SteamResult<DownloadTask> {
        self.auth.require_session()?;
        if workshop_id == 0 {
            return Err(SteamError::InvalidInput(
                "workshop_id must be greater than 0".into(),
            ));
        }
        let resolved_title = title
            .filter(|t| !t.trim().is_empty())
            .or_else(|| self.cached_item_title(workshop_id));
        let (task, cancel_rx) = self
            .queue
            .enqueue(workshop_id, resolved_title, output_dir.clone());

        let client = self.clone();
        let task_id = task.task_id.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                client
                    .execute_task(task_id, workshop_id, output_dir, cancel_rx)
                    .await;
            });
        } else {
            // Sync caller thread (e.g. non-async Tauri command): run on a dedicated worker thread.
            std::thread::spawn(move || {
                match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => {
                        rt.block_on(client.execute_task(
                            task_id,
                            workshop_id,
                            output_dir,
                            cancel_rx,
                        ));
                    }
                    Err(err) => {
                        client.queue.mark_failed(
                            &task_id,
                            format!("failed to start download runtime: {err}"),
                        );
                    }
                }
            });
        }
        Ok(task)
    }

    /// Enqueue and synchronously await a download task (useful for tests/CLI).
    pub async fn enqueue_and_run_download(
        &self,
        workshop_id: u64,
        title: Option<String>,
        output_dir: PathBuf,
    ) -> SteamResult<DownloadTask> {
        self.auth.require_session()?;
        if workshop_id == 0 {
            return Err(SteamError::InvalidInput(
                "workshop_id must be greater than 0".into(),
            ));
        }
        let (task, cancel_rx) = self.queue.enqueue(workshop_id, title, output_dir.clone());
        let task_id = task.task_id.clone();
        self.execute_task(task_id.clone(), workshop_id, output_dir, cancel_rx)
            .await;
        self.queue
            .get(&task_id)
            .ok_or_else(|| SteamError::NotFound("download task disappeared".into()))
    }

    async fn execute_task(
        &self,
        task_id: String,
        workshop_id: u64,
        output_dir: PathBuf,
        mut cancel_rx: watch::Receiver<bool>,
    ) {
        if *cancel_rx.borrow() {
            let _ = self.queue.cancel(&task_id);
            return;
        }
        self.queue.update_progress(&task_id, 0, 0);

        // Step 1: always fetch fresh details; never trust the TTL cache for
        // download decisions.
        let http = self.shared_http.get();
        let details_res = {
            let fut = fetch_published_file_details(&http, workshop_id);
            tokio::pin!(fut);
            loop {
                tokio::select! {
                    res = &mut fut => break res,
                    _ = cancel_rx.changed() => {
                        if *cancel_rx.borrow() {
                            let _ = self.queue.cancel(&task_id);
                            return;
                        }
                    }
                }
            }
        };
        let details = match details_res {
            Ok(item) => item,
            Err(err) => {
                if *cancel_rx.borrow() {
                    let _ = self.queue.cancel(&task_id);
                    return;
                }
                self.logger.error(
                    "workshop",
                    format!("failed to fetch Workshop details for {workshop_id}: {err}"),
                );
                self.queue.mark_failed(&task_id, err.to_string());
                return;
            }
        };
        if *cancel_rx.borrow() {
            let _ = self.queue.cancel(&task_id);
            return;
        }
        self.item_cache.insert(workshop_id, details.clone());

        // Step 2: stream the legacy HTTPS `file_url` when present.
        let mut direct_error: Option<SteamError> = None;
        if let Some(file_url) = details
            .file_url
            .as_deref()
            .filter(|url| url.starts_with("https://"))
        {
            self.logger.info(
                "workshop",
                format!("downloading legacy Workshop file {workshop_id} via direct HTTPS"),
            );
            match self
                .download_direct_url(
                    &task_id,
                    workshop_id,
                    file_url,
                    &output_dir,
                    &mut cancel_rx,
                )
                .await
            {
                Ok(path) => {
                    self.queue.mark_completed(&task_id, path);
                    return;
                }
                Err(SteamError::Cancelled) => {
                    let _ = self.queue.cancel(&task_id);
                    return;
                }
                Err(err) => {
                    self.logger.warn(
                        "workshop",
                        format!("direct HTTPS download failed for {workshop_id}: {err}"),
                    );
                    direct_error = Some(err);
                }
            }
        }

        if *cancel_rx.borrow() {
            let _ = self.queue.cancel(&task_id);
            return;
        }

        // Step 3: native Steam CM/CDN depot download with optional external tool fallback.
        #[cfg(feature = "cm-client")]
        {
            if details.hcontent_file == 0 {
                let message = match direct_error {
                    Some(err) => format!(
                        "direct HTTPS download failed and item has no depot manifest: {err}"
                    ),
                    None => format!(
                        "Workshop item {workshop_id} has no downloadable file_url or depot manifest (hcontent_file missing)"
                    ),
                };
                self.logger.error("workshop", message.clone());
                self.queue.mark_failed(&task_id, message);
                return;
            }
            if !self.auth.is_logged_in() {
                let err = SteamError::LoginRequired;
                self.logger.error(
                    "workshop",
                    format!("native download blocked for {workshop_id}: {err}"),
                );
                self.queue.mark_failed(&task_id, err.to_string());
                return;
            }
            self.logger.info(
                "workshop",
                format!(
                    "downloading Workshop item {workshop_id} via native Steam CDN (manifest={})",
                    details.hcontent_file
                ),
            );
            let runtime = self.native_runtime();
            let (progress_tx, mut progress_rx) = mpsc::channel::<DownloadProgress>(32);
            let queue_for_progress = self.queue.clone();
            let progress_task_id = task_id.clone();
            let forwarder = tokio::spawn(async move {
                while let Some(update) = progress_rx.recv().await {
                    queue_for_progress.update_progress(
                        &progress_task_id,
                        update.bytes_downloaded,
                        update.total_bytes,
                    );
                }
            });
            let result = crate::native::download_native_workshop_item(
                &runtime,
                &details,
                &output_dir,
                progress_tx,
                cancel_rx.clone(),
            )
            .await;
            let _ = forwarder.await;
            match result {
                Ok(path) => {
                    self.logger.info(
                        "workshop",
                        format!("Workshop item {workshop_id} downloaded to {}", path.display()),
                    );
                    self.queue.mark_completed(&task_id, path);
                    return;
                }
                Err(SteamError::Cancelled) => {
                    let _ = self.queue.cancel(&task_id);
                    return;
                }
                Err(err) => {
                    if *cancel_rx.borrow() {
                        let _ = self.queue.cancel(&task_id);
                        return;
                    }
                    // Fall back to configured external tool (e.g. SteamCMD) when present.
                    let external_tool = self
                        .external_tool
                        .read()
                        .ok()
                        .and_then(|guard| guard.clone());
                    if let Some(tool) = external_tool {
                        self.logger.warn(
                            "workshop",
                            format!(
                                "native download failed for {workshop_id} ({err}); falling back to {}",
                                tool.name()
                            ),
                        );
                        let (progress_tx, mut progress_rx) = mpsc::channel::<DownloadProgress>(32);
                        let queue_for_progress = self.queue.clone();
                        let progress_task_id = task_id.clone();
                        let forwarder = tokio::spawn(async move {
                            while let Some(update) = progress_rx.recv().await {
                                queue_for_progress.update_progress(
                                    &progress_task_id,
                                    update.bytes_downloaded,
                                    update.total_bytes,
                                );
                            }
                        });
                        let tool_res = tool
                            .download(workshop_id, &output_dir, progress_tx, cancel_rx)
                            .await;
                        let _ = forwarder.await;
                        match tool_res {
                            Ok(path) => {
                                self.logger.info(
                                    "workshop",
                                    format!(
                                        "Workshop item {workshop_id} downloaded via {} to {}",
                                        tool.name(),
                                        path.display()
                                    ),
                                );
                                self.queue.mark_completed(&task_id, path);
                            }
                            Err(SteamError::Cancelled) => {
                                let _ = self.queue.cancel(&task_id);
                            }
                            Err(tool_err) => {
                                self.logger.error(
                                    "workshop",
                                    format!(
                                        "Workshop download {workshop_id} failed (native: {err}; {}: {tool_err})",
                                        tool.name()
                                    ),
                                );
                                self.queue.mark_failed(
                                    &task_id,
                                    format!(
                                        "native download failed ({err}); {} fallback failed ({tool_err})",
                                        tool.name()
                                    ),
                                );
                            }
                        }
                        return;
                    }
                    self.logger.error(
                        "workshop",
                        format!("native Workshop download {workshop_id} failed: {err}"),
                    );
                    self.queue.mark_failed(&task_id, err.to_string());
                    return;
                }
            }
        }

        #[cfg(not(feature = "cm-client"))]
        {
            let _ = (&details, &output_dir, &cancel_rx);
            let message = match direct_error {
                Some(err) => format!(
                    "direct HTTPS download failed ({err}); native Steam CDN download requires feature `cm-client`"
                ),
                None => format!(
                    "Workshop item {workshop_id} requires the native Steam CDN downloader (compile with feature `cm-client`)"
                ),
            };
            self.logger.error("workshop", message.clone());
            self.queue.mark_failed(&task_id, message);
        }
    }

    async fn download_direct_url(
        &self,
        task_id: &str,
        workshop_id: u64,
        url: &str,
        output_dir: &Path,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> SteamResult<PathBuf> {
        let http = self.shared_http.get();
        let mut resp = http
            .get(url)
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .map_err(|err| SteamError::Network(format_error_chain(&err)))?;
        if !resp.status().is_success() {
            return Err(SteamError::Network(format!(
                "direct download returned HTTP {}",
                resp.status()
            )));
        }
        let total_bytes = resp.content_length().unwrap_or(0);
        let item_dir = output_dir.join(workshop_id.to_string());
        tokio::fs::create_dir_all(&item_dir).await?;
        let out_file = item_dir.join(format!("{workshop_id}.gma"));
        let mut file = tokio::fs::File::create(&out_file).await?;
        let mut downloaded = 0u64;

        loop {
            if *cancel_rx.borrow() {
                let _ = tokio::fs::remove_file(&out_file).await;
                return Err(SteamError::Cancelled);
            }
            let chunk = tokio::select! {
                c = resp.chunk() => c.map_err(|err| SteamError::Network(format_error_chain(&err)))?,
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        let _ = tokio::fs::remove_file(&out_file).await;
                        return Err(SteamError::Cancelled);
                    }
                    continue;
                }
            };
            let Some(chunk) = chunk else {
                break;
            };
            tokio::io::AsyncWriteExt::write_all(&mut file, &chunk).await?;
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            self.queue.update_progress(task_id, downloaded, total_bytes);
        }
        tokio::io::AsyncWriteExt::flush(&mut file).await?;
        Ok(out_file)
    }

    pub fn list_downloads(&self) -> Vec<DownloadTask> {
        self.queue.list()
    }

    pub fn cancel_download(&self, task_id: &str) -> SteamResult<DownloadTask> {
        self.queue.cancel(task_id)
    }

    pub fn remove_download(&self, task_id: &str) -> SteamResult<DownloadTask> {
        self.queue.remove(task_id)
    }

    pub fn clear_finished_downloads(&self) -> usize {
        self.queue.clear_finished()
    }

    /// Retry a `Failed` or `Cancelled` task by replacing it with a freshly queued task.
    pub fn retry_download(&self, task_id: &str) -> SteamResult<DownloadTask> {
        self.auth.require_session()?;
        let existing = self
            .queue
            .get(task_id)
            .ok_or_else(|| SteamError::NotFound(format!("download task not found: {task_id}")))?;
        if !matches!(
            existing.status,
            DownloadStatus::Failed { .. } | DownloadStatus::Cancelled
        ) {
            return Err(SteamError::InvalidState(
                "only failed or cancelled downloads can be retried".into(),
            ));
        }
        let _ = self.queue.remove(task_id);
        self.enqueue_download(
            existing.workshop_id,
            existing.title,
            PathBuf::from(existing.output_dir),
        )
    }
}

/// Public Steam Web API helper: `ISteamRemoteStorage/GetPublishedFileDetails/v1/`.
///
/// Prefer `WorkshopClient::get_item_info` so the account login gate is enforced.
pub async fn fetch_published_file_details(
    http: &reqwest::Client,
    workshop_id: u64,
) -> SteamResult<WorkshopItem> {
    if workshop_id == 0 {
        return Err(SteamError::InvalidInput(
            "workshop_id must be greater than 0".into(),
        ));
    }
    let body = format!("itemcount=1&publishedfileids%5B0%5D={workshop_id}");
    let resp = http
        .post(PUBLISHED_FILE_DETAILS_URL)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(body)
        .send()
        .await
        .map_err(|err| SteamError::Network(format_error_chain(&err)))?;
    if !resp.status().is_success() {
        return Err(SteamError::Network(format!(
            "GetPublishedFileDetails returned HTTP {}",
            resp.status()
        )));
    }
    let json: serde_json::Value = resp
        .json()
        .await
        .map_err(|err| SteamError::Serialization(err.to_string()))?;
    parse_published_file_details_json(&json)
}

/// Batch fetch Workshop item details in a single `GetPublishedFileDetails/v1/` POST.
pub async fn fetch_published_file_details_batch(
    http: &reqwest::Client,
    workshop_ids: &[u64],
) -> SteamResult<Vec<WorkshopItem>> {
    let mut ids = Vec::with_capacity(workshop_ids.len());
    let mut seen = HashSet::new();
    for &id in workshop_ids {
        if id > 0 && seen.insert(id) {
            ids.push(id);
        }
    }
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut body = format!("itemcount={}", ids.len());
    for (idx, id) in ids.iter().enumerate() {
        body.push_str(&format!("&publishedfileids%5B{idx}%5D={id}"));
    }
    let resp = http
        .post(PUBLISHED_FILE_DETAILS_URL)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(body)
        .send()
        .await
        .map_err(|err| SteamError::Network(format_error_chain(&err)))?;
    if !resp.status().is_success() {
        return Err(SteamError::Network(format!(
            "GetPublishedFileDetails batch returned HTTP {}",
            resp.status()
        )));
    }
    let json: serde_json::Value = resp
        .json()
        .await
        .map_err(|err| SteamError::Serialization(err.to_string()))?;
    Ok(parse_published_file_details_batch_json(&json))
}

/// Parse all valid `result == 1` entries from a `GetPublishedFileDetails/v1/` response.
pub fn parse_published_file_details_batch_json(json: &serde_json::Value) -> Vec<WorkshopItem> {
    let Some(arr) = json
        .pointer("/response/publishedfiledetails")
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(parse_single_published_file_detail)
        .collect()
}

/// Parse a `GetPublishedFileDetails/v1/` JSON response payload.
pub fn parse_published_file_details_json(json: &serde_json::Value) -> SteamResult<WorkshopItem> {
    let details = json
        .pointer("/response/publishedfiledetails/0")
        .ok_or_else(|| SteamError::Protocol("missing publishedfiledetails[0]".into()))?;
    let result_code = details.get("result").and_then(|v| v.as_u64()).unwrap_or(0);
    if result_code != 1 {
        return Err(SteamError::NotFound(format!(
            "Steam returned published file result code {result_code}"
        )));
    }
    parse_single_published_file_detail(details)
        .ok_or_else(|| SteamError::Protocol("missing publishedfileid".into()))
}

fn parse_single_published_file_detail(details: &serde_json::Value) -> Option<WorkshopItem> {
    let result_code = details.get("result").and_then(|v| v.as_u64()).unwrap_or(0);
    if result_code != 1 {
        return None;
    }
    let published_file_id = parse_u64_field(details.get("publishedfileid"))?;
    let title = details
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let description = details
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let creator_steamid64 = details
        .get("creator")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let file_size = parse_u64_field(details.get("file_size")).unwrap_or(0);
    let preview_url = details
        .get("preview_url")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let file_url = details
        .get("file_url")
        .and_then(|v| v.as_str())
        .filter(|s| s.starts_with("https://"))
        .map(ToOwned::to_owned);
    let hcontent_file = parse_u64_field(details.get("hcontent_file")).unwrap_or(0);
    let tags = details
        .get("tags")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|t| t.get("tag").and_then(|v| v.as_str()).map(ToOwned::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let required_items = details
        .get("children")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|c| parse_u64_field(c.get("publishedfileid")))
                .collect()
        })
        .unwrap_or_default();
    let consumer_app_id = parse_u64_field(details.get("consumer_app_id")).map(|v| v as u32);
    let time_updated = parse_u64_field(details.get("time_updated"));

    Some(WorkshopItem {
        published_file_id,
        title,
        description,
        creator_steamid64,
        file_size,
        preview_url,
        file_url,
        hcontent_file,
        tags,
        required_items,
        consumer_app_id,
        time_updated,
    })
}

/// Public Steam Web API helper: `ISteamRemoteStorage/GetCollectionDetails/v1/`.
///
/// Prefer `WorkshopClient::get_collection_info` so the account login gate is enforced.
pub async fn fetch_collection_details(
    http: &reqwest::Client,
    collection_id: u64,
) -> SteamResult<WorkshopCollection> {
    if collection_id == 0 {
        return Err(SteamError::InvalidInput(
            "collection_id must be greater than 0".into(),
        ));
    }
    let body = format!("collectioncount=1&publishedfileids%5B0%5D={collection_id}");
    let resp = http
        .post(COLLECTION_DETAILS_URL)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(body)
        .send()
        .await
        .map_err(|err| SteamError::Network(format_error_chain(&err)))?;
    if !resp.status().is_success() {
        return Err(SteamError::Network(format!(
            "GetCollectionDetails returned HTTP {}",
            resp.status()
        )));
    }
    let json: serde_json::Value = resp
        .json()
        .await
        .map_err(|err| SteamError::Serialization(err.to_string()))?;

    let details = json
        .pointer("/response/collectiondetails/0")
        .ok_or_else(|| SteamError::Protocol("missing collectiondetails[0]".into()))?;
    let result_code = details.get("result").and_then(|v| v.as_u64()).unwrap_or(0);
    if result_code != 1 {
        return Err(SteamError::NotFound(format!(
            "Steam returned collection result code {result_code}"
        )));
    }
    let published_file_id = parse_u64_field(details.get("publishedfileid")).unwrap_or(collection_id);
    let children = details
        .get("children")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|c| parse_u64_field(c.get("publishedfileid")))
                .collect()
        })
        .unwrap_or_default();

    // Fetch title/description from GetPublishedFileDetails best-effort.
    let (title, description) = match fetch_published_file_details(http, collection_id).await {
        Ok(item) => (item.title, item.description),
        Err(_) => (String::new(), String::new()),
    };

    Ok(WorkshopCollection {
        published_file_id,
        title,
        description,
        children,
    })
}

fn parse_u64_field(value: Option<&serde_json::Value>) -> Option<u64> {
    let val = value?;
    if let Some(num) = val.as_u64() {
        Some(num)
    } else if let Some(s) = val.as_str() {
        s.parse::<u64>().ok()
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Native Steam Workshop browse / search page parser
// ---------------------------------------------------------------------------

fn default_browse_page() -> u32 {
    1
}

/// Sort mode for Steam Workshop browse/search queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WorkshopBrowseSort {
    #[default]
    #[serde(rename = "trend")]
    Trend,
    #[serde(rename = "mostpopular")]
    MostPopular,
    #[serde(rename = "mostrecent")]
    MostRecent,
    #[serde(rename = "toprated")]
    TopRated,
    #[serde(rename = "mostsubscribed")]
    MostSubscribed,
}

impl WorkshopBrowseSort {
    pub fn as_query_value(self) -> &'static str {
        match self {
            Self::Trend => "trend",
            Self::MostPopular => "mostpopular",
            Self::MostRecent => "mostrecent",
            Self::TopRated => "toprated",
            Self::MostSubscribed => "mostsubscribed",
        }
    }
}

/// Query parameters for native Garry's Mod Workshop browsing and search.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkshopBrowseQuery {
    #[serde(default)]
    pub search_text: Option<String>,
    #[serde(default)]
    pub sort: WorkshopBrowseSort,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "default_browse_page")]
    pub page: u32,
    #[serde(default)]
    pub days: Option<u32>,
}

/// Structured item card parsed from a Steam Workshop browse/search page.
/// Contains zero raw HTML.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkshopBrowseItem {
    pub id: u64,
    pub title: String,
    pub author: String,
    pub author_url: Option<String>,
    pub preview_url: Option<String>,
    pub rating_image_url: Option<String>,
    pub rating_stars: Option<u8>,
    pub file_url: String,
}

/// Paginated browse result parsed from a Steam Workshop browse/search page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkshopBrowseResult {
    pub page: u32,
    pub total_pages: Option<u32>,
    pub total_items: Option<u32>,
    pub items: Vec<WorkshopBrowseItem>,
    pub source_url: String,
}

/// Build the canonical `steamcommunity.com/workshop/browse/` URL for Garry's Mod (AppID 4000).
pub fn build_workshop_browse_url(query: &WorkshopBrowseQuery) -> SteamResult<String> {
    let page = query.page.max(1);
    let sort_val = query.sort.as_query_value();
    let mut params = vec![
        format!("appid={GARRYSMOD_APP_ID}"),
        "section=readytouseitems".to_owned(),
        format!("browsesort={sort_val}"),
        format!("actualsort={sort_val}"),
        format!("p={page}"),
    ];

    let days = query.days.or_else(|| match query.sort {
        WorkshopBrowseSort::Trend | WorkshopBrowseSort::MostPopular => Some(7),
        _ => None,
    });
    if let Some(d) = days.filter(|&d| d > 0) {
        params.push(format!("days={d}"));
    }

    if let Some(search) = query.search_text.as_deref().map(str::trim) {
        if !search.is_empty() {
            params.push(format!("searchtext={}", percent_encode_query(search)));
        }
    }

    let mut seen_tags: HashSet<String> = HashSet::new();
    let mut tag_values: Vec<&str> = Vec::new();
    if let Some(tag) = query.tag.as_deref().map(str::trim) {
        if !tag.is_empty() && !tag.eq_ignore_ascii_case("all") && tag != "全部" {
            if seen_tags.insert(tag.to_lowercase()) {
                tag_values.push(tag);
            }
        }
    }
    for raw in &query.tags {
        let tag = raw.trim();
        if tag.is_empty() || tag.eq_ignore_ascii_case("all") || tag == "全部" {
            continue;
        }
        if seen_tags.insert(tag.to_lowercase()) {
            tag_values.push(tag);
        }
    }
    for tag in tag_values {
        params.push(format!("requiredtags%5B%5D={}", percent_encode_query(tag)));
    }

    let url = format!("{WORKSHOP_BROWSE_BASE_URL}?{}", params.join("&"));
    if !url.starts_with(WORKSHOP_BROWSE_BASE_URL) {
        return Err(SteamError::InvalidInput(
            "browse URL must target steamcommunity.com".into(),
        ));
    }
    Ok(url)
}

/// Decode an HTTP response body that may be gzip-compressed (via `Content-Encoding`
/// header or `1f 8b` magic bytes fallback) while enforcing a strict maximum
/// decompressed size to guard against gzip bombs.
pub fn decode_maybe_gzip_limited(
    raw: &[u8],
    content_encoding: Option<&str>,
    max_bytes: usize,
) -> SteamResult<Vec<u8>> {
    let header_gzip = content_encoding
        .map(|v| {
            v.split(',')
                .any(|part| part.trim().eq_ignore_ascii_case("gzip"))
        })
        .unwrap_or(false);
    let magic_gzip = raw.len() >= 2 && raw[0] == 0x1F && raw[1] == 0x8B;

    if !header_gzip && !magic_gzip {
        if raw.len() > max_bytes {
            return Err(SteamError::Protocol(format!(
                "response body exceeded {max_bytes} bytes"
            )));
        }
        return Ok(raw.to_vec());
    }

    use std::io::Read;
    let decoder = flate2::read::GzDecoder::new(raw);
    let mut limited = decoder.take((max_bytes.saturating_add(1)) as u64);
    let mut out = Vec::with_capacity(raw.len().saturating_mul(3).min(max_bytes));
    limited
        .read_to_end(&mut out)
        .map_err(|err| SteamError::Protocol(format!("gzip decode failed: {err}")))?;
    if out.len() > max_bytes {
        return Err(SteamError::Protocol(format!(
            "decompressed response exceeded {max_bytes} bytes"
        )));
    }
    Ok(out)
}

/// Fetch and parse a Garry's Mod Workshop browse/search page with gzip support,
/// strict host validation, and a 4 MiB decompressed size bound.
///
/// Public read-only Steam metadata; does not require Steam login.
pub async fn fetch_workshop_browse(
    http: &reqwest::Client,
    query: &WorkshopBrowseQuery,
    logger: Option<&SteamLogger>,
) -> SteamResult<WorkshopBrowseResult> {
    let page = query.page.max(1);
    let url = build_workshop_browse_url(query)?;
    let started = std::time::Instant::now();
    if let Some(log) = logger {
        let mut combined_tags: Vec<&str> = Vec::new();
        let mut seen = HashSet::new();
        for raw in query.tag.iter().chain(query.tags.iter()) {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") || trimmed == "全部" {
                continue;
            }
            if seen.insert(trimmed.to_ascii_lowercase()) {
                combined_tags.push(trimmed);
            }
        }
        let tags_label = if combined_tags.is_empty() {
            "all".to_owned()
        } else {
            combined_tags.join(",")
        };
        log.info(
            "workshop",
            format!(
                "browsing Workshop (sort={}, page={}, has_search={}, tags={tags_label})",
                query.sort.as_query_value(),
                page,
                query.search_text.as_deref().is_some_and(|s| !s.trim().is_empty()),
            ),
        );
    }

    let mut resp = http
        .get(&url)
        .header(reqwest::header::ACCEPT, "text/html,application/xhtml+xml")
        .header(reqwest::header::ACCEPT_ENCODING, "gzip")
        .header(reqwest::header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.8")
        .send()
        .await
        .map_err(|err| {
            let elapsed_ms = started.elapsed().as_millis();
            let detail = format_error_chain(&err);
            if let Some(log) = logger {
                log.error(
                    "workshop",
                    format!("Workshop browse request failed after {elapsed_ms}ms: {detail}"),
                );
            }
            SteamError::Network(detail)
        })?;

    let status = resp.status();
    let content_encoding = resp
        .headers()
        .get(reqwest::header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    if !status.is_success() {
        let elapsed_ms = started.elapsed().as_millis();
        let msg = format!("Workshop browse returned HTTP {status} after {elapsed_ms}ms");
        if let Some(log) = logger {
            log.error("workshop", msg.clone());
        }
        return Err(SteamError::Network(msg));
    }

    if let Some(len) = resp.content_length() {
        if len > MAX_BROWSE_HTML_BYTES as u64 {
            let msg = format!("Workshop browse response exceeds {MAX_BROWSE_HTML_BYTES} bytes");
            if let Some(log) = logger {
                log.error("workshop", msg.clone());
            }
            return Err(SteamError::Protocol(msg));
        }
    }

    let mut raw_bytes = Vec::with_capacity(64 * 1024);
    while let Some(chunk) = resp.chunk().await.map_err(|err| {
        let elapsed_ms = started.elapsed().as_millis();
        if let Some(log) = logger {
            log.error(
                "workshop",
                format!(
                    "Workshop browse stream error after {elapsed_ms}ms ({} bytes received): {err}",
                    raw_bytes.len()
                ),
            );
        }
        SteamError::Network(err.to_string())
    })? {
        if raw_bytes.len() + chunk.len() > MAX_BROWSE_HTML_BYTES {
            let msg = format!("Workshop browse response exceeded {MAX_BROWSE_HTML_BYTES} bytes");
            if let Some(log) = logger {
                log.error("workshop", msg.clone());
            }
            return Err(SteamError::Protocol(msg));
        }
        raw_bytes.extend_from_slice(&chunk);
    }

    let raw_len = raw_bytes.len();
    let decoded_bytes =
        decode_maybe_gzip_limited(&raw_bytes, content_encoding.as_deref(), MAX_BROWSE_HTML_BYTES)
            .map_err(|err| {
                if let Some(log) = logger {
                    log.error(
                        "workshop",
                        format!("Workshop browse decode error (raw_bytes={raw_len}): {err}"),
                    );
                }
                err
            })?;

    let html = String::from_utf8_lossy(&decoded_bytes);
    let result = parse_workshop_browse_html(&html, page, url);
    let elapsed_ms = started.elapsed().as_millis();
    if let Some(log) = logger {
        log.info(
            "workshop",
            format!(
                "Workshop browse ok (HTTP {}, encoding={}, raw_bytes={}, decoded_bytes={}, elapsed={}ms, items={}, total_pages={:?}, total_items={:?})",
                status.as_u16(),
                content_encoding.as_deref().unwrap_or("identity"),
                raw_len,
                decoded_bytes.len(),
                elapsed_ms,
                result.items.len(),
                result.total_pages,
                result.total_items
            ),
        );
    }
    Ok(result)
}

/// Pure parser for `steamcommunity.com/workshop/browse/?appid=4000` pages.
///
/// Tries Valve's React SSR JSON payload (`<script id="valve-ssr-data">`) first
/// and falls back to the legacy `workshopItem` HTML markup parser.
/// Strips all HTML markup and decodes entities so zero raw HTML reaches the UI.
pub fn parse_workshop_browse_html(html: &str, page: u32, source_url: String) -> WorkshopBrowseResult {
    if let Some(ssr) = parse_workshop_browse_ssr(html, page, &source_url) {
        return ssr;
    }

    let page = page.max(1);
    let mut items = Vec::new();
    let mut seen = HashSet::new();

    let starts = find_workshop_item_starts(html);
    for (idx, &start) in starts.iter().enumerate() {
        let end = starts.get(idx + 1).copied().unwrap_or(html.len());
        // Bound card slice conservatively on a UTF-8 char boundary so we never scan into paging controls.
        let mut slice_end = end.min(start.saturating_add(16 * 1024));
        while slice_end < end && !html.is_char_boundary(slice_end) {
            slice_end += 1;
        }
        let card = &html[start..slice_end];

        let Some(id) = extract_published_file_id(card) else {
            continue;
        };
        if !seen.insert(id) {
            continue;
        }

        let title = extract_class_text(card, "workshopItemTitle")
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| format!("Workshop #{id}"));

        let (author, author_url) = extract_author(card);
        let preview_url = extract_img_src_for_class(card, "workshopItemPreviewImage")
            .and_then(validate_https_url);
        let rating_image_url = extract_img_src_for_class(card, "fileRating")
            .and_then(validate_https_url);
        let rating_stars = rating_image_url
            .as_deref()
            .and_then(parse_rating_stars_from_url);

        items.push(WorkshopBrowseItem {
            id,
            title,
            author,
            author_url,
            preview_url,
            rating_image_url,
            rating_stars,
            file_url: format!("https://steamcommunity.com/sharedfiles/filedetails/?id={id}"),
        });
    }

    let total_items = extract_total_items(html);
    let total_pages = extract_total_pages(html).or_else(|| {
        total_items.map(|total| {
            if total == 0 {
                1
            } else {
                total.div_ceil(BROWSE_ITEMS_PER_PAGE)
            }
        })
    });

    WorkshopBrowseResult {
        page,
        total_pages,
        total_items,
        items,
        source_url,
    }
}

/// Parse Valve's React SSR JSON block (`<script id="valve-ssr-data">`).
pub fn parse_workshop_browse_ssr(
    html: &str,
    page: u32,
    source_url: &str,
) -> Option<WorkshopBrowseResult> {
    let raw_json = extract_script_by_id(html, "valve-ssr-data")?;
    let outer: serde_json::Value = serde_json::from_str(raw_json.trim()).ok()?;
    let query_data_val = outer.pointer("/renderContext/queryData")?;
    let query_data_owned: serde_json::Value;
    let query_data = match query_data_val {
        serde_json::Value::String(s) => {
            query_data_owned = serde_json::from_str(s).ok()?;
            &query_data_owned
        }
        serde_json::Value::Object(_) => query_data_val,
        _ => return None,
    };

    let queries = query_data.get("queries")?.as_array()?;
    let mut authors: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut browse_data: Option<&serde_json::Value> = None;

    for entry in queries {
        let Some(qk) = entry.get("queryKey").and_then(|v| v.as_array()) else {
            continue;
        };
        let Some(kind) = qk.first().and_then(|v| v.as_str()) else {
            continue;
        };
        match kind {
            "PlayerLinkDetails" => {
                let steamid = qk.get(1).and_then(|v| {
                    v.as_str()
                        .map(ToOwned::to_owned)
                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                });
                let Some(steamid) = steamid.filter(|s| !s.is_empty()) else {
                    continue;
                };
                if let Some(public_data) = entry.pointer("/state/data/public_data") {
                    let persona = public_data
                        .get("persona_name")
                        .and_then(|v| v.as_str())
                        .map(|s| collapse_whitespace(&decode_html_entities(&strip_html_tags(s))))
                        .filter(|s| !s.is_empty());
                    let profile_url_slug = public_data
                        .get("profile_url")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains('"') && !s.contains('<'));
                    let author_url = match profile_url_slug {
                        Some(slug) => Some(format!(
                            "https://steamcommunity.com/id/{slug}/myworkshopfiles/?appid={GARRYSMOD_APP_ID}"
                        )),
                        None if steamid.bytes().all(|b| b.is_ascii_digit()) => Some(format!(
                            "https://steamcommunity.com/profiles/{steamid}/myworkshopfiles/?appid={GARRYSMOD_APP_ID}"
                        )),
                        None => None,
                    };
                    if let Some(name) = persona {
                        authors.insert(steamid, (name, author_url));
                    }
                }
            }
            "workshop_browse" => {
                browse_data = entry.pointer("/state/data");
            }
            _ => {}
        }
    }

    let data = browse_data?;
    let results = data.get("results")?.as_array()?;

    let current_page = parse_u64_field(data.get("current_page"))
        .map(|v| v as u32)
        .filter(|&p| p > 0)
        .unwrap_or_else(|| page.max(1));
    let total_pages = parse_u64_field(data.get("total_pages")).map(|v| v as u32);
    let total_items = parse_u64_field(data.get("total_count"))
        .or_else(|| parse_u64_field(data.get("total_items")))
        .map(|v| v as u32);

    let mut seen = HashSet::new();
    let mut items = Vec::with_capacity(results.len());
    for item in results {
        let Some(id) = parse_u64_field(item.get("publishedfileid")).filter(|&id| id > 0) else {
            continue;
        };
        if !seen.insert(id) {
            continue;
        }
        let title = item
            .get("title")
            .and_then(|v| v.as_str())
            .map(|s| collapse_whitespace(&decode_html_entities(&strip_html_tags(s))))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("Workshop #{id}"));
        let creator = item
            .get("creator")
            .and_then(|v| {
                v.as_str()
                    .map(str::trim)
                    .map(ToOwned::to_owned)
                    .or_else(|| v.as_u64().map(|n| n.to_string()))
            })
            .filter(|s| !s.is_empty());

        let (author, author_url) = match creator {
            Some(cid) => match authors.get(&cid) {
                Some((name, url)) => (name.clone(), url.clone()),
                None => {
                    let url = if cid.bytes().all(|b| b.is_ascii_digit()) {
                        Some(format!(
                            "https://steamcommunity.com/profiles/{cid}/myworkshopfiles/?appid={GARRYSMOD_APP_ID}"
                        ))
                    } else {
                        None
                    };
                    (cid, url)
                }
            },
            None => ("未知作者".to_owned(), None),
        };

        let preview_url = item
            .get("preview_url")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned)
            .and_then(validate_https_url);
        let rating_stars = parse_u64_field(item.get("star_rating")).and_then(|v| {
            if (1..=5).contains(&v) {
                Some(v as u8)
            } else {
                None
            }
        });

        items.push(WorkshopBrowseItem {
            id,
            title,
            author,
            author_url,
            preview_url,
            rating_image_url: None,
            rating_stars,
            file_url: format!("https://steamcommunity.com/sharedfiles/filedetails/?id={id}"),
        });
    }

    Some(WorkshopBrowseResult {
        page: current_page,
        total_pages,
        total_items,
        items,
        source_url: source_url.to_owned(),
    })
}

fn extract_script_by_id<'a>(html: &'a str, target_id: &str) -> Option<&'a str> {
    let mut cursor = 0usize;
    while let Some(rel) = html[cursor..].find("<script") {
        let tag_start = cursor + rel;
        let Some(tag_end_rel) = html[tag_start..].find('>') else {
            break;
        };
        let open_tag = &html[tag_start..tag_start + tag_end_rel + 1];
        let content_start = tag_start + tag_end_rel + 1;
        if extract_attr(open_tag, "id") == Some(target_id) {
            let close_rel = html[content_start..].find("</script>")?;
            return Some(&html[content_start..content_start + close_rel]);
        }
        cursor = content_start;
    }
    None
}

fn find_workshop_item_starts(html: &str) -> Vec<usize> {
    let mut positions = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = html[cursor..].find("<div") {
        let div_start = cursor + rel;
        let Some(tag_end_rel) = html[div_start..].find('>') else {
            break;
        };
        let tag = &html[div_start..div_start + tag_end_rel + 1];
        if element_has_class(tag, "workshopItem") {
            positions.push(div_start);
        }
        cursor = div_start + tag_end_rel + 1;
    }
    positions
}

fn element_has_class(open_tag: &str, target_class: &str) -> bool {
    let Some(class_val) = extract_attr(open_tag, "class") else {
        return false;
    };
    class_val.split_whitespace().any(|c| c == target_class)
}

fn extract_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let name_bytes = name.as_bytes();
    let mut i = 0;
    while i + name_bytes.len() < bytes.len() {
        let before_ok = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if before_ok
            && tag[i..].len() >= name_bytes.len()
            && tag.is_char_boundary(i + name_bytes.len())
            && tag[i..i + name_bytes.len()].eq_ignore_ascii_case(name)
        {
            let mut j = i + name_bytes.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j >= bytes.len() {
                    return None;
                }
                let quote = bytes[j];
                if quote == b'"' || quote == b'\'' {
                    let val_start = j + 1;
                    let rel_end = tag[val_start..].find(quote as char)?;
                    return Some(&tag[val_start..val_start + rel_end]);
                } else {
                    let val_start = j;
                    let mut val_end = j;
                    while val_end < bytes.len()
                        && !bytes[val_end].is_ascii_whitespace()
                        && bytes[val_end] != b'>'
                    {
                        val_end += 1;
                    }
                    return Some(&tag[val_start..val_end]);
                }
            }
        }
        i += 1;
    }
    None
}

fn extract_published_file_id(card: &str) -> Option<u64> {
    if let Some(rel) = card.find("data-publishedfileid") {
        let after = &card[rel..];
        let tag_start = card[..rel].rfind('<').unwrap_or(0);
        let tag_end = after.find('>').map(|e| rel + e + 1).unwrap_or(card.len());
        if let Some(val) = extract_attr(&card[tag_start..tag_end], "data-publishedfileid") {
            if let Ok(id) = val.trim().parse::<u64>() {
                if id > 0 {
                    return Some(id);
                }
            }
        }
    }
    let mut cursor = 0;
    while let Some(rel) = card[cursor..].find("filedetails/") {
        let pos = cursor + rel;
        let mut snippet_end = (pos + 96).min(card.len());
        while snippet_end < card.len() && !card.is_char_boundary(snippet_end) {
            snippet_end += 1;
        }
        let snippet = &card[pos..snippet_end];
        if let Some(q_rel) = snippet.find("id=") {
            let digits: String = snippet[q_rel + 3..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(id) = digits.parse::<u64>() {
                if id > 0 {
                    return Some(id);
                }
            }
        }
        cursor = pos + 12;
    }
    None
}

fn extract_class_inner_html<'a>(html: &'a str, target_class: &str) -> Option<&'a str> {
    let mut cursor = 0;
    while let Some(rel) = html[cursor..].find('<') {
        let tag_start = cursor + rel;
        if html[tag_start..].starts_with("</") {
            cursor = tag_start + 2;
            continue;
        }
        let Some(tag_end_rel) = html[tag_start..].find('>') else {
            break;
        };
        let open_tag = &html[tag_start..tag_start + tag_end_rel + 1];
        if element_has_class(open_tag, target_class) {
            let tag_name: String = open_tag[1..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            let content_start = tag_start + tag_end_rel + 1;
            let close_pat = format!("</{tag_name}");
            let mut search = content_start;
            let mut depth = 1usize;
            let open_pat = format!("<{tag_name}");
            while search < html.len() {
                let next_open = html[search..].find(&open_pat).map(|o| search + o);
                let next_close = html[search..].find(&close_pat).map(|c| search + c);
                match (next_open, next_close) {
                    (Some(o), Some(c)) if o < c => {
                        let after = html[o + open_pat.len()..].chars().next();
                        if after.is_some_and(|ch| ch.is_ascii_whitespace() || ch == '>' || ch == '/') {
                            depth += 1;
                        }
                        search = o + open_pat.len();
                    }
                    (_, Some(c)) => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(&html[content_start..c]);
                        }
                        search = c + close_pat.len();
                    }
                    _ => return Some(&html[content_start..]),
                }
            }
            return Some(&html[content_start..]);
        }
        cursor = tag_start + tag_end_rel + 1;
    }
    None
}

fn extract_class_text(html: &str, target_class: &str) -> Option<String> {
    let inner = extract_class_inner_html(html, target_class)?;
    let cleaned = strip_html_tags(inner);
    let decoded = decode_html_entities(&cleaned);
    let collapsed = collapse_whitespace(&decoded);
    if collapsed.is_empty() {
        None
    } else {
        Some(collapsed)
    }
}

fn extract_author(card: &str) -> (String, Option<String>) {
    let Some(inner) = extract_class_inner_html(card, "workshopItemAuthorName") else {
        return ("未知作者".to_owned(), None);
    };
    let mut author_url = None;
    if let Some(a_rel) = inner.find("<a") {
        let a_start = a_rel;
        if let Some(a_end_rel) = inner[a_start..].find('>') {
            let a_tag = &inner[a_start..a_start + a_end_rel + 1];
            author_url = extract_attr(a_tag, "href")
                .map(decode_html_entities)
                .and_then(validate_https_url);
        }
    }
    let text = collapse_whitespace(&decode_html_entities(&strip_html_tags(inner)));
    let cleaned = text
        .strip_prefix("作者：")
        .or_else(|| text.strip_prefix("作者:"))
        .or_else(|| text.strip_prefix("by "))
        .or_else(|| text.strip_prefix("By "))
        .unwrap_or(&text)
        .trim();
    let author = if cleaned.is_empty() {
        "未知作者".to_owned()
    } else {
        cleaned.to_owned()
    };
    (author, author_url)
}

fn extract_img_src_for_class(html: &str, target_class: &str) -> Option<String> {
    let mut cursor = 0;
    while let Some(rel) = html[cursor..].find("<img") {
        let start = cursor + rel;
        let Some(end_rel) = html[start..].find('>') else {
            break;
        };
        let tag = &html[start..start + end_rel + 1];
        if element_has_class(tag, target_class) {
            if let Some(src) = extract_attr(tag, "src") {
                return Some(decode_html_entities(src));
            }
        }
        cursor = start + end_rel + 1;
    }
    None
}

fn validate_https_url(raw: String) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("https://") && !trimmed.contains('"') && !trimmed.contains('<') {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

fn parse_rating_stars_from_url(url: &str) -> Option<u8> {
    let lower = url.to_ascii_lowercase();
    if lower.contains("not-yet") {
        return None;
    }
    for star in (1u8..=5).rev() {
        if lower.contains(&format!("{star}-star")) {
            return Some(star);
        }
    }
    None
}

fn extract_total_items(html: &str) -> Option<u32> {
    let text = extract_class_text(html, "workshopBrowsePagingInfo")?;
    // Match English "of 1,234,567 entries" or Chinese "共 1,234,567 项".
    let lower = text.to_ascii_lowercase();
    if let Some(pos) = lower.find(" of ") {
        if let Some(num) = parse_first_grouped_u32(&text[pos + 4..]) {
            return Some(num);
        }
    }
    if let Some(pos) = text.find('共') {
        if let Some(num) = parse_first_grouped_u32(&text[pos + '共'.len_utf8()..]) {
            return Some(num);
        }
    }
    None
}

fn extract_total_pages(html: &str) -> Option<u32> {
    let controls = extract_class_inner_html(html, "workshopBrowsePagingControls")?;
    let mut max_page = 0u32;
    let mut cursor = 0;
    while let Some(rel) = controls[cursor..].find("pagelink") {
        let pos = cursor + rel;
        let tag_start = controls[..pos].rfind('<').unwrap_or(pos);
        if let Some(open_end_rel) = controls[tag_start..].find('>') {
            let open_tag = &controls[tag_start..tag_start + open_end_rel + 1];
            if element_has_class(open_tag, "pagelink") {
                let text_start = tag_start + open_end_rel + 1;
                if let Some(close_rel) = controls[text_start..].find("</a>") {
                    let num_text = strip_html_tags(&controls[text_start..text_start + close_rel]);
                    if let Some(n) = parse_first_grouped_u32(&num_text) {
                        max_page = max_page.max(n);
                    }
                }
            }
            cursor = tag_start + open_end_rel + 1;
        } else {
            break;
        }
    }
    if max_page > 0 {
        Some(max_page)
    } else {
        None
    }
}

fn parse_first_grouped_u32(input: &str) -> Option<u32> {
    let mut started = false;
    let mut digits = String::new();
    for ch in input.chars() {
        if ch.is_ascii_digit() {
            started = true;
            digits.push(ch);
        } else if ch == ',' && started {
            continue;
        } else if started {
            break;
        }
    }
    digits.parse::<u32>().ok()
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';').filter(|&s| s <= 10) {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some("&".to_owned()),
                "lt" => Some("<".to_owned()),
                "gt" => Some(">".to_owned()),
                "quot" => Some("\"".to_owned()),
                "apos" | "#39" => Some("'".to_owned()),
                "nbsp" => Some(" ".to_owned()),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                }
                _ if entity.starts_with('#') => entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                _ => None,
            };
            if let Some(val) = decoded {
                out.push_str(&val);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn collapse_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => {
                let hi = b >> 4;
                let lo = b & 0x0F;
                let h = |n: u8| if n < 10 { (b'0' + n) as char } else { (b'A' + (n - 10)) as char };
                out.push('%');
                out.push(h(hi));
                out.push(h(lo));
            }
        }
    }
    out
}
