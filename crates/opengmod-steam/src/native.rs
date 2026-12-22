//! Native Steam Workshop depot download over CM + CDN (no SteamCMD).
//!
//! Protocol chain:
//! 1. Fresh `GetPublishedFileDetails` gives `consumer_app_id`, `hcontent_file`
//!    (manifest id) and optional legacy HTTPS `file_url`.
//! 2. CM job `CMsgClientGetDepotDecryptionKey` fetches the 32-byte depot key
//!    (response body `eresult` must be OK).
//! 3. CM service `ContentServerDirectory.GetServersForSteamPipe#1` yields CDN
//!    nodes (Web API fallback).
//! 4. CM service `ContentServerDirectory.GetManifestRequestCode#1` yields a
//!    short-lived request code; the manifest ZIP is fetched from the CDN,
//!    unpacked and parsed from its binary segments.
//! 5. File names (when encrypted) and chunks are AES-256 decrypted with the
//!    depot key; chunks may be wrapped in VZip, VZstd or ZIP containers.
//! 6. Files are assembled in a staging directory, verified (Adler32 with
//!    initial value 0, chunk SHA-1, file `sha_content`), then moved into place.
//!
//! Security invariants:
//! - Never log depot keys, tokens, or credentials. Only stage names, app/depot/
//!   manifest ids, CDN host names, HTTP status, EResult and chunk SHA-1 are logged.
//! - Never treat encrypted manifest names as plaintext paths when no key exists.
//! - Never leave a partial directory marked as completed.
//! - Manifest signature segments are parsed around, NOT verified.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use aes::cipher::generic_array::GenericArray;
use aes::cipher::{block_padding::Pkcs7, BlockDecrypt, BlockDecryptMut, KeyInit, KeyIvInit};
use aes::Aes256;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use protobuf::Message;
use sha1::{Digest, Sha1};
use steam_vent::{Connection, ConnectionTrait};
use steam_vent_proto_steam::content_manifest::content_manifest_payload::file_mapping::ChunkData;
use steam_vent_proto_steam::content_manifest::{ContentManifestMetadata, ContentManifestPayload};
use steam_vent_proto_steam::steammessages_clientserver_2::{
    CMsgClientGetDepotDecryptionKey, CMsgClientGetDepotDecryptionKeyResponse,
};
use steam_vent_proto_steam::steammessages_contentsystem_steamclient::{
    CContentServerDirectory_GetCDNAuthToken_Request,
    CContentServerDirectory_GetManifestRequestCode_Request,
    CContentServerDirectory_GetServersForSteamPipe_Request, CContentServerDirectory_ServerInfo,
};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::auth::{BoxFuture, GARRYSMOD_APP_ID};
use crate::error::{SteamError, SteamResult};
use crate::log::SteamLogger;
use crate::proxy::{format_error_chain, SharedHttpClient};
use crate::workshop::{DownloadProgress, WorkshopItem};

pub const GARRYSMOD_DEPOT_ID: u32 = GARRYSMOD_APP_ID;

const MAGIC_MANIFEST_PAYLOAD: u32 = 0x71F6_17D0;
const MAGIC_MANIFEST_METADATA: u32 = 0x1F48_12BE;
const MAGIC_MANIFEST_SIGNATURE: u32 = 0x1B81_B817;
const MAGIC_MANIFEST_END: u32 = 0x32C4_15AB;

const MAX_MANIFEST_ZIP_BYTES: usize = 64 * 1024 * 1024;
const MAX_MANIFEST_RAW_BYTES: usize = 64 * 1024 * 1024;
const MAX_CHUNK_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_CHUNK_DECODED_BYTES: usize = 256 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;
const MAX_MANIFEST_FILES: usize = 100_000;
const MAX_MANIFEST_SINGLE_FILE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_MANIFEST_TOTAL_BYTES: u64 = 32 * 1024 * 1024 * 1024;
const MAX_MANIFEST_CHUNKS: usize = 500_000;
const CHUNK_CONCURRENCY: usize = 4;
const MAX_CDN_REDIRECTS: usize = 3;
const CM_JOB_TIMEOUT: Duration = Duration::from_secs(30);
const MANIFEST_HTTP_TIMEOUT: Duration = Duration::from_secs(60);
const CHUNK_HTTP_TIMEOUT: Duration = Duration::from_secs(120);
const CDN_SERVERS_WEB_TIMEOUT: Duration = Duration::from_secs(20);
const CDN_SERVER_LIMIT: u32 = 20;
const CDN_SERVERS_WEB_URL: &str =
    "https://api.steampowered.com/IContentServerDirectoryService/GetServersForSteamPipe/v1/";
const FLAG_DIRECTORY: u32 = 64;

/// Lazily resolves the active Steam CM connection.
pub type CmConnectionProvider =
    Arc<dyn Fn() -> BoxFuture<'static, Option<Connection>> + Send + Sync>;

/// Runtime context required by the native depot CDN downloader.
#[derive(Clone)]
pub struct NativeDownloadRuntime {
    pub shared_http: SharedHttpClient,
    pub logger: SteamLogger,
    pub cm_provider: Arc<RwLock<Option<CmConnectionProvider>>>,
    pub app_id: u32,
    /// Depot id used for manifest/chunk URLs; defaults to Garry's Mod (4000).
    pub depot_id: u32,
}

impl NativeDownloadRuntime {
    pub fn new(
        shared_http: SharedHttpClient,
        logger: SteamLogger,
        cm_provider: Arc<RwLock<Option<CmConnectionProvider>>>,
    ) -> Self {
        Self {
            shared_http,
            logger,
            cm_provider,
            app_id: GARRYSMOD_APP_ID,
            depot_id: GARRYSMOD_DEPOT_ID,
        }
    }

    /// Override the depot id (defaults to `GARRYSMOD_APP_ID`).
    pub fn with_depot_id(mut self, depot_id: u32) -> Self {
        self.depot_id = depot_id;
        self
    }
}

/// Standalone provider that opens an anonymous Steam CM connection on demand.
///
/// Only used when `NativeCdnBackend::download` is invoked directly without a
/// configured authenticated backend. Whether Steam grants depot keys to
/// anonymous sessions is decided by Steam; denials are reported honestly.
pub fn anonymous_cm_provider() -> CmConnectionProvider {
    Arc::new(|| -> BoxFuture<'static, Option<Connection>> {
        Box::pin(async {
            // Discovery lives on api.steampowered.com, which is intermittent on
            // some networks; retry once within a bounded total budget.
            let mut list = None;
            for attempt in 0..3u32 {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                if let Ok(Ok(discovered)) =
                    tokio::time::timeout(Duration::from_secs(3), steam_vent::ServerList::discover())
                        .await
                {
                    list = Some(discovered);
                    break;
                }
            }
            let list = list?;
            let tcp = list.tcp_servers();
            let ws = prioritize_ws_endpoints(list.ws_servers());
            let attempts = ws.len().min(4);
            for attempt in 0..attempts {
                let mut rotated = ws.clone();
                rotated.rotate_left(attempt);
                let Ok(candidate) = steam_vent::ServerList::new(tcp.clone(), rotated) else {
                    continue;
                };
                if let Ok(Ok(connection)) =
                    tokio::time::timeout(Duration::from_secs(4), Connection::anonymous(&candidate))
                        .await
                {
                    return Some(connection);
                }
            }
            None
        })
    })
}

/// Put nearby-region CM websocket endpoints first and deduplicate, keeping the
/// original order inside each group. Unreachable regional endpoints otherwise
/// hang the single-shot anonymous connection attempt.
fn prioritize_ws_endpoints(ws: Vec<String>) -> Vec<String> {
    let mut unique: Vec<String> = Vec::new();
    for endpoint in ws {
        if !unique.contains(&endpoint) {
            unique.push(endpoint);
        }
    }
    unique.sort_by_key(|endpoint| {
        let lower = endpoint.to_ascii_lowercase();
        if lower.contains("hkg") || lower.contains("sgp") {
            0
        } else if lower.contains("tyo") {
            1
        } else {
            2
        }
    });
    unique
}

/// A single Steam CDN server candidate.
#[derive(Debug, Clone, PartialEq)]
pub struct CdnServer {
    pub server_type: String,
    pub host: String,
    pub vhost: String,
    pub https_support: String,
    pub weighted_load: f32,
    pub allowed_app_ids: Vec<u32>,
}

impl CdnServer {
    pub fn from_proto(info: &CContentServerDirectory_ServerInfo) -> Option<Self> {
        let host = info.host.clone().unwrap_or_default();
        let vhost = info.vhost.clone().unwrap_or_default();
        Some(Self {
            server_type: info.type_.clone().unwrap_or_default(),
            host,
            vhost,
            https_support: info.https_support.clone().unwrap_or_default(),
            weighted_load: info.weighted_load.unwrap_or(0.0),
            allowed_app_ids: info.allowed_app_ids.clone(),
        })
    }

    pub fn from_json(value: &serde_json::Value) -> Option<Self> {
        let server_type = value
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let host = value
            .get("host")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let vhost = value
            .get("vhost")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let https_support = value
            .get("https_support")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let weighted_load_raw = value
            .get("weighted_load")
            .and_then(|v| v.as_f64())
            .or_else(|| {
                value
                    .get("weighted_load")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse::<f64>().ok())
            })
            .unwrap_or(0.0);
        let weighted_load = if weighted_load_raw.is_finite() {
            weighted_load_raw as f32
        } else {
            f32::MAX
        };
        let allowed_app_ids = value
            .get("allowed_app_ids")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| {
                        v.as_u64()
                            .map(|n| n as u32)
                            .or_else(|| v.as_str().and_then(|s| s.parse::<u32>().ok()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            server_type,
            host,
            vhost,
            https_support,
            weighted_load,
            allowed_app_ids,
        })
    }

    pub fn scheme(&self) -> &'static str {
        match self.https_support.to_ascii_lowercase().as_str() {
            "mandatory" | "optional" => "https",
            _ => "http",
        }
    }

    /// Host used in CDN URLs: prefer `vhost`, fall back to `host` (port stripped).
    pub fn endpoint_host(&self) -> &str {
        let vhost = self.vhost.trim();
        if !vhost.is_empty() {
            return vhost;
        }
        let host = self.host.trim();
        host.split(':').next().unwrap_or(host)
    }
}

fn is_valid_cdn_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 255 {
        return false;
    }
    host.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b':' || b == b'_')
}

/// Keep CDN/SteamCache nodes that may serve `app_id`, sorted by weighted load.
pub fn select_cdn_servers(servers: Vec<CdnServer>, app_id: u32) -> Vec<CdnServer> {
    let mut out: Vec<CdnServer> = servers
        .into_iter()
        .filter(|server| {
            let kind_ok = server.server_type.eq_ignore_ascii_case("CDN")
                || server.server_type.eq_ignore_ascii_case("SteamCache");
            let app_ok =
                server.allowed_app_ids.is_empty() || server.allowed_app_ids.contains(&app_id);
            kind_ok && app_ok && is_valid_cdn_host(server.endpoint_host())
        })
        .collect();
    out.sort_by(|a, b| {
        a.weighted_load
            .partial_cmp(&b.weighted_load)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// Build the manifest URL. The trailing request-code segment is omitted when
/// no code was issued.
pub fn build_manifest_url(
    server: &CdnServer,
    depot_id: u32,
    manifest_id: u64,
    request_code: Option<u64>,
) -> String {
    let base = format!(
        "{}://{}/depot/{}/manifest/{}/5",
        server.scheme(),
        server.endpoint_host(),
        depot_id,
        manifest_id
    );
    match request_code.filter(|code| *code != 0) {
        Some(code) => format!("{base}/{code}"),
        None => base,
    }
}

/// Build the depot chunk URL for a lowercase hex SHA-1.
pub fn build_chunk_url(server: &CdnServer, depot_id: u32, sha1_hex_lower: &str) -> String {
    format!(
        "{}://{}/depot/{}/chunk/{}",
        server.scheme(),
        server.endpoint_host(),
        depot_id,
        sha1_hex_lower
    )
}

// ---------------------------------------------------------------------------
// Manifest container (ZIP) and segmented binary parsing
// ---------------------------------------------------------------------------

/// Parsed depot manifest. The signature segment is noted but NOT verified.
#[derive(Debug, Clone, Default)]
pub struct ParsedManifest {
    pub payload: ContentManifestPayload,
    pub metadata: ContentManifestMetadata,
    pub signature_present: bool,
}

/// Parse the segmented manifest binary: `u32 magic + u32 len + protobuf`.
pub fn parse_manifest_segments(bytes: &[u8]) -> SteamResult<ParsedManifest> {
    let mut offset = 0usize;
    let mut payload: Option<ContentManifestPayload> = None;
    let mut metadata: Option<ContentManifestMetadata> = None;
    let mut signature_present = false;
    let mut saw_end = false;

    while offset < bytes.len() {
        if offset + 4 > bytes.len() {
            return Err(SteamError::Protocol(
                "truncated depot manifest segment magic".into(),
            ));
        }
        let magic = u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]);
        offset += 4;
        // The end marker is a bare magic value with no length field.
        if magic == MAGIC_MANIFEST_END {
            saw_end = true;
            break;
        }
        if offset + 4 > bytes.len() {
            return Err(SteamError::Protocol(
                "truncated depot manifest segment length".into(),
            ));
        }
        let len = u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        offset += 4;
        if len > bytes.len() - offset {
            return Err(SteamError::Protocol(format!(
                "depot manifest segment 0x{magic:08X} length {len} exceeds payload bounds"
            )));
        }
        let body = &bytes[offset..offset + len];
        offset += len;
        match magic {
            MAGIC_MANIFEST_PAYLOAD => {
                let parsed = ContentManifestPayload::parse_from_bytes(body).map_err(|err| {
                    SteamError::Protocol(format!("depot manifest payload parse failed: {err}"))
                })?;
                payload = Some(parsed);
            }
            MAGIC_MANIFEST_METADATA => {
                let parsed = ContentManifestMetadata::parse_from_bytes(body).map_err(|err| {
                    SteamError::Protocol(format!("depot manifest metadata parse failed: {err}"))
                })?;
                metadata = Some(parsed);
            }
            MAGIC_MANIFEST_SIGNATURE => {
                signature_present = true;
            }
            other => {
                return Err(SteamError::Protocol(format!(
                    "unknown depot manifest segment magic 0x{other:08X}"
                )));
            }
        }
    }

    if !saw_end {
        return Err(SteamError::Protocol(
            "depot manifest is missing its end segment".into(),
        ));
    }
    let payload = payload
        .ok_or_else(|| SteamError::Protocol("depot manifest has no payload segment".into()))?;
    let metadata = metadata
        .ok_or_else(|| SteamError::Protocol("depot manifest has no metadata segment".into()))?;
    Ok(ParsedManifest {
        payload,
        metadata,
        signature_present,
    })
}

/// Check that the manifest belongs to the expected depot and manifest id.
pub fn validate_manifest_metadata(
    metadata: &ContentManifestMetadata,
    depot_id: u32,
    manifest_id: u64,
) -> SteamResult<()> {
    if metadata.depot_id() != depot_id {
        return Err(SteamError::Protocol(format!(
            "manifest depot_id mismatch: expected {depot_id}, got {}",
            metadata.depot_id()
        )));
    }
    if metadata.gid_manifest() != manifest_id {
        return Err(SteamError::Protocol(format!(
            "manifest gid mismatch: expected {manifest_id}, got {}",
            metadata.gid_manifest()
        )));
    }
    Ok(())
}

fn read_u16(zip: &[u8], offset: usize) -> SteamResult<u16> {
    let bytes = zip
        .get(offset..offset + 2)
        .ok_or_else(|| SteamError::Protocol("truncated ZIP structure".into()))?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(zip: &[u8], offset: usize) -> SteamResult<u32> {
    let bytes = zip
        .get(offset..offset + 4)
        .ok_or_else(|| SteamError::Protocol("truncated ZIP structure".into()))?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_u64(zip: &[u8], offset: usize) -> SteamResult<u64> {
    let bytes = zip
        .get(offset..offset + 8)
        .ok_or_else(|| SteamError::Protocol("truncated ZIP structure".into()))?;
    let arr: [u8; 8] = bytes
        .try_into()
        .map_err(|_| SteamError::Protocol("truncated ZIP structure".into()))?;
    Ok(u64::from_le_bytes(arr))
}

fn parse_zip_eocd(zip: &[u8]) -> SteamResult<(u64, u64, u64)> {
    if zip.len() < 22 {
        return Err(SteamError::Protocol("ZIP container is too short".into()));
    }
    let min_pos = zip.len().saturating_sub(22 + 0xFFFF);
    let mut pos = zip.len() - 22;
    let mut eocd = None;
    loop {
        if &zip[pos..pos + 4] == b"PK\x05\x06" {
            eocd = Some(pos);
            break;
        }
        if pos == min_pos {
            break;
        }
        pos -= 1;
    }
    let eocd = eocd.ok_or_else(|| SteamError::Protocol("ZIP end record not found".into()))?;
    let mut total_entries = read_u16(zip, eocd + 10)? as u64;
    let mut cd_size = read_u32(zip, eocd + 12)? as u64;
    let mut cd_offset = read_u32(zip, eocd + 16)? as u64;

    if total_entries == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
        if eocd >= 20 && &zip[eocd - 20..eocd - 16] == b"PK\x06\x07" {
            let z64_offset = read_u64(zip, eocd - 20 + 8)? as usize;
            let z64_end = z64_offset.checked_add(56);
            if z64_end.is_some_and(|end| end <= zip.len())
                && z64_offset.checked_add(4).is_some_and(|end| end <= zip.len())
                && &zip[z64_offset..z64_offset + 4] == b"PK\x06\x06"
            {
                total_entries = read_u64(zip, z64_offset + 32)?;
                cd_size = read_u64(zip, z64_offset + 40)?;
                cd_offset = read_u64(zip, z64_offset + 48)?;
            }
        }
    }
    if cd_offset > zip.len() as u64 || cd_size > zip.len() as u64 {
        return Err(SteamError::Protocol(
            "ZIP central directory is out of bounds".into(),
        ));
    }
    Ok((cd_offset, cd_size, total_entries))
}

/// Minimal ZIP reader used for depot manifests and ZIP-wrapped chunks.
///
/// Supports stored (method 0) and deflate (method 8) first-entry extraction,
/// data descriptors (sizes taken from the central directory) and ZIP64
/// extended sizes/offsets.
pub fn unzip_first_entry(zip: &[u8], max_output: usize) -> SteamResult<Vec<u8>> {
    let (cd_offset_u64, _cd_size, total_entries) = parse_zip_eocd(zip)?;
    if total_entries == 0 {
        return Err(SteamError::Protocol("ZIP container has no entries".into()));
    }
    let cd_offset = cd_offset_u64 as usize;
    if cd_offset.checked_add(46).is_none_or(|end| end > zip.len())
        || &zip[cd_offset..cd_offset + 4] != b"PK\x01\x02"
    {
        return Err(SteamError::Protocol(
            "ZIP central directory entry is missing".into(),
        ));
    }
    let method = read_u16(zip, cd_offset + 10)?;
    let mut compressed_size = read_u32(zip, cd_offset + 20)? as u64;
    let mut uncompressed_size = read_u32(zip, cd_offset + 24)? as u64;
    let name_len = read_u16(zip, cd_offset + 28)? as usize;
    let extra_len = read_u16(zip, cd_offset + 30)? as usize;
    let mut local_offset = read_u32(zip, cd_offset + 42)? as u64;

    let extra_start = cd_offset
        .checked_add(46)
        .and_then(|v| v.checked_add(name_len))
        .ok_or_else(|| SteamError::Protocol("ZIP central directory overflows".into()))?;
    let extra_end = extra_start
        .checked_add(extra_len)
        .ok_or_else(|| SteamError::Protocol("ZIP extra field overflows".into()))?;
    if extra_end > zip.len() {
        return Err(SteamError::Protocol(
            "ZIP central directory extra field is out of bounds".into(),
        ));
    }
    if uncompressed_size == 0xFFFF_FFFF
        || compressed_size == 0xFFFF_FFFF
        || local_offset == 0xFFFF_FFFF
    {
        let mut cursor = extra_start;
        while cursor + 4 <= extra_end {
            let header_id = read_u16(zip, cursor)?;
            let field_len = read_u16(zip, cursor + 2)? as usize;
            cursor += 4;
            let field_end = cursor
                .checked_add(field_len)
                .ok_or_else(|| SteamError::Protocol("ZIP extra field overflows".into()))?;
            if field_end > extra_end {
                break;
            }
            if header_id == 0x0001 {
                let mut field_cursor = cursor;
                if uncompressed_size == 0xFFFF_FFFF && field_cursor + 8 <= field_end {
                    uncompressed_size = read_u64(zip, field_cursor)?;
                    field_cursor += 8;
                }
                if compressed_size == 0xFFFF_FFFF && field_cursor + 8 <= field_end {
                    compressed_size = read_u64(zip, field_cursor)?;
                    field_cursor += 8;
                }
                if local_offset == 0xFFFF_FFFF && field_cursor + 8 <= field_end {
                    local_offset = read_u64(zip, field_cursor)?;
                }
                break;
            }
            cursor = field_end;
        }
    }

    let local = local_offset as usize;
    if local.checked_add(30).is_none_or(|end| end > zip.len())
        || &zip[local..local + 4] != b"PK\x03\x04"
    {
        return Err(SteamError::Protocol(
            "ZIP local file header is missing".into(),
        ));
    }
    let local_name_len = read_u16(zip, local + 26)? as usize;
    let local_extra_len = read_u16(zip, local + 28)? as usize;
    let data_start = local
        .checked_add(30)
        .and_then(|v| v.checked_add(local_name_len))
        .and_then(|v| v.checked_add(local_extra_len))
        .ok_or_else(|| SteamError::Protocol("ZIP local header overflows".into()))?;
    let data_end = data_start
        .checked_add(compressed_size as usize)
        .ok_or_else(|| SteamError::Protocol("ZIP entry size overflows".into()))?;
    if data_end > zip.len() {
        return Err(SteamError::Protocol(
            "ZIP entry data is out of bounds".into(),
        ));
    }
    let compressed = &zip[data_start..data_end];

    match method {
        0 => {
            if uncompressed_size as usize != compressed.len() {
                return Err(SteamError::Protocol(
                    "stored ZIP entry size mismatch".into(),
                ));
            }
            if compressed.len() > max_output {
                return Err(SteamError::Protocol(format!(
                    "ZIP entry exceeds {max_output} bytes"
                )));
            }
            Ok(compressed.to_vec())
        }
        8 => {
            let mut decoder = flate2::read::DeflateDecoder::new(compressed);
            let mut out = Vec::new();
            (&mut decoder)
                .take(max_output as u64 + 1)
                .read_to_end(&mut out)
                .map_err(|err| SteamError::Protocol(format!("ZIP deflate decode failed: {err}")))?;
            if out.len() > max_output {
                return Err(SteamError::Protocol(format!(
                    "ZIP entry exceeds {max_output} bytes"
                )));
            }
            Ok(out)
        }
        other => Err(SteamError::Unsupported(format!(
            "ZIP compression method {other} is not supported"
        ))),
    }
}

// ---------------------------------------------------------------------------
// AES-256 depot crypto
// ---------------------------------------------------------------------------

fn ensure_depot_key(depot_key: &[u8]) -> SteamResult<()> {
    if depot_key.len() != 32 {
        return Err(SteamError::Protocol(format!(
            "depot key must be 32 bytes (got {})",
            depot_key.len()
        )));
    }
    Ok(())
}

fn aes256_ecb_decrypt_block(depot_key: &[u8], block: &mut [u8; 16]) -> SteamResult<()> {
    ensure_depot_key(depot_key)?;
    let cipher = Aes256::new(GenericArray::from_slice(depot_key));
    let mut ga = *GenericArray::from_slice(block);
    cipher.decrypt_block(&mut ga);
    block.copy_from_slice(&ga);
    Ok(())
}

/// AES-256-CBC decrypt with PKCS7 padding.
pub fn aes256_cbc_decrypt_pkcs7(
    depot_key: &[u8],
    iv: &[u8; 16],
    ciphertext: &[u8],
) -> SteamResult<Vec<u8>> {
    ensure_depot_key(depot_key)?;
    if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
        return Err(SteamError::Protocol(format!(
            "AES-CBC ciphertext length {} is not a positive multiple of 16",
            ciphertext.len()
        )));
    }
    let mut buf = ciphertext.to_vec();
    let plain_len = {
        let decryptor =
            cbc::Decryptor::<Aes256>::new(GenericArray::from_slice(depot_key), iv.into());
        let plain = decryptor
            .decrypt_padded_mut::<Pkcs7>(&mut buf)
            .map_err(|_| SteamError::Protocol("AES-256-CBC PKCS7 unpad failed".into()))?;
        plain.len()
    };
    buf.truncate(plain_len);
    Ok(buf)
}

/// Decrypt a depot-encrypted blob: first 16 bytes are AES-256-ECB(IV), the
/// rest is AES-256-CBC + PKCS7.
pub fn decrypt_depot_payload(depot_key: &[u8], data: &[u8]) -> SteamResult<Vec<u8>> {
    ensure_depot_key(depot_key)?;
    if data.len() < 32 || (data.len() - 16) % 16 != 0 {
        return Err(SteamError::Protocol(format!(
            "encrypted depot payload has invalid length {}",
            data.len()
        )));
    }
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&data[..16]);
    aes256_ecb_decrypt_block(depot_key, &mut iv)?;
    aes256_cbc_decrypt_pkcs7(depot_key, &iv, &data[16..])
}

fn decode_base64_loose(encoded: &str) -> SteamResult<Vec<u8>> {
    let cleaned: Vec<u8> = encoded.bytes().filter(|b| *b > 0x20).collect();
    if cleaned.is_empty() {
        return Err(SteamError::Protocol(
            "encrypted manifest string is empty".into(),
        ));
    }
    let text = std::str::from_utf8(&cleaned)
        .map_err(|_| SteamError::Protocol("encrypted manifest string is not ASCII".into()))?;
    BASE64_STANDARD
        .decode(text)
        .map_err(|err| SteamError::Protocol(format!("manifest base64 decode failed: {err}")))
}

/// Decrypt an encrypted manifest file name or link target.
pub fn decrypt_depot_string(depot_key: &[u8], encoded: &str) -> SteamResult<String> {
    ensure_depot_key(depot_key)?;
    let raw = decode_base64_loose(encoded)?;
    if raw.len() < 32 || (raw.len() - 16) % 16 != 0 {
        return Err(SteamError::Protocol(format!(
            "encrypted manifest string has invalid length {}",
            raw.len()
        )));
    }
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&raw[..16]);
    aes256_ecb_decrypt_block(depot_key, &mut iv)?;
    let plain = aes256_cbc_decrypt_pkcs7(depot_key, &iv, &raw[16..])?;
    let end = plain
        .iter()
        .rposition(|byte| *byte != 0)
        .map(|idx| idx + 1)
        .unwrap_or(0);
    let text = std::str::from_utf8(&plain[..end]).map_err(|err| {
        SteamError::Protocol(format!("decrypted manifest string is not UTF-8: {err}"))
    })?;
    Ok(text.replace('\\', "/"))
}

fn decode_manifest_text(encrypted: bool, depot_key: &[u8], raw: &str) -> SteamResult<String> {
    if raw.is_empty() {
        return Ok(String::new());
    }
    if encrypted {
        if depot_key.len() != 32 {
            return Err(SteamError::Denied(
                "manifest filenames are encrypted but no depot decryption key is available".into(),
            ));
        }
        decrypt_depot_string(depot_key, raw)
    } else {
        Ok(raw.replace('\\', "/"))
    }
}

// ---------------------------------------------------------------------------
// Checksums, compression containers, chunk verification
// ---------------------------------------------------------------------------

/// Valve's Adler32 variant with initial value 0 (a = 0, b = 0).
pub fn valve_adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    const NMAX: usize = 5552;
    let mut a: u32 = 0;
    let mut b: u32 = 0;
    for block in data.chunks(NMAX) {
        for &byte in block {
            a += byte as u32;
            b += a;
        }
        a %= MOD_ADLER;
        b %= MOD_ADLER;
    }
    (b << 16) | a
}

struct LimitedWriter {
    data: Vec<u8>,
    limit: usize,
}

impl Write for LimitedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.data.len().saturating_add(buf.len()) > self.limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "decompressed output exceeds limit",
            ));
        }
        self.data.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Decompress a VZip container: 7-byte header, 5-byte LZMA props, raw LZMA
/// stream, 10-byte footer (CRC32 + size + magic 0x767A).
pub fn decompress_vzip(data: &[u8], max_output: usize) -> SteamResult<Vec<u8>> {
    use lzma_rs::decompress::raw::{LzmaDecoder, LzmaParams, LzmaProperties};

    if data.len() < 7 + 5 + 10 || &data[..3] != b"VZa" {
        return Err(SteamError::Protocol("invalid VZip container".into()));
    }
    let props = &data[7..12];
    let props_byte = props[0];
    if props_byte >= 225 {
        return Err(SteamError::Protocol(format!(
            "invalid LZMA properties byte {props_byte}"
        )));
    }
    let lc = (props_byte % 9) as u32;
    let remainder = props_byte / 9;
    let lp = (remainder % 5) as u32;
    let pb = (remainder / 5) as u32;
    let dict_size = u32::from_le_bytes([props[1], props[2], props[3], props[4]]).max(0x1000);

    let body_end = data.len() - 10;
    let footer = &data[body_end..];
    let footer_magic = u16::from_le_bytes([footer[8], footer[9]]);
    if footer_magic != 0x767A {
        return Err(SteamError::Protocol(format!(
            "invalid VZip footer magic 0x{footer_magic:04X}"
        )));
    }
    let footer_size = u32::from_le_bytes([footer[4], footer[5], footer[6], footer[7]]);
    let compressed = &data[12..body_end];

    let params = LzmaParams::new(LzmaProperties { lc, lp, pb }, dict_size, None);
    let memlimit = max_output.max(1 << 20);
    let mut decoder = LzmaDecoder::new(params, Some(memlimit))
        .map_err(|err| SteamError::Protocol(format!("LZMA decoder init failed: {err}")))?;
    let mut writer = LimitedWriter {
        data: Vec::new(),
        limit: max_output,
    };
    decoder
        .decompress(&mut Cursor::new(compressed), &mut writer)
        .map_err(|err| SteamError::Protocol(format!("VZip LZMA decode failed: {err}")))?;
    if footer_size != 0 && footer_size as usize != writer.data.len() {
        return Err(SteamError::Protocol(format!(
            "VZip footer size {} does not match decompressed size {}",
            footer_size,
            writer.data.len()
        )));
    }
    Ok(writer.data)
}

/// Decompress a VZstd container: 8-byte header, zstd frame, 15-byte footer.
pub fn decompress_vzstd(data: &[u8], max_output: usize) -> SteamResult<Vec<u8>> {
    if data.len() < 8 + 15 || &data[..4] != b"VSZa" {
        return Err(SteamError::Protocol("invalid VZstd container".into()));
    }
    let frame = &data[8..data.len() - 15];
    let mut decoder = ruzstd::decoding::StreamingDecoder::new(Cursor::new(frame))
        .map_err(|err| SteamError::Protocol(format!("VZstd frame init failed: {err}")))?;
    let mut out = Vec::new();
    (&mut decoder)
        .take(max_output as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|err| SteamError::Protocol(format!("VZstd decode failed: {err}")))?;
    if out.len() > max_output {
        return Err(SteamError::Protocol(format!(
            "VZstd output exceeds {max_output} bytes"
        )));
    }
    Ok(out)
}

/// Decompress a chunk payload: VZip, VZstd, ZIP, or raw bytes.
pub fn decompress_container(data: &[u8], max_output: usize) -> SteamResult<Vec<u8>> {
    if data.starts_with(b"VZa") {
        decompress_vzip(data, max_output)
    } else if data.starts_with(b"VSZa") {
        decompress_vzstd(data, max_output)
    } else if data.starts_with(b"PK\x03\x04") {
        unzip_first_entry(data, max_output)
    } else {
        if data.len() > max_output {
            return Err(SteamError::Protocol(format!(
                "raw chunk payload ({} bytes) exceeds expected size {max_output}",
                data.len()
            )));
        }
        Ok(data.to_vec())
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0F) as usize] as char);
    }
    out
}

/// Verify a decoded chunk against its manifest entry (length, Adler32, SHA-1).
pub fn verify_chunk_payload(chunk: &ChunkData, decoded: &[u8]) -> SteamResult<()> {
    let expected_len = chunk.cb_original() as usize;
    if decoded.len() != expected_len {
        return Err(SteamError::Protocol(format!(
            "chunk length mismatch: expected {expected_len}, got {}",
            decoded.len()
        )));
    }
    let expected_crc = chunk.crc();
    let actual_crc = valve_adler32(decoded);
    if actual_crc != expected_crc {
        return Err(SteamError::Protocol(format!(
            "chunk adler32 mismatch: expected 0x{expected_crc:08X}, got 0x{actual_crc:08X}"
        )));
    }
    let expected_sha = chunk.sha();
    if expected_sha.len() != 20 {
        return Err(SteamError::Protocol(format!(
            "chunk manifest entry has invalid sha length {}",
            expected_sha.len()
        )));
    }
    let actual_sha = Sha1::digest(decoded);
    if expected_sha != actual_sha.as_slice() {
        return Err(SteamError::Protocol(format!(
            "chunk SHA-1 mismatch (expected {})",
            hex_lower(expected_sha)
        )));
    }
    Ok(())
}

/// Decrypt a raw HTTP chunk payload with the depot key, decompress its
/// container and verify length/Adler32/SHA-1.
pub fn decode_chunk_payload(
    depot_key: &[u8],
    raw_http: &[u8],
    chunk: &ChunkData,
) -> SteamResult<Vec<u8>> {
    let decrypted = decrypt_depot_payload(depot_key, raw_http)?;
    let max_output = (chunk.cb_original() as usize)
        .min(MAX_CHUNK_DECODED_BYTES)
        .max(1);
    let decoded = decompress_container(&decrypted, max_output)?;
    verify_chunk_payload(chunk, &decoded)?;
    Ok(decoded)
}

// ---------------------------------------------------------------------------
// Path safety
// ---------------------------------------------------------------------------

/// Reject Windows reserved device names (also with an extension).
pub fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Validate and normalize a manifest relative path.
///
/// Rejects absolute paths, drive letters, UNC prefixes, `..` / `.`
/// components, NUL/control characters, colons (drive/ADS), Windows reserved
/// device names, and trailing dots or spaces.
pub fn sanitize_manifest_path(raw: &str) -> SteamResult<PathBuf> {
    if raw.is_empty() {
        return Err(SteamError::Protocol("manifest path is empty".into()));
    }
    if raw.len() > MAX_PATH_BYTES {
        return Err(SteamError::Protocol(format!(
            "manifest path exceeds {MAX_PATH_BYTES} bytes"
        )));
    }
    if raw.contains('\0') {
        return Err(SteamError::Protocol(
            "manifest path contains a NUL byte".into(),
        ));
    }
    if raw.contains(':') {
        return Err(SteamError::Protocol(
            "manifest path contains ':' (drive or ADS syntax)".into(),
        ));
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(SteamError::Protocol(format!(
            "manifest path is absolute: {raw}"
        )));
    }
    let mut out = PathBuf::new();
    for component in normalized.split('/') {
        if component.is_empty() {
            return Err(SteamError::Protocol(format!(
                "manifest path contains an empty component: {raw}"
            )));
        }
        if component == "." || component == ".." {
            return Err(SteamError::Protocol(format!(
                "manifest path contains a traversal component: {raw}"
            )));
        }
        if component.ends_with('.') || component.ends_with(' ') {
            return Err(SteamError::Protocol(format!(
                "manifest path component ends with a dot or space: {raw}"
            )));
        }
        if component.chars().any(|ch| (ch as u32) < 0x20) {
            return Err(SteamError::Protocol(format!(
                "manifest path contains control characters: {raw}"
            )));
        }
        if is_windows_reserved_name(component) {
            return Err(SteamError::Protocol(format!(
                "manifest path uses a Windows reserved device name: {raw}"
            )));
        }
        out.push(component);
    }
    if out.as_os_str().is_empty() {
        return Err(SteamError::Protocol("manifest path is empty".into()));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// HTTP helpers
// ---------------------------------------------------------------------------

fn http_status_error(stage: &str, host: &str, status: reqwest::StatusCode) -> SteamError {
    let code = status.as_u16();
    let message = format!("{stage} request to {host} returned HTTP {code}");
    if matches!(code, 401 | 403 | 404 | 410) {
        SteamError::Denied(message)
    } else {
        SteamError::Network(message)
    }
}

/// Append a per-host CDN auth token as the query string. Steam's
/// `GetCDNAuthToken` response is already query-shaped (`?t=...&k=...`).
fn append_cdn_token(base_url: &str, server: &CdnServer, tokens: &HashMap<String, String>) -> String {
    let host = server.endpoint_host().to_ascii_lowercase();
    match tokens.get(&host).map(|token| token.trim()) {
        Some(token) if !token.is_empty() => {
            if token.starts_with('?') {
                format!("{base_url}{token}")
            } else if let Some(rest) = token.strip_prefix('&') {
                format!("{base_url}?{rest}")
            } else {
                format!("{base_url}?{token}")
            }
        }
        _ => base_url.to_owned(),
    }
}

fn is_disallowed_redirect_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok()
}

fn is_allowed_redirect_host(base_host: &str, target_host: &str) -> bool {
    let base_l = base_host.trim().to_ascii_lowercase();
    let target_l = target_host.trim().to_ascii_lowercase();
    if target_l == base_l {
        return true;
    }
    if let Some((_, base_parent)) = base_l.split_once('.') {
        if base_parent.contains('.') && target_l.ends_with(&format!(".{base_parent}")) {
            return true;
        }
    }
    const ALLOWED_SUFFIXES: &[&str] = &[
        ".steamcontent.com",
        ".steampipe.akamaized.net",
        ".steamstatic.com",
        ".steampowered.com",
        ".steamusercontent.com",
        ".akamaihd.net",
        ".akamaized.net",
        ".fastly.net",
        ".edgesuite.net",
        ".edgecastcdn.net",
        ".hwcdn.net",
    ];
    ALLOWED_SUFFIXES.iter().any(|suffix| target_l.ends_with(suffix))
}

fn resolve_cdn_redirect(
    current_url: &str,
    location: &str,
    stage: &str,
    host: &str,
) -> SteamResult<String> {
    let base = reqwest::Url::parse(current_url).map_err(|err| {
        SteamError::Protocol(format!("{stage} invalid URL for host={host}: {err}"))
    })?;
    let target = base.join(location).map_err(|err| {
        SteamError::Protocol(format!("{stage} invalid redirect from host={host}: {err}"))
    })?;
    if target.scheme() != "http" && target.scheme() != "https" {
        return Err(SteamError::Protocol(format!(
            "{stage} rejected redirect scheme from host={host}"
        )));
    }
    if base.scheme() == "https" && target.scheme() == "http" {
        return Err(SteamError::Protocol(format!(
            "{stage} rejected HTTPS downgrade redirect from host={host}"
        )));
    }
    if !target.username().is_empty() || target.password().is_some() {
        return Err(SteamError::Protocol(format!(
            "{stage} rejected redirect with embedded credentials from host={host}"
        )));
    }
    let target_host = target.host_str().unwrap_or("");
    let base_host = base.host_str().unwrap_or(host);
    if !is_valid_cdn_host(target_host)
        || is_disallowed_redirect_host(target_host)
        || !is_allowed_redirect_host(base_host, target_host)
    {
        return Err(SteamError::Protocol(format!(
            "{stage} rejected redirect host from host={host}"
        )));
    }
    Ok(target.to_string())
}

#[allow(clippy::too_many_arguments)]
async fn fetch_bytes_cancellable(
    http: &reqwest::Client,
    url: &str,
    timeout: Duration,
    max_bytes: usize,
    cancel: &mut watch::Receiver<bool>,
    stage: &str,
    host: &str,
    logger: &SteamLogger,
) -> SteamResult<Vec<u8>> {
    if *cancel.borrow() {
        return Err(SteamError::Cancelled);
    }
    let mut current_url = url.to_owned();
    let mut hops = 0usize;
    let resp = loop {
        let send_fut = http.get(&current_url).timeout(timeout).send();
        tokio::pin!(send_fut);
        let resp = loop {
            tokio::select! {
                res = &mut send_fut => {
                    break res.map_err(|err| SteamError::Network(format!(
                        "{stage} request to {host} failed: {}",
                        format_error_chain(&err)
                    )))?;
                }
                _ = cancel.changed() => {
                    if *cancel.borrow() {
                        return Err(SteamError::Cancelled);
                    }
                }
            }
        };
        let status = resp.status();
        if status.is_redirection() {
            if hops >= MAX_CDN_REDIRECTS {
                return Err(SteamError::Network(format!(
                    "{stage} exceeded {MAX_CDN_REDIRECTS} redirects from host={host}"
                )));
            }
            let Some(location) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .map(ToOwned::to_owned)
            else {
                logger.warn(
                    "native",
                    format!(
                        "{stage} HTTP {} redirect without Location from host={host}",
                        status.as_u16()
                    ),
                );
                return Err(http_status_error(stage, host, status));
            };
            let next_url = resolve_cdn_redirect(&current_url, &location, stage, host)?;
            let next_host = reqwest::Url::parse(&next_url)
                .ok()
                .and_then(|parsed| parsed.host_str().map(ToOwned::to_owned))
                .unwrap_or_else(|| "unknown".into());
            logger.debug(
                "native",
                format!(
                    "{stage} HTTP {} redirect from host={host} to host={next_host}",
                    status.as_u16()
                ),
            );
            current_url = next_url;
            hops += 1;
            continue;
        }
        break resp;
    };
    let status = resp.status();
    if !status.is_success() {
        logger.warn(
            "native",
            format!("{stage} HTTP {} from host={host}", status.as_u16()),
        );
        return Err(http_status_error(stage, host, status));
    }
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(SteamError::Protocol(format!(
                "{stage} response content-length {len} exceeds {max_bytes} bytes"
            )));
        }
    }
    let mut resp = resp;
    let mut bytes = Vec::new();
    loop {
        let next = tokio::select! {
            chunk = resp.chunk() => {
                chunk.map_err(|err| SteamError::Network(format!(
                    "{stage} body read from {host} failed: {}",
                    format_error_chain(&err)
                )))?
            }
            _ = cancel.changed() => {
                if *cancel.borrow() {
                    return Err(SteamError::Cancelled);
                }
                continue;
            }
        };
        let Some(chunk) = next else {
            break;
        };
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(SteamError::Protocol(format!(
                "{stage} response exceeded {max_bytes} bytes"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    logger.debug(
        "native",
        format!(
            "{stage} HTTP {} from host={host} bytes={}",
            status.as_u16(),
            bytes.len()
        ),
    );
    Ok(bytes)
}

// ---------------------------------------------------------------------------
// CM jobs and CDN metadata
// ---------------------------------------------------------------------------

async fn acquire_cm_connection(runtime: &NativeDownloadRuntime) -> SteamResult<Connection> {
    let provider = {
        let guard = runtime
            .cm_provider
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clone()
    };
    let Some(provider) = provider else {
        return Err(SteamError::CmUnavailable(
            "no Steam CM connection provider is attached to the workshop client".into(),
        ));
    };
    match tokio::time::timeout(CM_JOB_TIMEOUT, provider()).await {
        Ok(Some(connection)) => Ok(connection),
        Ok(None) => Err(SteamError::CmUnavailable(
            "no live Steam CM session is available; sign in again with a working CM connection"
                .into(),
        )),
        Err(_) => Err(SteamError::CmUnavailable(
            "timed out waiting for the Steam CM connection".into(),
        )),
    }
}

async fn fetch_depot_key(
    connection: &Connection,
    app_id: u32,
    depot_id: u32,
    logger: &SteamLogger,
) -> SteamResult<Vec<u8>> {
    let mut request = CMsgClientGetDepotDecryptionKey::new();
    request.set_depot_id(depot_id);
    request.set_app_id(app_id);

    let response = tokio::time::timeout(
        CM_JOB_TIMEOUT,
        connection.job::<CMsgClientGetDepotDecryptionKey, CMsgClientGetDepotDecryptionKeyResponse>(
            request,
        ),
    )
    .await
    .map_err(|_| SteamError::Network("GetDepotDecryptionKey CM job timed out".into()))?
    .map_err(|err| SteamError::Network(format!("GetDepotDecryptionKey CM job failed: {err}")))?;

    let eresult = response.eresult();
    if eresult != 1 {
        logger.warn(
            "native",
            format!(
                "GetDepotDecryptionKey rejected (app={app_id}, depot={depot_id}, eresult={eresult})"
            ),
        );
        return Err(SteamError::Denied(format!(
            "GetDepotDecryptionKey rejected by Steam (EResult {eresult}) for depot {depot_id}"
        )));
    }
    let key = response.depot_encryption_key().to_vec();
    if key.len() != 32 {
        logger.warn(
            "native",
            format!(
                "GetDepotDecryptionKey returned unexpected key length {} (app={app_id}, depot={depot_id}, eresult={eresult})",
                key.len()
            ),
        );
        return Err(SteamError::Protocol(format!(
            "GetDepotDecryptionKey returned {} bytes; expected 32",
            key.len()
        )));
    }
    logger.info(
        "native",
        format!(
            "depot decryption key acquired (app={app_id}, depot={depot_id}, eresult={eresult}, key_len=32)"
        ),
    );
    Ok(key)
}

async fn fetch_manifest_request_code(
    connection: &Connection,
    app_id: u32,
    depot_id: u32,
    manifest_id: u64,
    logger: &SteamLogger,
) -> Option<u64> {
    let mut request = CContentServerDirectory_GetManifestRequestCode_Request::new();
    request.set_app_id(app_id);
    request.set_depot_id(depot_id);
    request.set_manifest_id(manifest_id);
    // app_branch is intentionally left empty (default branch).

    match tokio::time::timeout(CM_JOB_TIMEOUT, connection.service_method(request)).await {
        Ok(Ok(response)) => {
            let code = response.manifest_request_code();
            if code == 0 {
                logger.warn(
                    "native",
                    format!(
                        "GetManifestRequestCode returned no code (app={app_id}, depot={depot_id}, manifest={manifest_id})"
                    ),
                );
                None
            } else {
                logger.info(
                    "native",
                    format!(
                        "manifest request code issued (app={app_id}, depot={depot_id}, manifest={manifest_id})"
                    ),
                );
                Some(code)
            }
        }
        Ok(Err(err)) => {
            logger.warn(
                "native",
                format!(
                    "GetManifestRequestCode RPC failed (app={app_id}, depot={depot_id}, manifest={manifest_id}): {err}"
                ),
            );
            None
        }
        Err(_) => {
            logger.warn(
                "native",
                format!(
                    "GetManifestRequestCode RPC timed out (app={app_id}, depot={depot_id}, manifest={manifest_id})"
                ),
            );
            None
        }
    }
}

async fn fetch_cdn_servers_web(
    http: &reqwest::Client,
    cell_id: u32,
    app_id: u32,
) -> SteamResult<Vec<CdnServer>> {
    let response = http
        .get(CDN_SERVERS_WEB_URL)
        .query(&[
            ("cell_id", cell_id.to_string()),
            ("max_servers", CDN_SERVER_LIMIT.to_string()),
            ("format", "json".to_owned()),
        ])
        .timeout(CDN_SERVERS_WEB_TIMEOUT)
        .send()
        .await
        .map_err(|err| {
            SteamError::Network(format!(
                "CDN directory Web API failed: {}",
                format_error_chain(&err)
            ))
        })?;
    if !response.status().is_success() {
        return Err(http_status_error(
            "CDN directory",
            "api.steampowered.com",
            response.status(),
        ));
    }
    let json: serde_json::Value = response
        .json()
        .await
        .map_err(|err| SteamError::Serialization(format!("CDN directory JSON failed: {err}")))?;
    let raw_servers = json
        .pointer("/response/servers")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    let servers = raw_servers
        .iter()
        .filter_map(CdnServer::from_json)
        .collect();
    Ok(select_cdn_servers(servers, app_id))
}

async fn fetch_cdn_servers(
    runtime: &NativeDownloadRuntime,
    connection: &Connection,
) -> SteamResult<Vec<CdnServer>> {
    let mut request = CContentServerDirectory_GetServersForSteamPipe_Request::new();
    request.set_cell_id(connection.cell_id());
    request.set_max_servers(CDN_SERVER_LIMIT);

    let mut from_cm = Vec::new();
    match tokio::time::timeout(CM_JOB_TIMEOUT, connection.service_method(request)).await {
        Ok(Ok(response)) => {
            from_cm = response
                .servers
                .iter()
                .filter_map(CdnServer::from_proto)
                .collect();
        }
        Ok(Err(err)) => runtime
            .logger
            .warn("native", format!("GetServersForSteamPipe CM RPC failed: {err}")),
        Err(_) => runtime
            .logger
            .warn("native", "GetServersForSteamPipe CM RPC timed out"),
    }

    let mut servers = select_cdn_servers(from_cm, runtime.app_id);
    if servers.is_empty() {
        runtime.logger.warn(
            "native",
            "CM returned no usable CDN servers; falling back to Steam Web API",
        );
        match fetch_cdn_servers_web(
            &runtime.shared_http.get(),
            connection.cell_id(),
            runtime.app_id,
        )
        .await
        {
            Ok(list) => servers = list,
            Err(err) => runtime.logger.warn(
                "native",
                format!("GetServersForSteamPipe Web API fallback failed: {err}"),
            ),
        }
    }
    if servers.is_empty() {
        return Err(SteamError::Network(
            "no usable Steam CDN servers were returned".into(),
        ));
    }
    runtime.logger.info(
        "native",
        format!(
            "selected {} CDN server(s); preferred host={}",
            servers.len(),
            servers[0].endpoint_host()
        ),
    );
    Ok(servers)
}

/// Request per-host CDN auth tokens for the selected servers. Tokens are
/// short-lived and only logged by length, never by value.
async fn acquire_cdn_tokens(
    connection: &Connection,
    app_id: u32,
    depot_id: u32,
    servers: &[CdnServer],
    logger: &SteamLogger,
) -> HashMap<String, String> {
    let mut tokens: HashMap<String, String> = HashMap::new();
    for server in servers {
        let endpoint = server.endpoint_host().to_ascii_lowercase();
        if endpoint.is_empty() || tokens.contains_key(&endpoint) {
            continue;
        }
        let host_name = {
            let raw = server.host.trim();
            let stripped = raw.split(':').next().unwrap_or(raw).trim();
            if stripped.is_empty() {
                server.endpoint_host().to_owned()
            } else {
                stripped.to_owned()
            }
        };
        let mut request = CContentServerDirectory_GetCDNAuthToken_Request::new();
        request.set_depot_id(depot_id);
        request.set_host_name(host_name);
        request.set_app_id(app_id);
        match tokio::time::timeout(CM_JOB_TIMEOUT, connection.service_method(request)).await {
            Ok(Ok(response)) => {
                let token = response.token().trim().to_owned();
                if token.is_empty() {
                    logger.debug(
                        "native",
                        format!("CDN auth token empty (depot={depot_id}, host={endpoint})"),
                    );
                } else {
                    logger.debug(
                        "native",
                        format!(
                            "CDN auth token acquired (depot={depot_id}, host={endpoint}, token_len={})",
                            token.len()
                        ),
                    );
                    tokens.insert(endpoint, token);
                }
            }
            Ok(Err(err)) => logger.debug(
                "native",
                format!("CDN auth token RPC failed (depot={depot_id}, host={endpoint}): {err}"),
            ),
            Err(_) => logger.warn(
                "native",
                format!("CDN auth token RPC timed out (depot={depot_id}, host={endpoint})"),
            ),
        }
    }
    tokens
}

async fn fetch_manifest(
    runtime: &NativeDownloadRuntime,
    connection: &Connection,
    servers: &[CdnServer],
    tokens: &HashMap<String, String>,
    depot_id: u32,
    manifest_id: u64,
    cancel: &mut watch::Receiver<bool>,
) -> SteamResult<ParsedManifest> {
    let request_code = fetch_manifest_request_code(
        connection,
        runtime.app_id,
        depot_id,
        manifest_id,
        &runtime.logger,
    )
    .await;

    let attempts: Vec<Option<u64>> = match request_code {
        Some(code) => vec![Some(code), None],
        None => vec![None],
    };
    let mut last_err: Option<SteamError> = None;

    for (attempt_idx, code) in attempts.iter().enumerate() {
        let stage = if code.is_some() {
            "manifest (with request code)"
        } else {
            "manifest (without request code)"
        };
        for server in servers {
            if *cancel.borrow() {
                return Err(SteamError::Cancelled);
            }
            let http = runtime.shared_http.get();
            let host = server.endpoint_host();
            let base_url = build_manifest_url(server, depot_id, manifest_id, *code);
            let url = append_cdn_token(&base_url, server, tokens);
            match fetch_bytes_cancellable(
                &http,
                &url,
                MANIFEST_HTTP_TIMEOUT,
                MAX_MANIFEST_ZIP_BYTES,
                cancel,
                stage,
                host,
                &runtime.logger,
            )
            .await
            {
                Ok(raw_zip) => match unzip_first_entry(&raw_zip, MAX_MANIFEST_RAW_BYTES)
                    .and_then(|manifest_bytes| {
                        let parsed = parse_manifest_segments(&manifest_bytes)?;
                        validate_manifest_metadata(&parsed.metadata, depot_id, manifest_id)?;
                        Ok((parsed, manifest_bytes.len()))
                    }) {
                    Ok((parsed, manifest_len)) => {
                        runtime.logger.info(
                            "native",
                            format!(
                                "manifest ready (app={}, depot={depot_id}, manifest={manifest_id}, server={host}, zip_bytes={}, manifest_bytes={manifest_len}, mappings={}, signature_present={})",
                                runtime.app_id,
                                raw_zip.len(),
                                parsed.payload.mappings.len(),
                                parsed.signature_present
                            ),
                        );
                        return Ok(parsed);
                    }
                    Err(err) => {
                        runtime.logger.warn(
                            "native",
                            format!("manifest parse failed from host={host}: {err}"),
                        );
                        last_err = Some(err);
                    }
                },
                Err(SteamError::Cancelled) => return Err(SteamError::Cancelled),
                Err(err) => {
                    runtime.logger.warn(
                        "native",
                        format!("manifest fetch from host={host} failed: {err}"),
                    );
                    last_err = Some(err);
                }
            }
        }
        if attempt_idx == 0 && request_code.is_some() && attempts.len() > 1 {
            runtime.logger.warn(
                "native",
                "manifest download with request code failed; retrying once without request code",
            );
        }
    }

    let err = last_err
        .unwrap_or_else(|| SteamError::Protocol("manifest fetch produced no usable response".into()));
    match err {
        SteamError::Denied(_) if request_code.is_none() => Err(SteamError::Denied(format!(
            "manifest request code was not issued and unauthenticated manifest download failed: {err}"
        ))),
        other => Err(other),
    }
}

// ---------------------------------------------------------------------------
// Download orchestration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PlannedChunk {
    sha_hex: String,
    sha: Vec<u8>,
    crc: u32,
    cb_original: u32,
    cb_compressed: u32,
}

#[derive(Debug, Clone)]
struct PlannedFile {
    rel_path: PathBuf,
    size: u64,
    sha_content: Vec<u8>,
    chunks: Vec<(u64, String)>,
}

fn report_progress(progress: &mpsc::Sender<DownloadProgress>, downloaded: u64, total: u64) {
    let downloaded = if total > 0 {
        downloaded.min(total)
    } else {
        downloaded
    };
    let _ = progress.try_send(DownloadProgress {
        bytes_downloaded: downloaded,
        total_bytes: total,
    });
}

#[allow(clippy::too_many_arguments)]
async fn download_one_chunk(
    shared_http: SharedHttpClient,
    servers: Arc<Vec<CdnServer>>,
    tokens: Arc<HashMap<String, String>>,
    depot_id: u32,
    depot_key: Arc<Vec<u8>>,
    plan: PlannedChunk,
    chunks_dir: PathBuf,
    mut cancel: watch::Receiver<bool>,
    logger: SteamLogger,
) -> SteamResult<(String, u64)> {
    if *cancel.borrow() {
        return Err(SteamError::Cancelled);
    }
    let sha_hex = plan.sha_hex.clone();
    let max_raw = (plan.cb_compressed.max(plan.cb_original) as usize)
        .saturating_add(4096)
        .min(MAX_CHUNK_RESPONSE_BYTES)
        .max(1024);
    let chunk_data = ChunkData {
        sha: Some(plan.sha.clone()),
        crc: Some(plan.crc),
        cb_original: Some(plan.cb_original),
        cb_compressed: Some(plan.cb_compressed),
        ..Default::default()
    };
    let mut last_err: Option<SteamError> = None;

    for server in servers.iter() {
        if *cancel.borrow() {
            return Err(SteamError::Cancelled);
        }
        let http = shared_http.get();
        let host = server.endpoint_host();
        let base_url = build_chunk_url(server, depot_id, &sha_hex);
        let url = append_cdn_token(&base_url, server, &tokens);
        match fetch_bytes_cancellable(
            &http,
            &url,
            CHUNK_HTTP_TIMEOUT,
            max_raw,
            &mut cancel,
            "chunk",
            host,
            &logger,
        )
        .await
        {
            Ok(raw) => match decode_chunk_payload(&depot_key, &raw, &chunk_data) {
                Ok(decoded) => {
                    if *cancel.borrow() {
                        return Err(SteamError::Cancelled);
                    }
                    let path = chunks_dir.join(&sha_hex);
                    tokio::fs::write(&path, &decoded).await?;
                    logger.debug(
                        "native",
                        format!(
                            "chunk verified sha1={sha_hex} bytes={} server={host}",
                            decoded.len()
                        ),
                    );
                    return Ok((sha_hex, decoded.len() as u64));
                }
                Err(err) => {
                    logger.warn(
                        "native",
                        format!("chunk {sha_hex} verification failed from host={host}: {err}"),
                    );
                    last_err = Some(err);
                }
            },
            Err(SteamError::Cancelled) => return Err(SteamError::Cancelled),
            Err(err) => {
                logger.warn(
                    "native",
                    format!("chunk {sha_hex} fetch from host={host} failed: {err}"),
                );
                last_err = Some(err);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| {
        SteamError::Network(format!(
            "chunk {sha_hex} could not be downloaded from any CDN server"
        ))
    }))
}

async fn sha1_file(path: &Path) -> SteamResult<Vec<u8>> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Sha1::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().to_vec())
}

async fn await_cancellable<T>(
    cancel: &mut watch::Receiver<bool>,
    fut: impl std::future::Future<Output = SteamResult<T>>,
) -> SteamResult<T> {
    if *cancel.borrow() {
        return Err(SteamError::Cancelled);
    }
    tokio::pin!(fut);
    loop {
        tokio::select! {
            res = &mut fut => return res,
            _ = cancel.changed() => {
                if *cancel.borrow() {
                    return Err(SteamError::Cancelled);
                }
            }
        }
    }
}

async fn cleanup_dir(path: &Path) {
    let _ = tokio::fs::remove_dir_all(path).await;
}

/// Download a Workshop item natively via its depot manifest.
pub async fn download_native_workshop_item(
    runtime: &NativeDownloadRuntime,
    item: &WorkshopItem,
    output_dir: &Path,
    progress: mpsc::Sender<DownloadProgress>,
    cancel: watch::Receiver<bool>,
) -> SteamResult<PathBuf> {
    if item.consumer_app_id != Some(runtime.app_id) {
        return Err(SteamError::InvalidInput(format!(
            "workshop item {} belongs to consumer_app_id {:?}, expected {}",
            item.published_file_id, item.consumer_app_id, runtime.app_id
        )));
    }
    let manifest_id = item.hcontent_file;
    if manifest_id == 0 {
        return Err(SteamError::NotFound(format!(
            "workshop item {} has no depot manifest (hcontent_file is missing)",
            item.published_file_id
        )));
    }

    let parent = match output_dir.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    tokio::fs::create_dir_all(&parent).await?;
    let staging_root = parent.join(format!(
        ".opgm-staging-{}-{}",
        item.published_file_id,
        Uuid::new_v4()
    ));

    let result = run_native_download(
        runtime,
        item,
        manifest_id,
        output_dir,
        &staging_root,
        &progress,
        cancel,
    )
    .await;
    if result.is_err() {
        cleanup_dir(&staging_root).await;
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn run_native_download(
    runtime: &NativeDownloadRuntime,
    item: &WorkshopItem,
    manifest_id: u64,
    output_dir: &Path,
    staging_root: &Path,
    progress: &mpsc::Sender<DownloadProgress>,
    mut cancel: watch::Receiver<bool>,
) -> SteamResult<PathBuf> {
    let depot_id = runtime.depot_id;
    runtime.logger.info(
        "native",
        format!(
            "starting native CDN download (item={}, app={}, depot={depot_id}, manifest={manifest_id})",
            item.published_file_id, runtime.app_id
        ),
    );
    if *cancel.borrow() {
        return Err(SteamError::Cancelled);
    }

    let connection = await_cancellable(&mut cancel, acquire_cm_connection(runtime)).await?;
    let depot_key = await_cancellable(
        &mut cancel,
        fetch_depot_key(&connection, runtime.app_id, depot_id, &runtime.logger),
    )
    .await?;
    let servers = Arc::new(await_cancellable(&mut cancel, fetch_cdn_servers(runtime, &connection)).await?);
    let tokens = Arc::new(
        await_cancellable(&mut cancel, async {
            Ok(acquire_cdn_tokens(
                &connection,
                runtime.app_id,
                depot_id,
                &servers,
                &runtime.logger,
            )
            .await)
        })
        .await?,
    );
    let parsed = fetch_manifest(
        runtime,
        &connection,
        &servers,
        &tokens,
        depot_id,
        manifest_id,
        &mut cancel,
    )
    .await?;

    let filenames_encrypted = parsed.metadata.filenames_encrypted();
    let mut planned_files: Vec<PlannedFile> = Vec::new();
    let mut seen_rel_paths: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut planned_total_bytes: u64 = 0;
    let mut chunk_map: BTreeMap<String, PlannedChunk> = BTreeMap::new();

    for mapping in &parsed.payload.mappings {
        let flags = mapping.flags();
        if flags & FLAG_DIRECTORY != 0 {
            continue;
        }
        let raw_name = mapping.filename();
        if raw_name.is_empty() {
            continue;
        }
        let link_target_raw = mapping.linktarget();
        if !link_target_raw.is_empty() {
            let link_target = decode_manifest_text(filenames_encrypted, &depot_key, link_target_raw)
                .unwrap_or_else(|_| "<undecodable link target>".to_owned());
            runtime.logger.warn(
                "native",
                format!("skipping symlink manifest entry (link target {link_target})"),
            );
            continue;
        }
        let decoded_name = decode_manifest_text(filenames_encrypted, &depot_key, raw_name)?;
        if decoded_name.ends_with('/') {
            continue;
        }
        let rel_path = sanitize_manifest_path(&decoded_name).map_err(|err| {
            SteamError::Protocol(format!(
                "rejected unsafe manifest path for item {}: {err}",
                item.published_file_id
            ))
        })?;

        let file_size = mapping.size();
        if file_size > MAX_MANIFEST_SINGLE_FILE_BYTES {
            return Err(SteamError::Protocol(format!(
                "manifest file {} exceeds max single-file size ({file_size} > {MAX_MANIFEST_SINGLE_FILE_BYTES})",
                rel_path.display()
            )));
        }
        planned_total_bytes = planned_total_bytes.saturating_add(file_size);
        if planned_total_bytes > MAX_MANIFEST_TOTAL_BYTES {
            return Err(SteamError::Protocol(format!(
                "manifest total size exceeds limit ({MAX_MANIFEST_TOTAL_BYTES} bytes)"
            )));
        }
        if planned_files.len() >= MAX_MANIFEST_FILES {
            return Err(SteamError::Protocol(format!(
                "manifest file count exceeds limit ({MAX_MANIFEST_FILES})"
            )));
        }
        let rel_key = rel_path.to_string_lossy().to_ascii_lowercase();
        if !seen_rel_paths.insert(rel_key) {
            return Err(SteamError::Protocol(format!(
                "manifest contains duplicate/case-colliding path: {}",
                rel_path.display()
            )));
        }
        let mut file_chunks = Vec::with_capacity(mapping.chunks.len());
        for chunk in &mapping.chunks {
            if chunk_map.len() >= MAX_MANIFEST_CHUNKS {
                return Err(SteamError::Protocol(format!(
                    "manifest unique chunk count exceeds limit ({MAX_MANIFEST_CHUNKS})"
                )));
            }
            let sha = chunk.sha();
            if sha.len() != 20 {
                return Err(SteamError::Protocol(format!(
                    "manifest chunk for {} has invalid sha length {}",
                    rel_path.display(),
                    sha.len()
                )));
            }
            let offset = chunk.offset();
            let cb_original = chunk.cb_original();
            if offset.saturating_add(cb_original as u64) > file_size {
                return Err(SteamError::Protocol(format!(
                    "manifest chunk at offset {offset} exceeds declared size {file_size} for {}",
                    rel_path.display()
                )));
            }
            let sha_hex = hex_lower(sha);
            chunk_map
                .entry(sha_hex.clone())
                .or_insert_with(|| PlannedChunk {
                    sha_hex: sha_hex.clone(),
                    sha: sha.to_vec(),
                    crc: chunk.crc(),
                    cb_original,
                    cb_compressed: chunk.cb_compressed(),
                });
            file_chunks.push((offset, sha_hex));
        }
        planned_files.push(PlannedFile {
            rel_path,
            size: file_size,
            sha_content: mapping.sha_content().to_vec(),
            chunks: file_chunks,
        });
    }

    if planned_files.is_empty() {
        return Err(SteamError::Protocol(format!(
            "manifest for item {} contains no downloadable files",
            item.published_file_id
        )));
    }

    let total_file_bytes: u64 = planned_files
        .iter()
        .map(|file| file.size)
        .fold(0u64, u64::saturating_add);
    let manifest_total = parsed.metadata.cb_disk_original();
    let total_bytes = if manifest_total > 0 {
        manifest_total
    } else {
        total_file_bytes
    };
    runtime.logger.info(
        "native",
        format!(
            "manifest plan ready (item={}, files={}, unique_chunks={}, total_bytes={total_bytes})",
            item.published_file_id,
            planned_files.len(),
            chunk_map.len()
        ),
    );

    let chunks_dir = staging_root.join("chunks");
    let files_dir = staging_root.join("files");
    tokio::fs::create_dir_all(&chunks_dir).await?;
    tokio::fs::create_dir_all(&files_dir).await?;

    // Download every unique chunk once, with bounded concurrency.
    let chunk_list: Arc<Vec<PlannedChunk>> = Arc::new(chunk_map.into_values().collect());
    let next_index = Arc::new(AtomicUsize::new(0));
    let shared_http = runtime.shared_http.clone();
    let depot_key = Arc::new(depot_key);
    let worker_count = CHUNK_CONCURRENCY.min(chunk_list.len()).max(1);
    let mut join_set: tokio::task::JoinSet<SteamResult<(String, u64)>> = tokio::task::JoinSet::new();
    let mut bytes_fetched: u64 = 0;
    let mut chunk_error: Option<SteamError> = None;

    report_progress(progress, 0, total_bytes);
    loop {
        if *cancel.borrow() {
            chunk_error = Some(SteamError::Cancelled);
            join_set.abort_all();
            break;
        }
        while join_set.len() < worker_count {
            let index = next_index.fetch_add(1, Ordering::SeqCst);
            let Some(plan) = chunk_list.get(index).cloned() else {
                break;
            };
            let task_http = shared_http.clone();
            let task_servers = servers.clone();
            let task_tokens = tokens.clone();
            let task_key = depot_key.clone();
            let task_chunks_dir = chunks_dir.clone();
            let task_cancel = cancel.clone();
            let task_logger = runtime.logger.clone();
            join_set.spawn(async move {
                download_one_chunk(
                    task_http,
                    task_servers,
                    task_tokens,
                    depot_id,
                    task_key,
                    plan,
                    task_chunks_dir,
                    task_cancel,
                    task_logger,
                )
                .await
            });
        }
        if join_set.is_empty() {
            break;
        }
        let next = tokio::select! {
            res = join_set.join_next() => res,
            _ = cancel.changed() => {
                if *cancel.borrow() {
                    chunk_error = Some(SteamError::Cancelled);
                    join_set.abort_all();
                    break;
                }
                continue;
            }
        };
        match next {
            Some(Ok(Ok((_sha_hex, chunk_bytes)))) => {
                bytes_fetched = bytes_fetched.saturating_add(chunk_bytes);
                report_progress(progress, bytes_fetched, total_bytes);
            }
            Some(Ok(Err(err))) => {
                chunk_error = Some(err);
                join_set.abort_all();
                break;
            }
            Some(Err(join_err)) => {
                chunk_error = Some(SteamError::Protocol(format!(
                    "chunk download worker failed: {join_err}"
                )));
                join_set.abort_all();
                break;
            }
            None => break,
        }
    }
    drop(join_set);
    if let Some(err) = chunk_error {
        return Err(err);
    }
    if *cancel.borrow() {
        return Err(SteamError::Cancelled);
    }

    // Assemble files from on-disk chunks, then verify each file's SHA-1.
    let mut assembled_bytes: u64 = 0;
    for file in &planned_files {
        if *cancel.borrow() {
            return Err(SteamError::Cancelled);
        }
        let full_path = files_dir.join(&file.rel_path);
        if !full_path.starts_with(&files_dir) {
            return Err(SteamError::Protocol(format!(
                "assembled path escapes staging directory: {}",
                file.rel_path.display()
            )));
        }
        if let Some(parent_dir) = full_path.parent() {
            tokio::fs::create_dir_all(parent_dir).await?;
        }
        let mut out = tokio::fs::File::create(&full_path).await?;
        for (offset, sha_hex) in &file.chunks {
            let chunk_path = chunks_dir.join(sha_hex);
            let chunk_bytes = tokio::fs::read(&chunk_path).await?;
            out.seek(std::io::SeekFrom::Start(*offset)).await?;
            out.write_all(&chunk_bytes).await?;
        }
        out.set_len(file.size).await?;
        out.flush().await?;
        drop(out);

        if file.sha_content.len() == 20 {
            let actual = sha1_file(&full_path).await?;
            if actual != file.sha_content {
                return Err(SteamError::Protocol(format!(
                    "file content SHA-1 mismatch for {}",
                    file.rel_path.display()
                )));
            }
        } else if !file.sha_content.is_empty() && file.sha_content.len() != 20 {
            return Err(SteamError::Protocol(format!(
                "manifest sha_content for {} has invalid length {}",
                file.rel_path.display(),
                file.sha_content.len()
            )));
        }
        assembled_bytes = assembled_bytes.saturating_add(file.size);
        report_progress(progress, bytes_fetched.max(assembled_bytes), total_bytes);
    }

    if *cancel.borrow() {
        return Err(SteamError::Cancelled);
    }

    // Finalize non-destructively: move any existing directory/file to a sibling
    // backup first, rename `files_dir` into place, restore backup on error, and
    // delete backup only after success.
    let backup_path = output_dir.with_file_name(format!(
        ".{}.bak.{}",
        output_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("workshop"),
        Uuid::new_v4().simple()
    ));
    let mut moved_backup = false;
    match tokio::fs::symlink_metadata(output_dir).await {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(SteamError::Protocol(format!(
                    "refusing to overwrite symlink/junction output path: {}",
                    output_dir.display()
                )));
            }
            if *cancel.borrow() {
                return Err(SteamError::Cancelled);
            }
            tokio::fs::rename(output_dir, &backup_path).await?;
            moved_backup = true;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    if *cancel.borrow() {
        if moved_backup {
            let _ = tokio::fs::rename(&backup_path, output_dir).await;
        }
        return Err(SteamError::Cancelled);
    }
    if let Err(err) = tokio::fs::rename(&files_dir, output_dir).await {
        if moved_backup {
            let _ = tokio::fs::rename(&backup_path, output_dir).await;
        }
        return Err(err.into());
    }
    if moved_backup {
        cleanup_dir(&backup_path).await;
    }
    cleanup_dir(staging_root).await;
    report_progress(progress, total_bytes, total_bytes);
    runtime.logger.info(
        "native",
        format!(
            "native download complete (item={}, files={}, bytes={total_file_bytes}, output={})",
            item.published_file_id,
            planned_files.len(),
            output_dir.display()
        ),
    );
    Ok(output_dir.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::{BlockEncrypt, BlockEncryptMut};
    use steam_vent_proto_steam::content_manifest::content_manifest_payload::file_mapping::ChunkData as ProtoChunkData;
    use steam_vent_proto_steam::content_manifest::content_manifest_payload::FileMapping;

    const TEST_KEY: [u8; 32] = [0x42; 32];

    fn test_iv() -> [u8; 16] {
        [0x24; 16]
    }

    fn ecb_encrypt_block(key: &[u8; 32], block: &mut [u8; 16]) {
        let cipher = Aes256::new(GenericArray::from_slice(key));
        let mut ga = *GenericArray::from_slice(block);
        cipher.encrypt_block(&mut ga);
        block.copy_from_slice(&ga);
    }

    fn cbc_encrypt_pkcs7(key: &[u8; 32], iv: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; plaintext.len() + 16];
        buf[..plaintext.len()].copy_from_slice(plaintext);
        let encryptor = cbc::Encryptor::<Aes256>::new(
            GenericArray::from_slice(key),
            GenericArray::from_slice(iv),
        );
        let ct_len = encryptor
            .encrypt_padded_mut::<Pkcs7>(&mut buf, plaintext.len())
            .expect("buffer has PKCS7 room")
            .len();
        buf.truncate(ct_len);
        buf
    }

    fn encrypt_depot_payload(key: &[u8; 32], iv: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
        let mut iv_block = *iv;
        ecb_encrypt_block(key, &mut iv_block);
        let mut out = Vec::with_capacity(16 + plaintext.len() + 16);
        out.extend_from_slice(&iv_block);
        out.extend_from_slice(&cbc_encrypt_pkcs7(key, iv, plaintext));
        out
    }

    fn encrypt_depot_string(key: &[u8; 32], iv: &[u8; 16], plaintext: &[u8]) -> String {
        BASE64_STANDARD.encode(encrypt_depot_payload(key, iv, plaintext))
    }

    fn sha1_bytes(data: &[u8]) -> Vec<u8> {
        Sha1::digest(data).to_vec()
    }

    fn build_vzip(data: &[u8]) -> Vec<u8> {
        let mut lzma_out = Vec::new();
        lzma_rs::lzma_compress(&mut Cursor::new(data), &mut lzma_out).unwrap();
        assert!(lzma_out.len() > 13);
        let props = &lzma_out[..5];
        let raw_stream = &lzma_out[13..];
        let mut out = Vec::new();
        out.extend_from_slice(b"VZa");
        out.extend_from_slice(&[0u8; 4]);
        out.extend_from_slice(props);
        out.extend_from_slice(raw_stream);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x767Au16.to_le_bytes());
        out
    }

    fn build_vzstd(data: &[u8]) -> Vec<u8> {
        let frame = ruzstd::encoding::compress_to_vec(
            data,
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        let mut out = Vec::new();
        out.extend_from_slice(b"VSZa");
        out.extend_from_slice(&[0u8; 4]);
        out.extend_from_slice(&frame);
        out.extend_from_slice(&[0u8; 15]);
        out
    }

    fn build_zip(name: &str, data: &[u8], deflate: bool) -> Vec<u8> {
        use std::io::Write as _;
        let (method, compressed): (u16, Vec<u8>) = if deflate {
            let mut encoder =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(data).unwrap();
            (8, encoder.finish().unwrap())
        } else {
            (0, data.to_vec())
        };
        let name_bytes = name.as_bytes();
        let mut out = Vec::new();
        // Local file header.
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&compressed);
        let cd_offset = out.len();
        // Central directory entry.
        out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(name_bytes);
        let cd_size = out.len() - cd_offset;
        // End of central directory.
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&(cd_size as u32).to_le_bytes());
        out.extend_from_slice(&(cd_offset as u32).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn push_segment(out: &mut Vec<u8>, magic: u32, body: &[u8]) {
        out.extend_from_slice(&magic.to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
    }

    #[test]
    fn valve_adler32_uses_zero_initial_value() {
        assert_eq!(valve_adler32(b""), 0);
        assert_eq!(valve_adler32(b"123456789"), 0x091501DD);
        let mut data = vec![0u8; 12_345];
        for (idx, byte) in data.iter_mut().enumerate() {
            *byte = (idx % 251) as u8;
        }
        // Independent reference with initial a = 0, b = 0.
        let mut a: u64 = 0;
        let mut b: u64 = 0;
        for byte in &data {
            a = (a + *byte as u64) % 65521;
            b = (b + a) % 65521;
        }
        assert_eq!(valve_adler32(&data) as u64, (b << 16) | a);
        // Standard Adler32 initial value differs (a = 1).
        let mut std_a: u64 = 1;
        let mut std_b: u64 = 0;
        for byte in b"123456789" {
            std_a = (std_a + *byte as u64) % 65521;
            std_b = (std_b + std_a) % 65521;
        }
        assert_ne!(valve_adler32(b"123456789") as u64, (std_b << 16) | std_a);
    }

    #[test]
    fn aes_ecb_and_cbc_roundtrip() {
        let mut block = *b"0123456789abcdef";
        let original = block;
        ecb_encrypt_block(&TEST_KEY, &mut block);
        assert_ne!(block, original);
        let mut decrypted = block;
        aes256_ecb_decrypt_block(&TEST_KEY, &mut decrypted).unwrap();
        assert_eq!(decrypted, original);

        let iv = test_iv();
        let plaintext = b"the quick brown fox jumps over the lazy dog";
        let ciphertext = cbc_encrypt_pkcs7(&TEST_KEY, &iv, plaintext);
        assert_eq!(ciphertext.len() % 16, 0);
        let decrypted = aes256_cbc_decrypt_pkcs7(&TEST_KEY, &iv, &ciphertext).unwrap();
        assert_eq!(decrypted, plaintext);

        let mut tampered = ciphertext.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        assert!(aes256_cbc_decrypt_pkcs7(&TEST_KEY, &iv, &tampered).is_err());
        assert!(aes256_cbc_decrypt_pkcs7(&TEST_KEY, &iv, &[0u8; 15]).is_err());

        let depot_payload = encrypt_depot_payload(&TEST_KEY, &iv, plaintext);
        assert_eq!(
            decrypt_depot_payload(&TEST_KEY, &depot_payload).unwrap(),
            plaintext
        );
        assert!(decrypt_depot_payload(&[0u8; 16], &depot_payload).is_err());
        assert!(decrypt_depot_payload(&TEST_KEY, &depot_payload[..17]).is_err());
    }

    #[test]
    fn encrypted_filename_decryption_and_normalization() {
        let iv = [0x11u8; 16];
        let mut plaintext = b"models\\props\\crate.mdl".to_vec();
        plaintext.extend_from_slice(&[0, 0, 0]);
        let encoded = encrypt_depot_string(&TEST_KEY, &iv, &plaintext);

        // Insert characters <= 0x20 that Steam occasionally pads into base64 strings.
        let mut noisy = String::new();
        for (idx, ch) in encoded.chars().enumerate() {
            if idx % 7 == 0 {
                noisy.push('\n');
            }
            if idx % 11 == 0 {
                noisy.push(' ');
            }
            noisy.push(ch);
        }
        noisy.push('\t');
        assert_eq!(
            decrypt_depot_string(&TEST_KEY, &noisy).unwrap(),
            "models/props/crate.mdl"
        );

        assert!(decrypt_depot_string(&TEST_KEY, "!!!not-base64!!!").is_err());
        assert!(decrypt_depot_string(&TEST_KEY, "").is_err());
        assert!(decrypt_depot_string(&[0u8; 31], &encoded).is_err());
        assert!(matches!(
            decode_manifest_text(true, &[], &encoded),
            Err(SteamError::Denied(_))
        ));
        assert_eq!(
            decode_manifest_text(false, &[], "addons\\a\\b.txt").unwrap(),
            "addons/a/b.txt"
        );
    }

    #[test]
    fn vzip_vzstd_and_zip_container_decompression() {
        let plaintext = b"native workshop chunk payload test data 0123456789".repeat(8);
        let vzip = build_vzip(&plaintext);
        assert_eq!(decompress_vzip(&vzip, plaintext.len()).unwrap(), plaintext);
        assert!(decompress_vzip(&vzip, plaintext.len() - 1).is_err());
        let mut bad_magic = vzip.clone();
        let last = bad_magic.len() - 1;
        bad_magic[last] ^= 0xFF;
        assert!(decompress_vzip(&bad_magic, plaintext.len()).is_err());

        let vzstd = build_vzstd(&plaintext);
        assert_eq!(decompress_vzstd(&vzstd, plaintext.len()).unwrap(), plaintext);
        assert!(decompress_vzstd(&vzstd, plaintext.len() - 1).is_err());
        assert!(decompress_vzstd(&vzstd[..20], plaintext.len()).is_err());

        for deflate in [false, true] {
            let zip = build_zip("manifest.bin", &plaintext, deflate);
            assert_eq!(unzip_first_entry(&zip, plaintext.len()).unwrap(), plaintext);
            assert!(unzip_first_entry(&zip, plaintext.len() - 1).is_err());
            assert_eq!(
                decompress_container(&zip, plaintext.len()).unwrap(),
                plaintext
            );
        }
        assert_eq!(
            decompress_container(&plaintext, plaintext.len()).unwrap(),
            plaintext
        );
        assert!(decompress_container(&plaintext, plaintext.len() - 1).is_err());
        assert!(unzip_first_entry(b"not a zip", 1024).is_err());
    }

    #[test]
    fn manifest_segments_parse_and_validate_metadata() {
        let mut mapping = FileMapping::new();
        mapping.set_filename("addons/test/lua/test.lua".to_owned());
        mapping.set_size(5);
        mapping.set_flags(0);
        mapping.set_sha_content(vec![0x22; 20]);
        let mut chunk = ProtoChunkData::new();
        chunk.set_sha(vec![0x11; 20]);
        chunk.set_crc(0x1234_5678);
        chunk.set_offset(0);
        chunk.set_cb_original(5);
        chunk.set_cb_compressed(5);
        mapping.chunks.push(chunk);
        let mut payload = ContentManifestPayload::new();
        payload.mappings.push(mapping);

        let mut metadata = ContentManifestMetadata::new();
        metadata.set_depot_id(4000);
        metadata.set_gid_manifest(0x0012_3456_789A_BCDE);
        metadata.set_filenames_encrypted(false);
        metadata.set_cb_disk_original(5);

        let mut bytes = Vec::new();
        push_segment(&mut bytes, MAGIC_MANIFEST_PAYLOAD, &payload.write_to_bytes().unwrap());
        push_segment(&mut bytes, MAGIC_MANIFEST_METADATA, &metadata.write_to_bytes().unwrap());
        push_segment(&mut bytes, MAGIC_MANIFEST_SIGNATURE, &[0xAA; 32]);
        bytes.extend_from_slice(&MAGIC_MANIFEST_END.to_le_bytes());

        let parsed = parse_manifest_segments(&bytes).unwrap();
        assert_eq!(parsed.payload.mappings.len(), 1);
        assert_eq!(parsed.payload.mappings[0].filename(), "addons/test/lua/test.lua");
        assert_eq!(parsed.metadata.depot_id(), 4000);
        assert!(parsed.signature_present);
        validate_manifest_metadata(&parsed.metadata, 4000, 0x0012_3456_789A_BCDE).unwrap();
        assert!(validate_manifest_metadata(&parsed.metadata, 4001, 0x0012_3456_789A_BCDE).is_err());
        assert!(validate_manifest_metadata(&parsed.metadata, 4000, 1).is_err());

        let mut no_end = bytes.clone();
        no_end.truncate(no_end.len() - 8);
        assert!(parse_manifest_segments(&no_end).is_err());
        let mut unknown = Vec::new();
        push_segment(&mut unknown, 0xDEAD_BEEF, &[]);
        assert!(parse_manifest_segments(&unknown).is_err());
        assert!(parse_manifest_segments(&bytes[..10]).is_err());
    }

    #[test]
    fn chunk_decode_and_verify_failures() {
        let plaintext = b"native workshop chunk payload test data 0123456789".repeat(8);
        let sha = sha1_bytes(&plaintext);
        let crc = valve_adler32(&plaintext);
        let chunk = ChunkData {
            sha: Some(sha.clone()),
            crc: Some(crc),
            cb_original: Some(plaintext.len() as u32),
            cb_compressed: Some(plaintext.len() as u32),
            ..Default::default()
        };

        let containers = vec![
            plaintext.clone(),
            build_vzip(&plaintext),
            build_vzstd(&plaintext),
            build_zip("chunk", &plaintext, false),
            build_zip("chunk", &plaintext, true),
        ];
        for container in containers {
            let encoded = encrypt_depot_payload(&TEST_KEY, &test_iv(), &container);
            let decoded = decode_chunk_payload(&TEST_KEY, &encoded, &chunk).unwrap();
            assert_eq!(decoded, plaintext);
        }

        let raw_container = encrypt_depot_payload(&TEST_KEY, &test_iv(), &plaintext);
        let mut bad_crc = chunk.clone();
        bad_crc.set_crc(crc ^ 1);
        assert!(matches!(
            decode_chunk_payload(&TEST_KEY, &raw_container, &bad_crc),
            Err(SteamError::Protocol(_))
        ));
        let mut bad_sha = chunk.clone();
        bad_sha.sha = Some(vec![0u8; 20]);
        assert!(matches!(
            decode_chunk_payload(&TEST_KEY, &raw_container, &bad_sha),
            Err(SteamError::Protocol(_))
        ));
        let mut bad_len = chunk.clone();
        bad_len.set_cb_original(plaintext.len() as u32 + 1);
        assert!(matches!(
            decode_chunk_payload(&TEST_KEY, &raw_container, &bad_len),
            Err(SteamError::Protocol(_))
        ));
        assert!(decode_chunk_payload(&[0u8; 32], &raw_container, &chunk).is_err());
        assert!(decode_chunk_payload(&TEST_KEY, &raw_container[..10], &chunk).is_err());
    }

    #[test]
    fn manifest_path_safety() {
        assert_eq!(
            sanitize_manifest_path("materials/foo.vmt").unwrap(),
            PathBuf::from("materials").join("foo.vmt")
        );
        assert_eq!(
            sanitize_manifest_path("models\\props\\a.bsp").unwrap(),
            PathBuf::from("models").join("props").join("a.bsp")
        );
        let rejected = [
            "",
            "/etc/passwd",
            "\\Windows\\system32\\cmd.exe",
            "C:\\Windows\\win.ini",
            "C:/Windows/win.ini",
            "\\\\server\\share\\file",
            "//server/share/file",
            "..\\escape.txt",
            "../escape.txt",
            "a/../../b",
            "a/./b",
            "a//b",
            "a/b/",
            "a\0b",
            "CON",
            "con.txt",
            "NUL",
            "aux.log",
            "COM1",
            "lpt9.txt",
            "foo.",
            "foo ",
            "dir./file",
            "dir /file",
            "file:stream",
            "a\u{1}b",
        ];
        for raw in rejected {
            assert!(
                sanitize_manifest_path(raw).is_err(),
                "path should be rejected: {raw:?}"
            );
        }
    }

    #[test]
    fn cdn_server_selection_and_urls() {
        let servers = vec![
            CdnServer {
                server_type: "CDN".into(),
                host: "cdn-a.example.com:80".into(),
                vhost: "cdn-a.example.com".into(),
                https_support: "mandatory".into(),
                weighted_load: 5.0,
                allowed_app_ids: vec![],
            },
            CdnServer {
                server_type: "SteamCache".into(),
                host: "cache-b.example.com:80".into(),
                vhost: "cache-b.example.com".into(),
                https_support: "optional".into(),
                weighted_load: 1.5,
                allowed_app_ids: vec![4000, 440],
            },
            CdnServer {
                server_type: "CDN".into(),
                host: "cdn-c.example.com".into(),
                vhost: "".into(),
                https_support: "none".into(),
                weighted_load: 0.5,
                allowed_app_ids: vec![730],
            },
            CdnServer {
                server_type: "SteamCache".into(),
                host: "cache-d.example.com".into(),
                vhost: "".into(),
                https_support: "none".into(),
                weighted_load: 0.1,
                allowed_app_ids: vec![4000],
            },
            CdnServer {
                server_type: "Other".into(),
                host: "other.example.com".into(),
                vhost: "".into(),
                https_support: "mandatory".into(),
                weighted_load: 0.0,
                allowed_app_ids: vec![],
            },
        ];
        let selected = select_cdn_servers(servers, 4000);
        assert_eq!(selected.len(), 3);
        assert_eq!(selected[0].endpoint_host(), "cache-d.example.com");
        assert_eq!(selected[1].endpoint_host(), "cache-b.example.com");
        assert_eq!(selected[2].endpoint_host(), "cdn-a.example.com");
        assert_eq!(selected[0].scheme(), "http");
        assert_eq!(selected[1].scheme(), "https");
        assert_eq!(selected[2].scheme(), "https");
        assert_eq!(
            build_manifest_url(&selected[1], 4000, 123456, Some(987654)),
            "https://cache-b.example.com/depot/4000/manifest/123456/5/987654"
        );
        assert_eq!(
            build_manifest_url(&selected[1], 4000, 123456, None),
            "https://cache-b.example.com/depot/4000/manifest/123456/5"
        );
        assert_eq!(
            build_manifest_url(&selected[1], 4000, 123456, Some(0)),
            "https://cache-b.example.com/depot/4000/manifest/123456/5"
        );
        assert_eq!(
            build_chunk_url(&selected[1], 4000, "0123456789abcdef0123456789abcdef01234567"),
            "https://cache-b.example.com/depot/4000/chunk/0123456789abcdef0123456789abcdef01234567"
        );
        let json = serde_json::json!({
            "type": "CDN",
            "host": "h.example.com:80",
            "vhost": "v.example.com",
            "https_support": "mandatory",
            "weighted_load": 2.5,
            "allowed_app_ids": [4000]
        });
        let parsed = CdnServer::from_json(&json).unwrap();
        assert_eq!(parsed.endpoint_host(), "v.example.com");
        assert_eq!(parsed.weighted_load, 2.5);
        assert_eq!(parsed.allowed_app_ids, vec![4000]);
    }

    #[test]
    fn cdn_token_append_and_redirect_validation() {
        let server = CdnServer {
            server_type: "CDN".into(),
            host: "dl.example.com".into(),
            vhost: "dl.example.com".into(),
            https_support: "unavailable".into(),
            weighted_load: 50.0,
            allowed_app_ids: vec![],
        };
        let base = "http://dl.example.com/depot/4000/manifest/1/5/2";
        let mut tokens = HashMap::new();
        assert_eq!(append_cdn_token(base, &server, &tokens), base);
        tokens.insert("dl.example.com".to_owned(), "?t=123&k=abc".to_owned());
        assert_eq!(
            append_cdn_token(base, &server, &tokens),
            "http://dl.example.com/depot/4000/manifest/1/5/2?t=123&k=abc"
        );
        let mut bare = HashMap::new();
        bare.insert("dl.example.com".to_owned(), "t=123".to_owned());
        assert_eq!(
            append_cdn_token(base, &server, &bare),
            "http://dl.example.com/depot/4000/manifest/1/5/2?t=123"
        );

        assert_eq!(
            resolve_cdn_redirect(base, "http://dl1.example.com/next?t=1", "manifest", "dl.example.com")
                .unwrap(),
            "http://dl1.example.com/next?t=1"
        );
        assert_eq!(
            resolve_cdn_redirect(base, "https://dl1.example.com/next", "manifest", "dl.example.com")
                .unwrap(),
            "https://dl1.example.com/next"
        );
        assert_eq!(
            resolve_cdn_redirect(base, "/relative/path", "manifest", "dl.example.com").unwrap(),
            "http://dl.example.com/relative/path"
        );
        assert!(resolve_cdn_redirect(base, "file:///etc/passwd", "manifest", "dl.example.com").is_err());
        assert!(resolve_cdn_redirect(base, "http://127.0.0.1/secret", "manifest", "dl.example.com").is_err());
        assert!(resolve_cdn_redirect(base, "http://localhost/secret", "manifest", "dl.example.com").is_err());
        assert!(resolve_cdn_redirect(base, "http://[::1]/secret", "manifest", "dl.example.com").is_err());
        assert!(resolve_cdn_redirect(base, "http://bad host/x", "manifest", "dl.example.com").is_err());
        assert!(resolve_cdn_redirect(
            "https://dl.example.com/depot/4000/manifest/1/5/2",
            "http://dl1.example.com/next",
            "manifest",
            "dl.example.com"
        )
        .is_err());
        assert!(resolve_cdn_redirect(
            "https://dl.example.com/depot/4000/manifest/1/5/2",
            "https://evil.unrelated.org/next",
            "manifest",
            "dl.example.com"
        )
        .is_err());
        assert!(resolve_cdn_redirect(
            "https://dl.example.com/depot/4000/manifest/1/5/2",
            "https://cache1.steamcontent.com/depot/4000/chunk/abc",
            "chunk",
            "dl.example.com"
        )
        .is_ok());
    }
}
