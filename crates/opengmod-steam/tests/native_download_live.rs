#![cfg(feature = "cm-client")]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use opengmod_steam::native::{
    anonymous_cm_provider, download_native_workshop_item, NativeDownloadRuntime,
};
use opengmod_steam::proxy::SharedHttpClient;
use opengmod_steam::workshop::{
    fetch_published_file_details_batch, fetch_workshop_browse, DownloadProgress,
    WorkshopBrowseQuery, WorkshopBrowseSort, WorkshopItem,
};
use opengmod_steam::{build_http_client, SteamLogger};
use sha1::{Digest, Sha1};
use tempfile::tempdir;
use tokio::sync::{mpsc, watch};

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn sha1_file_hex(path: &Path) -> String {
    let mut file = std::fs::File::open(path).expect("open downloaded file");
    let mut hasher = Sha1::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        use std::io::Read;
        let n = file.read(&mut buf).expect("read downloaded file");
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
}

fn print_logs(logger: &SteamLogger) {
    println!("--- steam logs ---");
    for entry in logger.entries() {
        println!("[{}] {}: {}", entry.level, entry.scope, entry.message);
    }
}

async fn fetch_details_with_retry(
    http: &reqwest::Client,
    ids: &[u64],
) -> opengmod_steam::SteamResult<Vec<WorkshopItem>> {
    // api.steampowered.com connectivity from mainland hosts is intermittent;
    // retry a few times before treating the failure as a real blocker.
    let mut last_err = None;
    for attempt in 1..=5u32 {
        match fetch_published_file_details_batch(http, ids).await {
            Ok(items) => return Ok(items),
            Err(err) => {
                println!("details attempt {attempt} failed: {err}");
                last_err = Some(err);
            }
        }
    }
    Err(last_err.expect("at least one attempt"))
}

async fn pick_small_item(http: &reqwest::Client) -> WorkshopItem {
    if let Ok(raw) = std::env::var("OPGM_LIVE_WORKSHOP_ID") {
        if let Ok(id) = raw.trim().parse::<u64>() {
            let hcontent = std::env::var("OPGM_LIVE_HCONTENT_FILE")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok());
            let file_size = std::env::var("OPGM_LIVE_FILE_SIZE")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok());
            if let (Some(hcontent_file), Some(file_size)) = (hcontent, file_size) {
                println!("using item metadata from environment for id={id}");
                return WorkshopItem {
                    published_file_id: id,
                    title: std::env::var("OPGM_LIVE_TITLE").unwrap_or_default(),
                    description: String::new(),
                    creator_steamid64: None,
                    file_size,
                    preview_url: None,
                    file_url: None,
                    hcontent_file,
                    tags: Vec::new(),
                    required_items: Vec::new(),
                    consumer_app_id: Some(4000),
                    time_updated: None,
                };
            }
            let items = fetch_details_with_retry(http, &[id])
                .await
                .expect("fetch details for OPGM_LIVE_WORKSHOP_ID");
            return items
                .into_iter()
                .next()
                .expect("OPGM_LIVE_WORKSHOP_ID returned no details");
        }
    }

    let mut candidates: Vec<WorkshopItem> = Vec::new();
    for page in 1..=2u32 {
        let query = WorkshopBrowseQuery {
            sort: WorkshopBrowseSort::MostRecent,
            page,
            ..Default::default()
        };
        match fetch_workshop_browse(http, &query, None).await {
            Ok(result) => {
                let ids: Vec<u64> = result.items.iter().map(|item| item.id).collect();
                if ids.is_empty() {
                    continue;
                }
                if let Ok(details) = fetch_details_with_retry(http, &ids).await {
                    candidates.extend(details);
                }
            }
            Err(err) => {
                println!("browse page {page} failed while picking a live item: {err}");
            }
        }
    }

    let is_small_candidate = |item: &WorkshopItem| {
        item.consumer_app_id == Some(4000)
            && item.hcontent_file > 0
            && item.file_size > 0
            && item.file_size <= 8 * 1024 * 1024
    };
    if let Some(item) = candidates
        .iter()
        .filter(|item| is_small_candidate(item))
        .min_by_key(|item| item.file_size)
        .cloned()
    {
        return item;
    }

    // steamcommunity.com may be unreachable from this host; fall back to the
    // Steam Web API collection/details endpoints which live on api.steampowered.com.
    for collection_id in [2116659934u64] {
        match opengmod_steam::workshop::fetch_collection_details(http, collection_id).await {
            Ok(collection) if !collection.children.is_empty() => {
                if let Ok(details) = fetch_details_with_retry(http, &collection.children).await {
                    candidates.extend(details);
                }
            }
            Ok(_) => {}
            Err(err) => println!("collection {collection_id} lookup failed: {err}"),
        }
    }

    candidates
        .into_iter()
        .filter(|item| is_small_candidate(item))
        .min_by_key(|item| item.file_size)
        .expect("no small public GMod workshop item with hcontent_file found; set OPGM_LIVE_WORKSHOP_ID")
}

#[tokio::test]
#[ignore = "requires real Steam network + CM access; run with -- --ignored --nocapture"]
async fn live_native_download_small_workshop_item() {
    let http = build_http_client().expect("build HTTP client");
    let item = pick_small_item(&http).await;
    println!(
        "live target: id={} title={:?} file_size={} hcontent_file={} consumer_app_id={:?}",
        item.published_file_id,
        item.title,
        item.file_size,
        item.hcontent_file,
        item.consumer_app_id
    );

    let out_root = tempdir().expect("tempdir");
    let output_dir = out_root
        .path()
        .join("content")
        .join("workshop")
        .join("4000")
        .join(item.published_file_id.to_string());

    let logger = SteamLogger::default();

    // Exercise the real anonymous CM provider so a failure report shows
    // whether CM itself was reachable.
    let base_provider = anonymous_cm_provider();
    let mut preflight = Ok(None);
    if let Ok(ws_env) = std::env::var("OPGM_LIVE_CM_WS") {
        let ws: Vec<String> = ws_env
            .split(',')
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .collect();
        if !ws.is_empty() {
            let tcp = vec!["127.0.0.1:27017".parse().expect("dummy tcp addr")];
            match steam_vent::ServerList::new(tcp, ws) {
                Ok(list) => {
                    match tokio::time::timeout(
                        Duration::from_secs(10),
                        steam_vent::Connection::anonymous(&list),
                    )
                    .await
                    {
                        Ok(Ok(conn)) => preflight = Ok(Some(conn)),
                        Ok(Err(err)) => println!("OPGM_LIVE_CM_WS connect failed: {err}"),
                        Err(_) => println!("OPGM_LIVE_CM_WS connect timed out"),
                    }
                }
                Err(err) => println!("OPGM_LIVE_CM_WS list build failed: {err}"),
            }
        }
    }
    if !matches!(preflight, Ok(Some(_))) {
        for attempt in 1..=3u32 {
            preflight = tokio::time::timeout(Duration::from_secs(30), base_provider()).await;
            if matches!(preflight, Ok(Some(_))) {
                break;
            }
            println!("anonymous CM provider attempt {attempt} did not connect: {:?}", preflight.as_ref().map(|v| v.is_some()).map_err(|_| "timeout"));
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
    let provider = match preflight {
        Ok(Some(conn)) => {
            println!(
                "anonymous CM connected: cell_id={} steamid64={}",
                conn.cell_id(),
                u64::from(conn.steam_id())
            );
            let conn = conn.clone();
            Arc::new(move || -> opengmod_steam::auth::BoxFuture<'static, Option<steam_vent::Connection>> {
                let conn = conn.clone();
                Box::pin(async move { Some(conn) })
            })
        }
        Ok(None) => {
            println!("anonymous CM provider returned no connection");
            base_provider
        }
        Err(_) => {
            println!("anonymous CM provider timed out after 30s");
            base_provider
        }
    };
    let runtime = NativeDownloadRuntime::new(
        SharedHttpClient::new(http.clone(), None),
        logger.clone(),
        Arc::new(RwLock::new(Some(provider))),
    );

    let (progress_tx, mut progress_rx) = mpsc::channel::<DownloadProgress>(64);
    let progress_seen = Arc::new(AtomicU64::new(0));
    let progress_seen_task = progress_seen.clone();
    let progress_printer = tokio::spawn(async move {
        let mut last_reported = 0u64;
        while let Some(update) = progress_rx.recv().await {
            progress_seen_task.store(update.bytes_downloaded.max(update.total_bytes), Ordering::SeqCst);
            if update.bytes_downloaded == 0
                || update.bytes_downloaded == update.total_bytes
                || update.bytes_downloaded >= last_reported.saturating_add(update.total_bytes / 4).max(1)
            {
                println!(
                    "progress: {}/{} bytes",
                    update.bytes_downloaded, update.total_bytes
                );
                last_reported = update.bytes_downloaded;
            }
        }
    });
    let (cancel_tx, cancel_rx) = watch::channel(false);

    let started = Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(240),
        download_native_workshop_item(
            &runtime,
            &item,
            &output_dir,
            progress_tx,
            cancel_rx,
        ),
    )
    .await;
    let elapsed = started.elapsed();
    let _ = cancel_tx.send(false);
    let _ = progress_printer.await;

    match result {
        Ok(Ok(path)) => {
            let mut files = Vec::new();
            collect_files(&path, &mut files);
            files.sort();
            let mut total = 0u64;
            println!(
                "LIVE DOWNLOAD OK item={} elapsed_ms={} output={} files={}",
                item.published_file_id,
                elapsed.as_millis(),
                path.display(),
                files.len()
            );
            for file in &files {
                let len = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
                total += len;
                let relative = file.strip_prefix(&path).unwrap_or(file);
                println!(
                    "  file={} size={} sha1={}",
                    relative.display(),
                    len,
                    sha1_file_hex(file)
                );
            }
            println!("LIVE DOWNLOAD TOTAL BYTES={total}");
            print_logs(&logger);
            assert!(!files.is_empty(), "download produced no files");
            assert!(total > 0, "download produced zero-byte output");
        }
        Ok(Err(err)) => {
            println!(
                "LIVE DOWNLOAD FAILED item={} elapsed_ms={} error={err} code={}",
                item.published_file_id,
                elapsed.as_millis(),
                err.code()
            );
            print_logs(&logger);
            panic!("live native download failed: {err}");
        }
        Err(_) => {
            println!(
                "LIVE DOWNLOAD TIMED OUT item={} elapsed_ms={}",
                item.published_file_id,
                elapsed.as_millis()
            );
            print_logs(&logger);
            panic!("live native download timed out");
        }
    }
}
