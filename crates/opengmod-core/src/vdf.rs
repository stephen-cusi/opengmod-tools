//! Lightweight Source KeyValues (VDF) parser and writer.
//!
//! Supports `//` line comments, quoted and unquoted tokens, nested blocks,
//! duplicate keys, and preservation of unknown entries.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{atomic_write, CoreError, CoreResult};

/// A parsed Source KeyValues node value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum VdfNode {
    Str(String),
    Block(Vec<VdfEntry>),
}

/// Alias kept for clarity alongside `VdfNode`.
pub type VdfValue = VdfNode;

/// A single key/value pair inside a VDF document or block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VdfEntry {
    pub key: String,
    pub value: VdfNode,
}

/// Root container of a KeyValues document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VdfDocument {
    pub entries: Vec<VdfEntry>,
}

impl VdfDocument {
    /// Finds the first entry matching `key` case-insensitively.
    pub fn get(&self, key: &str) -> Option<&VdfNode> {
        self.entries
            .iter()
            .find(|e| e.key.eq_ignore_ascii_case(key))
            .map(|e| &e.value)
    }

    /// Finds the first mutable entry matching `key` case-insensitively.
    pub fn get_mut(&mut self, key: &str) -> Option<&mut VdfNode> {
        self.entries
            .iter_mut()
            .find(|e| e.key.eq_ignore_ascii_case(key))
            .map(|e| &mut e.value)
    }

    /// Replaces the first matching entry (case-insensitive) or appends a new one.
    pub fn set(&mut self, key: impl Into<String>, value: VdfNode) {
        let key = key.into();
        for entry in &mut self.entries {
            if entry.key.eq_ignore_ascii_case(&key) {
                entry.value = value;
                return;
            }
        }
        self.entries.push(VdfEntry { key, value });
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Str(String),
    OpenBrace,
    CloseBrace,
}

fn tokenize(input: &str) -> CoreResult<Vec<Token>> {
    let mut tokens = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;

    // Skip UTF-8 BOM if present.
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        i = 3;
    }

    while i < bytes.len() {
        let ch = bytes[i];
        if ch.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment `// ...`
        if ch == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if ch == b'{' {
            tokens.push(Token::OpenBrace);
            i += 1;
            continue;
        }
        if ch == b'}' {
            tokens.push(Token::CloseBrace);
            i += 1;
            continue;
        }
        if ch == b'"' {
            i += 1;
            let start_pos = i;
            let mut buf = String::new();
            let mut closed = false;
            while i < bytes.len() {
                let c = input[i..].chars().next().unwrap();
                let clen = c.len_utf8();
                if c == '"' {
                    i += clen;
                    closed = true;
                    break;
                }
                if c == '\\' && i + clen < bytes.len() {
                    let next = input[i + clen..].chars().next().unwrap();
                    let nlen = next.len_utf8();
                    match next {
                        '"' => {
                            buf.push('"');
                            i += clen + nlen;
                            continue;
                        }
                        '\\' => {
                            buf.push('\\');
                            i += clen + nlen;
                            continue;
                        }
                        // Preserve Windows paths like `D:\Steam\steamapps` verbatim.
                        _ => {
                            buf.push('\\');
                            i += clen;
                            continue;
                        }
                    }
                }
                buf.push(c);
                i += clen;
            }
            if !closed {
                return Err(CoreError::invalid_format(
                    "VDF",
                    format!("unterminated quoted string starting at byte {start_pos}"),
                ));
            }
            tokens.push(Token::Str(buf));
            continue;
        }

        // Unquoted token
        let mut buf = String::new();
        while i < bytes.len() {
            let c = input[i..].chars().next().unwrap();
            if c.is_whitespace() || c == '{' || c == '}' || c == '"' {
                break;
            }
            if c == '/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                break;
            }
            buf.push(c);
            i += c.len_utf8();
        }
        if !buf.is_empty() {
            tokens.push(Token::Str(buf));
        }
    }

    Ok(tokens)
}

fn parse_entries(tokens: &[Token], pos: &mut usize, expect_close: bool) -> CoreResult<Vec<VdfEntry>> {
    let mut entries = Vec::new();
    while *pos < tokens.len() {
        match &tokens[*pos] {
            Token::CloseBrace => {
                if expect_close {
                    *pos += 1;
                    return Ok(entries);
                }
                return Err(CoreError::invalid_format("VDF", "unexpected '}'"));
            }
            Token::OpenBrace => {
                return Err(CoreError::invalid_format("VDF", "unexpected '{' without key"));
            }
            Token::Str(key) => {
                let key = key.clone();
                *pos += 1;
                if *pos >= tokens.len() {
                    return Err(CoreError::invalid_format(
                        "VDF",
                        format!("missing value for key '{key}'"),
                    ));
                }
                let value = match &tokens[*pos] {
                    Token::Str(s) => {
                        *pos += 1;
                        VdfNode::Str(s.clone())
                    }
                    Token::OpenBrace => {
                        *pos += 1;
                        let nested = parse_entries(tokens, pos, true)?;
                        VdfNode::Block(nested)
                    }
                    Token::CloseBrace => {
                        return Err(CoreError::invalid_format(
                            "VDF",
                            format!("missing value for key '{key}' before '}}'"),
                        ));
                    }
                };
                entries.push(VdfEntry { key, value });
            }
        }
    }

    if expect_close {
        return Err(CoreError::invalid_format("VDF", "unterminated block, missing '}'"));
    }

    Ok(entries)
}

/// Parses a Source KeyValues document string.
pub fn parse_vdf(input: &str) -> CoreResult<VdfDocument> {
    let tokens = tokenize(input)?;
    let mut pos = 0usize;
    let entries = parse_entries(&tokens, &mut pos, false)?;
    Ok(VdfDocument { entries })
}

fn escape_vdf_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            _ => out.push(ch),
        }
    }
    out
}

fn write_entries(out: &mut String, entries: &[VdfEntry], indent: usize) {
    let pad = "\t".repeat(indent);
    for entry in entries {
        match &entry.value {
            VdfNode::Str(val) => {
                out.push_str(&pad);
                out.push('"');
                out.push_str(&escape_vdf_str(&entry.key));
                out.push_str("\"\t\t\"");
                out.push_str(&escape_vdf_str(val));
                out.push_str("\"\n");
            }
            VdfNode::Block(children) => {
                out.push_str(&pad);
                out.push('"');
                out.push_str(&escape_vdf_str(&entry.key));
                out.push_str("\"\n");
                out.push_str(&pad);
                out.push_str("{\n");
                write_entries(out, children, indent + 1);
                out.push_str(&pad);
                out.push_str("}\n");
            }
        }
    }
}

/// Serializes a `VdfDocument` to Source KeyValues text.
pub fn write_vdf(doc: &VdfDocument) -> String {
    let mut out = String::new();
    write_entries(&mut out, &doc.entries, 0);
    out
}

fn read_vdf_file_or_empty(path: &Path) -> CoreResult<VdfDocument> {
    if !path.exists() {
        return Ok(VdfDocument::default());
    }
    let bytes = fs::read(path).map_err(|e| CoreError::io(path, e))?;
    let text = String::from_utf8_lossy(&bytes);
    parse_vdf(&text)
}

/// Reads disabled workshop IDs from `garrysmod/cfg/addonnomount.txt`.
pub fn read_addon_nomount(path: &Path) -> CoreResult<Vec<String>> {
    let doc = read_vdf_file_or_empty(path)?;
    let mut ids = Vec::new();
    if let Some(VdfNode::Block(entries)) = doc.get("addonnomount") {
        for entry in entries {
            if let VdfNode::Str(val) = &entry.value {
                let id = val.trim();
                if !id.is_empty() && !ids.iter().any(|existing| existing == id) {
                    ids.push(id.to_string());
                }
            }
        }
    }
    Ok(ids)
}

/// Atomically writes disabled workshop IDs to `garrysmod/cfg/addonnomount.txt`,
/// preserving any unknown top-level blocks.
pub fn write_addon_nomount(path: &Path, disabled_ids: &[String]) -> CoreResult<()> {
    let mut doc = read_vdf_file_or_empty(path).unwrap_or_default();
    let mut unique = Vec::new();
    for id in disabled_ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() && !unique.iter().any(|x| x == trimmed) {
            unique.push(trimmed.to_string());
        }
    }

    let entries = unique
        .into_iter()
        .enumerate()
        .map(|(idx, id)| VdfEntry {
            key: (idx + 1).to_string(),
            value: VdfNode::Str(id),
        })
        .collect();

    doc.set("addonnomount", VdfNode::Block(entries));
    let content = write_vdf(&doc);
    atomic_write(path, content.as_bytes())
}

/// Reads mounted game directories from `garrysmod/cfg/mount.cfg`.
pub fn read_mount_cfg(path: &Path) -> CoreResult<Vec<(String, String)>> {
    let doc = read_vdf_file_or_empty(path)?;
    let mut mounts = Vec::new();
    if let Some(VdfNode::Block(entries)) = doc.get("mountcfg") {
        for entry in entries {
            if let VdfNode::Str(val) = &entry.value {
                mounts.push((entry.key.clone(), val.clone()));
            }
        }
    }
    Ok(mounts)
}

/// Atomically writes `garrysmod/cfg/mount.cfg`, preserving unknown top-level blocks.
pub fn write_mount_cfg(path: &Path, mounts: &[(String, String)]) -> CoreResult<()> {
    let mut doc = read_vdf_file_or_empty(path).unwrap_or_default();
    let entries = mounts
        .iter()
        .map(|(k, v)| VdfEntry {
            key: k.clone(),
            value: VdfNode::Str(v.clone()),
        })
        .collect();
    doc.set("mountcfg", VdfNode::Block(entries));
    let content = write_vdf(&doc);
    atomic_write(path, content.as_bytes())
}

/// Representation of `garrysmod/cfg/hl2sb_steam_profile.vdf`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteamProfileVdf {
    pub steamid64: String,
    pub personaname: String,
    pub avatar: String,
    #[serde(default)]
    pub extra: Vec<(String, String)>,
}

/// Reads `hl2sb_steam_profile.vdf` if it exists and contains `"SteamBrowserProfile"`.
pub fn read_steam_profile_vdf(path: &Path) -> CoreResult<Option<SteamProfileVdf>> {
    if !path.exists() {
        return Ok(None);
    }
    let bytes = fs::read(path).map_err(|e| CoreError::io(path, e))?;
    let text = String::from_utf8_lossy(&bytes);
    let doc = parse_vdf(&text)?;
    let Some(VdfNode::Block(entries)) = doc.get("SteamBrowserProfile") else {
        return Ok(None);
    };

    let mut profile = SteamProfileVdf::default();
    for entry in entries {
        if let VdfNode::Str(val) = &entry.value {
            match entry.key.to_ascii_lowercase().as_str() {
                "steamid64" => profile.steamid64 = val.clone(),
                "personaname" => profile.personaname = val.clone(),
                "avatar" => profile.avatar = val.clone(),
                _ => profile.extra.push((entry.key.clone(), val.clone())),
            }
        }
    }
    Ok(Some(profile))
}

/// Atomically writes `hl2sb_steam_profile.vdf`, preserving unknown fields and blocks.
pub fn write_steam_profile_vdf(path: &Path, profile: &SteamProfileVdf) -> CoreResult<()> {
    let mut doc = read_vdf_file_or_empty(path).unwrap_or_default();
    let mut entries = vec![
        VdfEntry {
            key: "steamid64".to_string(),
            value: VdfNode::Str(profile.steamid64.clone()),
        },
        VdfEntry {
            key: "personaname".to_string(),
            value: VdfNode::Str(profile.personaname.clone()),
        },
        VdfEntry {
            key: "avatar".to_string(),
            value: VdfNode::Str(profile.avatar.clone()),
        },
    ];
    for (k, v) in &profile.extra {
        entries.push(VdfEntry {
            key: k.clone(),
            value: VdfNode::Str(v.clone()),
        });
    }
    doc.set("SteamBrowserProfile", VdfNode::Block(entries));
    let content = write_vdf(&doc);
    atomic_write(path, content.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn parse_comments_unquoted_and_nested() {
        let input = r#"
// Header comment
"mountcfg"
{
    // Windows path with unescaped backslashes
    "cstrike"   "D:\SteamLibrary\steamapps\common\Counter-Strike Source\cstrike"
    tf          "D:\Games\TF2\tf" // inline comment
    "nested"
    {
        "flag"  "1"
    }
}
"#;
        let doc = parse_vdf(input).unwrap();
        let Some(VdfNode::Block(entries)) = doc.get("mountcfg") else {
            panic!("missing mountcfg block");
        };
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].key, "cstrike");
        assert_eq!(
            entries[0].value,
            VdfNode::Str(r"D:\SteamLibrary\steamapps\common\Counter-Strike Source\cstrike".to_string())
        );
        assert_eq!(entries[1].key, "tf");
        assert_eq!(entries[1].value, VdfNode::Str(r"D:\Games\TF2\tf".to_string()));
        assert!(matches!(entries[2].value, VdfNode::Block(_)));
    }

    #[test]
    fn addon_nomount_roundtrip_preserves_unknown_root() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("addonnomount.txt");
        fs::write(
            &path,
            "\"custom_meta\"\n{\n\t\"owner\"\t\t\"test\"\n}\n\"addonnomount\"\n{\n\t\"1\"\t\t\"111\"\n}\n",
        )
        .unwrap();

        let ids = read_addon_nomount(&path).unwrap();
        assert_eq!(ids, vec!["111"]);

        write_addon_nomount(&path, &["111".to_string(), "222".to_string(), "111".to_string()]).unwrap();
        let updated = read_addon_nomount(&path).unwrap();
        assert_eq!(updated, vec!["111", "222"]);

        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("custom_meta"));
    }

    #[test]
    fn mount_cfg_roundtrip_with_windows_paths() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("mount.cfg");
        let mounts = vec![
            ("cstrike".to_string(), r"D:\Steam\cstrike".to_string()),
            ("tf".to_string(), r"D:\Steam\tf".to_string()),
        ];

        write_mount_cfg(&path, &mounts).unwrap();
        let loaded = read_mount_cfg(&path).unwrap();
        assert_eq!(loaded, mounts);
    }

    #[test]
    fn steam_profile_vdf_roundtrip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("hl2sb_steam_profile.vdf");
        let profile = SteamProfileVdf {
            steamid64: "76561198000000000".to_string(),
            personaname: "Alyx".to_string(),
            avatar: "hl2sb_steam_avatar_76561198000000000.jpg".to_string(),
            extra: vec![("custom_key".to_string(), "keep_me".to_string())],
        };

        write_steam_profile_vdf(&path, &profile).unwrap();
        let loaded = read_steam_profile_vdf(&path).unwrap().unwrap();
        assert_eq!(loaded, profile);
    }
}
