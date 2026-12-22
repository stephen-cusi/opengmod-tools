use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::validate_steamid64;
use crate::error::{SteamError, SteamResult};

/// Maximum accepted avatar JPEG size (matches `steam_signin.py`).
pub const MAX_AVATAR_BYTES: usize = 128 * 1024;

/// VDF file name stored under `<game_dir>/cfg/`.
pub const PROFILE_VDF_FILENAME: &str = "hl2sb_steam_profile.vdf";

/// Allow-listed Steam avatar CDN origins (matches `steam_signin.py`).
pub const STEAM_AVATAR_ORIGINS: &[&str] = &[
    "https://avatars.steamstatic.com",
    "https://avatars.akamai.steamstatic.com",
    "https://avatars.cloudflare.steamstatic.com",
    "https://avatars.fastly.steamstatic.com",
    "https://steamcdn-a.akamaihd.net",
];

/// Local display profile compatible with `garrysmod/cfg/hl2sb_steam_profile.vdf`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerProfile {
    pub steamid64: String,
    pub personaname: Option<String>,
    /// Local avatar file name inside `cfg/`, e.g. `hl2sb_steam_avatar_<id>.jpg`.
    pub avatar: Option<String>,
    /// Optional remote avatar URL (not persisted inside the VDF).
    pub avatar_url: Option<String>,
}

impl PlayerProfile {
    pub fn new(
        steamid64: impl Into<String>,
        personaname: Option<String>,
        avatar_url: Option<String>,
    ) -> SteamResult<Self> {
        let steamid64 = steamid64.into();
        if !validate_steamid64(&steamid64) {
            return Err(SteamError::InvalidInput(format!(
                "invalid SteamID64: {steamid64}"
            )));
        }
        let personaname = personaname.as_deref().and_then(sanitize_personaname);
        let avatar_url = avatar_url
            .as_deref()
            .and_then(validate_steam_avatar_url)
            .map(ToOwned::to_owned);
        Ok(Self {
            steamid64,
            personaname,
            avatar: None,
            avatar_url,
        })
    }
}

/// Sanitize a Steam display name to printable characters, capped at 128 chars.
pub fn sanitize_personaname(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .take(128)
        .filter(|ch| !ch.is_control())
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Validate a Steam avatar URL against `STEAM_AVATAR_ORIGINS` and path pattern.
///
/// Expected path formats (matching `steam_signin.py`):
/// - `/<40 hex>[_medium|_full].jpg`
/// - `/steamcommunity/public/images/avatars/<2 hex>/<40 hex>[_medium|_full].jpg`
pub fn validate_steam_avatar_url(url: &str) -> Option<&str> {
    if url.len() > 200 {
        return None;
    }
    let path = STEAM_AVATAR_ORIGINS
        .iter()
        .find_map(|origin| url.strip_prefix(origin))?;
    if is_valid_avatar_path(path) {
        Some(url)
    } else {
        None
    }
}

fn is_valid_avatar_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let filename = if let Some(after_prefix) =
        rest.strip_prefix("steamcommunity/public/images/avatars/")
    {
        let Some((dir, file)) = after_prefix.split_once('/') else {
            return false;
        };
        if dir.len() != 2 || !dir.bytes().all(is_lower_hex) {
            return false;
        }
        file
    } else {
        rest
    };

    let Some(stem) = filename.strip_suffix(".jpg") else {
        return false;
    };
    let hash = stem
        .strip_suffix("_medium")
        .or_else(|| stem.strip_suffix("_full"))
        .unwrap_or(stem);
    hash.len() == 40 && hash.bytes().all(is_lower_hex)
}

fn is_lower_hex(b: u8) -> bool {
    b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
}

/// Validate that bytes represent a JPEG image within `MAX_AVATAR_BYTES`.
pub fn validate_avatar_jpeg(bytes: &[u8]) -> SteamResult<()> {
    if bytes.is_empty() || bytes.len() > MAX_AVATAR_BYTES {
        return Err(SteamError::InvalidInput(format!(
            "avatar size {} bytes exceeds allowed limit of {} bytes",
            bytes.len(),
            MAX_AVATAR_BYTES
        )));
    }
    if !bytes.starts_with(&[0xFF, 0xD8, 0xFF]) || !bytes.ends_with(&[0xFF, 0xD9]) {
        return Err(SteamError::InvalidInput(
            "avatar data is not a valid JPEG image".into(),
        ));
    }
    Ok(())
}

/// Return the standard local avatar file name for a SteamID64.
pub fn avatar_filename(steamid64: &str) -> String {
    format!("hl2sb_steam_avatar_{steamid64}.jpg")
}

/// Download avatar bytes from an allow-listed Steam CDN host without redirects.
pub async fn fetch_avatar_bytes(client: &reqwest::Client, url: &str) -> SteamResult<Vec<u8>> {
    let validated = validate_steam_avatar_url(url).ok_or_else(|| {
        SteamError::InvalidInput("avatar URL is not on an allow-listed Steam CDN host".into())
    })?;
    let response = client
        .get(validated)
        .header(reqwest::header::ACCEPT, "image/jpeg")
        .send()
        .await
        .map_err(|err| SteamError::Network(err.to_string()))?;

    if response.status() != reqwest::StatusCode::OK {
        return Err(SteamError::Network(format!(
            "avatar endpoint returned HTTP {}",
            response.status()
        )));
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let media_type = content_type.split(';').next().unwrap_or("").trim();
    if !media_type.eq_ignore_ascii_case("image/jpeg") {
        return Err(SteamError::Protocol(format!(
            "unexpected avatar content-type: {media_type}"
        )));
    }
    if let Some(len) = response.content_length() {
        if len > MAX_AVATAR_BYTES as u64 {
            return Err(SteamError::InvalidInput(format!(
                "avatar exceeds max size of {MAX_AVATAR_BYTES} bytes"
            )));
        }
    }

    let bytes = response
        .bytes()
        .await
        .map_err(|err| SteamError::Network(err.to_string()))?;
    validate_avatar_jpeg(&bytes)?;
    Ok(bytes.to_vec())
}

fn escape_vdf_value(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn unescape_vdf_value(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            } else {
                out.push('\\');
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Format a `PlayerProfile` in exact `hl2sb_steam_profile.vdf` syntax.
pub fn format_profile_vdf(profile: &PlayerProfile) -> String {
    let mut lines = Vec::with_capacity(6);
    lines.push("\"SteamBrowserProfile\"".to_owned());
    lines.push("{".to_owned());
    lines.push(format!(
        "\t\"steamid64\" \"{}\"",
        escape_vdf_value(&profile.steamid64)
    ));
    if let Some(name) = &profile.personaname {
        lines.push(format!("\t\"personaname\" \"{}\"", escape_vdf_value(name)));
    }
    if let Some(avatar) = &profile.avatar {
        lines.push(format!("\t\"avatar\" \"{}\"", escape_vdf_value(avatar)));
    }
    lines.push("}".to_owned());
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// Parse `hl2sb_steam_profile.vdf` text into a `PlayerProfile`.
pub fn parse_profile_vdf(content: &str) -> SteamResult<PlayerProfile> {
    let tokens = tokenize_vdf(content)?;
    let mut idx = 0usize;
    let root = tokens
        .get(idx)
        .ok_or_else(|| SteamError::Serialization("empty profile VDF".into()))?;
    if !root.eq_ignore_ascii_case("SteamBrowserProfile") {
        return Err(SteamError::Serialization(format!(
            "unexpected VDF root key: {root}"
        )));
    }
    idx += 1;
    if tokens.get(idx).map(String::as_str) != Some("{") {
        return Err(SteamError::Serialization(
            "expected '{' after SteamBrowserProfile".into(),
        ));
    }
    idx += 1;

    let mut map = BTreeMap::new();
    while idx < tokens.len() {
        let key = &tokens[idx];
        if key == "}" {
            break;
        }
        let val = tokens.get(idx + 1).ok_or_else(|| {
            SteamError::Serialization(format!("missing value for VDF key '{key}'"))
        })?;
        map.insert(key.to_ascii_lowercase(), val.clone());
        idx += 2;
    }

    let steamid64 = map
        .remove("steamid64")
        .ok_or_else(|| SteamError::Serialization("missing steamid64 in profile VDF".into()))?;
    if !validate_steamid64(&steamid64) {
        return Err(SteamError::Serialization(format!(
            "invalid steamid64 in profile VDF: {steamid64}"
        )));
    }

    let personaname = map.remove("personaname").and_then(|v| sanitize_personaname(&v));
    let avatar = map.remove("avatar").filter(|v| !v.trim().is_empty());

    Ok(PlayerProfile {
        steamid64,
        personaname,
        avatar,
        avatar_url: None,
    })
}

fn tokenize_vdf(input: &str) -> SteamResult<Vec<String>> {
    let mut tokens = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_whitespace() {
            continue;
        }
        if ch == '/' && chars.peek() == Some(&'/') {
            for next in chars.by_ref() {
                if next == '\n' {
                    break;
                }
            }
            continue;
        }
        if ch == '{' || ch == '}' {
            tokens.push(ch.to_string());
            continue;
        }
        if ch == '"' {
            let mut raw = String::new();
            let mut closed = false;
            while let Some(inner) = chars.next() {
                if inner == '\\' {
                    raw.push('\\');
                    if let Some(escaped) = chars.next() {
                        raw.push(escaped);
                    }
                } else if inner == '"' {
                    closed = true;
                    break;
                } else {
                    raw.push(inner);
                }
            }
            if !closed {
                return Err(SteamError::Serialization("unterminated quote in VDF".into()));
            }
            tokens.push(unescape_vdf_value(&raw));
            continue;
        }
        let mut bare = String::from(ch);
        while let Some(&next) = chars.peek() {
            if next.is_whitespace() || next == '{' || next == '}' || next == '"' {
                break;
            }
            bare.push(next);
            chars.next();
        }
        tokens.push(bare);
    }
    Ok(tokens)
}

/// Read `<game_dir>/cfg/hl2sb_steam_profile.vdf`.
pub fn read_profile_vdf(game_dir: &Path) -> SteamResult<PlayerProfile> {
    let path = game_dir.join("cfg").join(PROFILE_VDF_FILENAME);
    read_profile_vdf_at(&path)
}

/// Read a Steam profile VDF from an explicit file path.
pub fn read_profile_vdf_at(path: &Path) -> SteamResult<PlayerProfile> {
    let content = fs::read_to_string(path)?;
    parse_profile_vdf(&content)
}

fn atomic_write_bytes(path: &Path, data: &[u8]) -> SteamResult<()> {
    let parent = path
        .parent()
        .ok_or_else(|| SteamError::InvalidInput("target path has no parent directory".into()))?;
    fs::create_dir_all(parent)?;
    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("steam_profile"),
        Uuid::new_v4().simple()
    );
    let tmp_path = parent.join(tmp_name);

    let write_res = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(SteamError::Io(err));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        // On Windows, `rename` may fail if destination exists on older filesystems; replace explicitly.
        if path.exists() {
            let _ = fs::remove_file(path);
            if let Err(retry_err) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(SteamError::Io(retry_err));
            }
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(SteamError::Io(err));
        }
    }
    Ok(())
}

/// Atomically write `<game_dir>/cfg/hl2sb_steam_profile.vdf` and optional avatar JPEG.
pub fn write_profile_vdf_atomic(
    game_dir: &Path,
    profile: &PlayerProfile,
    avatar_bytes: Option<&[u8]>,
) -> SteamResult<PathBuf> {
    if !validate_steamid64(&profile.steamid64) {
        return Err(SteamError::InvalidInput(format!(
            "invalid SteamID64: {}",
            profile.steamid64
        )));
    }
    let cfg_dir = game_dir.join("cfg");
    fs::create_dir_all(&cfg_dir)?;

    let mut to_write = profile.clone();
    if let Some(bytes) = avatar_bytes {
        validate_avatar_jpeg(bytes)?;
        let file_name = avatar_filename(&profile.steamid64);
        atomic_write_bytes(&cfg_dir.join(&file_name), bytes)?;
        to_write.avatar = Some(file_name);
    }

    let vdf_path = cfg_dir.join(PROFILE_VDF_FILENAME);
    let content = format_profile_vdf(&to_write);
    atomic_write_bytes(&vdf_path, content.as_bytes())?;
    Ok(vdf_path)
}
