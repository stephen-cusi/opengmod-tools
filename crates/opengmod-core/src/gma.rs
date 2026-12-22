//! Zero-extract binary parser for Garry's Mod Archive (`GMAD` v1/v2/v3) files
//! and graceful detection for legacy `*_legacy.bin` archives.

use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{CoreError, CoreResult};

const GMAD_MAGIC: &[u8; 4] = b"GMAD";
const MAX_CSTR_BYTES: usize = 1024 * 1024;
const MAX_FILE_ENTRIES: usize = 200_000;

/// One file entry recorded in the GMA header table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GmaFileEntry {
    pub index: u32,
    pub name: String,
    pub size: u64,
    pub crc: u32,
}

/// Optional structured JSON fields parsed from a GMA `description` string.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GmaDescription {
    #[serde(default)]
    pub description: Option<String>,
    #[serde(rename = "type", default)]
    pub addon_type: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub ignore: Vec<String>,
}

/// Metadata and file table extracted without unpacking archive payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GmaInfo {
    pub path: PathBuf,
    pub format_version: u8,
    pub steamid: u64,
    pub timestamp: u64,
    pub required_content: Vec<String>,
    pub title: String,
    pub description_raw: String,
    pub description_parsed: Option<GmaDescription>,
    pub author: String,
    pub addon_version: i32,
    pub files: Vec<GmaFileEntry>,
    pub total_file_size: u64,
    pub is_legacy_bin: bool,
    pub legacy_note: Option<String>,
}

/// Returns true if the filename matches the legacy Workshop `*_legacy.bin` pattern.
pub fn is_legacy_bin(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.to_ascii_lowercase().ends_with("_legacy.bin"))
}

fn read_u8<R: Read>(r: &mut R) -> CoreResult<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)
        .map_err(|e| CoreError::invalid_format("GMAD", format!("unexpected EOF reading u8: {e}")))?;
    Ok(b[0])
}

fn read_u32<R: Read>(r: &mut R) -> CoreResult<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)
        .map_err(|e| CoreError::invalid_format("GMAD", format!("unexpected EOF reading u32: {e}")))?;
    Ok(u32::from_le_bytes(b))
}

fn read_i32<R: Read>(r: &mut R) -> CoreResult<i32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)
        .map_err(|e| CoreError::invalid_format("GMAD", format!("unexpected EOF reading i32: {e}")))?;
    Ok(i32::from_le_bytes(b))
}

fn read_u64<R: Read>(r: &mut R) -> CoreResult<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)
        .map_err(|e| CoreError::invalid_format("GMAD", format!("unexpected EOF reading u64: {e}")))?;
    Ok(u64::from_le_bytes(b))
}

fn read_i64<R: Read>(r: &mut R) -> CoreResult<i64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)
        .map_err(|e| CoreError::invalid_format("GMAD", format!("unexpected EOF reading i64: {e}")))?;
    Ok(i64::from_le_bytes(b))
}

fn read_cstr<R: Read>(r: &mut R) -> CoreResult<String> {
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    loop {
        r.read_exact(&mut b).map_err(|e| {
            CoreError::invalid_format("GMAD", format!("unexpected EOF reading string: {e}"))
        })?;
        if b[0] == 0 {
            break;
        }
        if buf.len() >= MAX_CSTR_BYTES {
            return Err(CoreError::invalid_format(
                "GMAD",
                "string field exceeds maximum allowed size",
            ));
        }
        buf.push(b[0]);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn legacy_placeholder(path: PathBuf) -> GmaInfo {
    let title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("legacy_addon")
        .to_string();
    GmaInfo {
        path,
        format_version: 0,
        steamid: 0,
        timestamp: 0,
        required_content: Vec::new(),
        title,
        description_raw: String::new(),
        description_parsed: None,
        author: String::new(),
        addon_version: 0,
        files: Vec::new(),
        total_file_size: 0,
        is_legacy_bin: true,
        legacy_note: Some(
            "Legacy Workshop archive (*_legacy.bin); LZMA/legacy payload is not extracted."
                .to_string(),
        ),
    }
}

/// Parses a `GMAD` header and file table from any `Read` stream without reading file payloads.
pub fn read_gma_info_from_reader<R: Read>(mut reader: R, path: PathBuf) -> CoreResult<GmaInfo> {
    let legacy_name = is_legacy_bin(&path);

    let mut magic = [0u8; 4];
    if let Err(e) = reader.read_exact(&mut magic) {
        if legacy_name {
            return Ok(legacy_placeholder(path));
        }
        return Err(CoreError::invalid_format(
            "GMAD",
            format!("unable to read header magic: {e}"),
        ));
    }

    if &magic != GMAD_MAGIC {
        if legacy_name {
            return Ok(legacy_placeholder(path));
        }
        return Err(CoreError::invalid_format(
            "GMAD",
            format!("invalid magic bytes: {magic:?}"),
        ));
    }

    let format_version = read_u8(&mut reader)?;
    if !(1..=3).contains(&format_version) {
        return Err(CoreError::invalid_format(
            "GMAD",
            format!("unsupported GMAD version: {format_version}"),
        ));
    }

    let steamid = read_u64(&mut reader)?;
    let timestamp = read_u64(&mut reader)?;

    let mut required_content = Vec::new();
    if format_version > 1 {
        loop {
            let item = read_cstr(&mut reader)?;
            if item.is_empty() {
                break;
            }
            required_content.push(item);
        }
    }

    let title = read_cstr(&mut reader)?;
    let description_raw = read_cstr(&mut reader)?;
    let description_parsed = serde_json::from_str::<GmaDescription>(&description_raw).ok();
    let author = read_cstr(&mut reader)?;
    let addon_version = read_i32(&mut reader)?;

    let mut files = Vec::new();
    let mut total_file_size = 0u64;
    loop {
        let index = read_u32(&mut reader)?;
        if index == 0 {
            break;
        }
        if files.len() >= MAX_FILE_ENTRIES {
            return Err(CoreError::invalid_format(
                "GMAD",
                "file table exceeds maximum entry limit",
            ));
        }
        let name = read_cstr(&mut reader)?;
        let size_signed = read_i64(&mut reader)?;
        if size_signed < 0 {
            return Err(CoreError::invalid_format(
                "GMAD",
                format!("negative file size for '{name}': {size_signed}"),
            ));
        }
        let size = size_signed as u64;
        let crc = read_u32(&mut reader)?;
        total_file_size = total_file_size.saturating_add(size);
        files.push(GmaFileEntry {
            index,
            name,
            size,
            crc,
        });
    }

    Ok(GmaInfo {
        path,
        format_version,
        steamid,
        timestamp,
        required_content,
        title,
        description_raw,
        description_parsed,
        author,
        addon_version,
        files,
        total_file_size,
        is_legacy_bin: legacy_name,
        legacy_note: legacy_name.then(|| "Legacy filename carrying GMAD header.".to_string()),
    })
}

/// Parses a `GMAD` header and file table from an in-memory byte slice.
pub fn parse_gma_bytes(bytes: &[u8], path: PathBuf) -> CoreResult<GmaInfo> {
    read_gma_info_from_reader(Cursor::new(bytes), path)
}

/// Opens a `.gma` or `*_legacy.bin` file and reads only its header metadata and file list.
pub fn read_gma_info(path: &Path) -> CoreResult<GmaInfo> {
    if !path.exists() {
        return Err(CoreError::NotFound(path.to_path_buf()));
    }
    let file = File::open(path).map_err(|e| CoreError::io(path, e))?;
    let reader = BufReader::new(file);
    read_gma_info_from_reader(reader, path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn build_synthetic_gma(version: u8, title: &str, desc: &str, author: &str) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"GMAD");
        buf.push(version);
        buf.extend_from_slice(&76561198012345678u64.to_le_bytes());
        buf.extend_from_slice(&1700000000u64.to_le_bytes());
        if version > 1 {
            buf.extend_from_slice(b"cstrike\0");
            buf.push(0);
        }
        buf.extend_from_slice(title.as_bytes());
        buf.push(0);
        buf.extend_from_slice(desc.as_bytes());
        buf.push(0);
        buf.extend_from_slice(author.as_bytes());
        buf.push(0);
        buf.extend_from_slice(&2i32.to_le_bytes());

        // Entry 1
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(b"lua/autorun/hello.lua\0");
        buf.extend_from_slice(&42i64.to_le_bytes());
        buf.extend_from_slice(&0xDEADBEEFu32.to_le_bytes());

        // Entry 2
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(b"materials/test/tex.vmt\0");
        buf.extend_from_slice(&100i64.to_le_bytes());
        buf.extend_from_slice(&0x12345678u32.to_le_bytes());

        // End of file table
        buf.extend_from_slice(&0u32.to_le_bytes());
        // Dummy payload bytes that must not be parsed
        buf.extend_from_slice(&vec![0xAAu8; 142]);
        buf
    }

    #[test]
    fn parses_gmad_v1_v2_v3() {
        let desc = r#"{"description":"Sample","type":"tool","tags":["fun","build"]}"#;
        for version in [1u8, 2u8, 3u8] {
            let bytes = build_synthetic_gma(version, "Test Addon", desc, "AuthorName");
            let info = parse_gma_bytes(&bytes, PathBuf::from("test.gma")).unwrap();
            assert_eq!(info.format_version, version);
            assert_eq!(info.steamid, 76561198012345678);
            assert_eq!(info.timestamp, 1700000000);
            assert_eq!(info.title, "Test Addon");
            assert_eq!(info.author, "AuthorName");
            assert_eq!(info.addon_version, 2);
            assert_eq!(info.files.len(), 2);
            assert_eq!(info.total_file_size, 142);
            assert_eq!(info.files[0].name, "lua/autorun/hello.lua");
            assert_eq!(info.files[0].crc, 0xDEADBEEF);
            assert!(!info.is_legacy_bin);
            let parsed = info.description_parsed.unwrap();
            assert_eq!(parsed.addon_type.as_deref(), Some("tool"));
            assert_eq!(parsed.tags, vec!["fun", "build"]);
            if version > 1 {
                assert_eq!(info.required_content, vec!["cstrike"]);
            } else {
                assert!(info.required_content.is_empty());
            }
        }
    }

    #[test]
    fn rejects_invalid_magic_and_version() {
        assert!(parse_gma_bytes(b"NOPE\x03", PathBuf::from("bad.gma")).is_err());
        assert!(parse_gma_bytes(b"GMAD\x09", PathBuf::from("bad.gma")).is_err());
    }

    #[test]
    fn handles_legacy_bin_gracefully() {
        let dir = tempdir().unwrap();
        let legacy = dir.path().join("12345_legacy.bin");
        std::fs::write(&legacy, b"\x5d\x00\x00\x80\x00not_gmad").unwrap();

        let info = read_gma_info(&legacy).unwrap();
        assert!(info.is_legacy_bin);
        assert_eq!(info.format_version, 0);
        assert!(info.legacy_note.is_some());
        assert!(info.files.is_empty());
    }
}
