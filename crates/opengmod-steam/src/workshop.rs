use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, watch};
use uuid::Uuid;

use crate::auth::{AuthGate, BoxFuture};
use crate::error::{SteamError, SteamResult};

const PUBLISHED_FILE_DETAILS_URL: &str =
    "https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/";
const COLLECTION_DETAILS_URL: &str =
    "https://api.steampowered.com/ISteamRemoteStorage/GetCollectionDetails/v1/";

/// Metadata for a Steam Workshop item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkshopItem {
    pub published_file_id: u64,
    pub title: String,
    pub description: String,
    pub creator_steamid64: Option<String>,
    pub file_size: u64,
    pub preview_url: Option<String>,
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
    pub created_at_epoch_ms: u64,
    pub updated_at_epoch_ms: u64,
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
        _workshop_id: u64,
        _output_dir: &'a Path,
        _progress: mpsc::Sender<DownloadProgress>,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, SteamResult<PathBuf>> {
        Box::pin(async {
            Err(SteamError::NotImplemented(
                "native Steam CDN chunk download requires an authenticated CM session with depot decryption keys (enable feature `cm-client` or configure an ExternalToolBackend)".into(),
            ))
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
                let mut child = tokio::process::Command::new(&self.executable)
                    .args(&args)
                    .spawn()
                    .map_err(SteamError::Io)?;

                tokio::select! {
                    status = child.wait() => {
                        let status = status.map_err(SteamError::Io)?;
                        if status.success() {
                            Ok(output_dir.join(workshop_id.to_string()))
                        } else {
                            Err(SteamError::Protocol(format!(
                                "{} exited with status {}",
                                self.name(),
                                status
                            )))
                        }
                    }
                    _ = cancel.changed() => {
                        if *cancel.borrow() {
                            let _ = child.kill().await;
                            Err(SteamError::Cancelled)
                        } else {
                            let status = child.wait().await.map_err(SteamError::Io)?;
                            if status.success() {
                                Ok(output_dir.join(workshop_id.to_string()))
                            } else {
                                Err(SteamError::Protocol(format!(
                                    "{} exited with status {}",
                                    self.name(),
                                    status
                                )))
                            }
                        }
                    }
                }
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
    http: reqwest::Client,
    backend: Arc<dyn WorkshopBackend>,
    queue: DownloadQueue,
}

impl WorkshopClient {
    pub fn new(
        auth: AuthGate,
        http: reqwest::Client,
        backend: Arc<dyn WorkshopBackend>,
    ) -> Self {
        Self {
            auth,
            http,
            backend,
            queue: DownloadQueue::new(),
        }
    }

    pub fn backend_name(&self) -> &str {
        self.backend.name()
    }

    pub fn queue(&self) -> &DownloadQueue {
        &self.queue
    }

    /// Fetch Workshop item details from Steam Web API (account-gated).
    pub async fn get_item_info(&self, workshop_id: u64) -> SteamResult<WorkshopItem> {
        self.auth.require_session()?;
        fetch_published_file_details(&self.http, workshop_id).await
    }

    /// Fetch Workshop collection details from Steam Web API (account-gated).
    pub async fn get_collection_info(&self, collection_id: u64) -> SteamResult<WorkshopCollection> {
        self.auth.require_session()?;
        fetch_collection_details(&self.http, collection_id).await
    }

    /// Enqueue a download task (account-gated). Spawns a worker if inside a tokio runtime.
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
        let (task, cancel_rx) = self.queue.enqueue(workshop_id, title, output_dir.clone());

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let client = self.clone();
            let task_id = task.task_id.clone();
            handle.spawn(async move {
                client
                    .execute_task(task_id, workshop_id, output_dir, cancel_rx)
                    .await;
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
        cancel_rx: watch::Receiver<bool>,
    ) {
        self.queue.update_progress(&task_id, 0, 0);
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

        let result = self
            .backend
            .download(workshop_id, &output_dir, progress_tx, cancel_rx)
            .await;
        let _ = forwarder.await;

        match result {
            Ok(path) => self.queue.mark_completed(&task_id, path),
            Err(SteamError::Cancelled) => {
                let _ = self.queue.cancel(&task_id);
            }
            Err(err) => self.queue.mark_failed(&task_id, err.to_string()),
        }
    }

    pub fn list_downloads(&self) -> Vec<DownloadTask> {
        self.queue.list()
    }

    pub fn cancel_download(&self, task_id: &str) -> SteamResult<DownloadTask> {
        self.queue.cancel(task_id)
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
        .map_err(|err| SteamError::Network(err.to_string()))?;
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
    let published_file_id = parse_u64_field(details.get("publishedfileid"))
        .ok_or_else(|| SteamError::Protocol("missing publishedfileid".into()))?;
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

    Ok(WorkshopItem {
        published_file_id,
        title,
        description,
        creator_steamid64,
        file_size,
        preview_url,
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
        .map_err(|err| SteamError::Network(err.to_string()))?;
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
