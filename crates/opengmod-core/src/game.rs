//! Game layout inspection, binary architecture detection, launch argument
//! construction, and `dxvk.conf` parsing/writing.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::LaunchProfile;
use crate::{atomic_write, CoreError, CoreResult};

/// Detected CPU / binary format architecture of the game executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BinaryArch {
    #[serde(rename = "AMD64")]
    Amd64,
    #[serde(rename = "ARM64")]
    Arm64,
    #[serde(rename = "X86")]
    X86,
    #[serde(rename = "ELF")]
    Elf,
    #[default]
    #[serde(rename = "Unknown")]
    Unknown,
}

impl BinaryArch {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Amd64 => "AMD64",
            Self::Arm64 => "ARM64",
            Self::X86 => "X86",
            Self::Elf => "ELF",
            Self::Unknown => "Unknown",
        }
    }
}

/// Summary of files and layout detected under a game installation root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameLayout {
    pub root_path: PathBuf,
    pub game_dir: PathBuf,
    pub gameinfo_path: Option<PathBuf>,
    pub executable_path: Option<PathBuf>,
    pub detected_executables: Vec<PathBuf>,
    pub arch: BinaryArch,
    pub maps: Vec<String>,
    pub has_dxvk_conf: bool,
    pub has_addons_dir: bool,
    pub has_content_dir: bool,
    pub is_android_layout: bool,
}

/// Inspects a binary header to determine PE architecture (`AMD64`/`ARM64`/`X86`),
/// `ELF`, or `Unknown`.
pub fn detect_binary_arch(path: &Path) -> BinaryArch {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return BinaryArch::Unknown,
    };

    let mut header = [0u8; 4096];
    let mut total = 0usize;
    while total < header.len() {
        match file.read(&mut header[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(_) => return BinaryArch::Unknown,
        }
    }
    detect_binary_arch_bytes(&header[..total])
}

/// Parses binary magic bytes from an in-memory slice.
pub fn detect_binary_arch_bytes(bytes: &[u8]) -> BinaryArch {
    if bytes.len() >= 4 && &bytes[0..4] == b"\x7fELF" {
        return BinaryArch::Elf;
    }

    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return BinaryArch::Unknown;
    }

    let pe_offset = u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]) as usize;
    if pe_offset + 6 > bytes.len() {
        return BinaryArch::Unknown;
    }
    if &bytes[pe_offset..pe_offset + 4] != b"PE\0\0" {
        return BinaryArch::Unknown;
    }

    let machine = u16::from_le_bytes([bytes[pe_offset + 4], bytes[pe_offset + 5]]);
    match machine {
        0x8664 => BinaryArch::Amd64,
        0xAA64 => BinaryArch::Arm64,
        0x014C => BinaryArch::X86,
        _ => BinaryArch::Unknown,
    }
}

/// Inspects a game root directory for `garrysmod/gameinfo.txt`, executables,
/// binary architecture, maps, `dxvk.conf`, addons, and Android shared libraries.
pub fn detect_game_layout(root: &Path) -> CoreResult<GameLayout> {
    if !root.exists() {
        return Err(CoreError::NotFound(root.to_path_buf()));
    }

    let game_dir = root.join("garrysmod");
    let gameinfo_candidate = game_dir.join("gameinfo.txt");
    let gameinfo_path = gameinfo_candidate.is_file().then_some(gameinfo_candidate);

    let exe_candidates = [
        "hl2_launcher.exe",
        "gmod_win64.exe",
        "gmod.exe",
        "hl2_linux",
        "liblauncher.so",
        "bin/liblauncher.so",
    ];
    let mut detected_executables = Vec::new();
    for rel in exe_candidates {
        let p = root.join(rel);
        if p.is_file() {
            detected_executables.push(p);
        }
    }

    let executable_path = detected_executables.first().cloned();
    let arch = executable_path
        .as_deref()
        .map(detect_binary_arch)
        .unwrap_or(BinaryArch::Unknown);

    let maps = scan_maps(&game_dir.join("maps"));
    let has_dxvk_conf = root.join("dxvk.conf").is_file();
    let has_addons_dir = game_dir.join("addons").is_dir();
    let has_content_dir = root.join("content").is_dir();

    let is_android_layout = [
        "libSDL2.so",
        "liblauncher.so",
        "libfilesystem_stdio.so",
        "bin/libSDL2.so",
        "bin/liblauncher.so",
        "bin/libfilesystem_stdio.so",
    ]
    .iter()
    .any(|rel| root.join(rel).is_file());

    Ok(GameLayout {
        root_path: root.to_path_buf(),
        game_dir,
        gameinfo_path,
        executable_path,
        detected_executables,
        arch,
        maps,
        has_dxvk_conf,
        has_addons_dir,
        has_content_dir,
        is_android_layout,
    })
}

fn scan_maps(maps_dir: &Path) -> Vec<String> {
    let mut maps = Vec::new();
    let Ok(entries) = fs::read_dir(maps_dir) else {
        return maps;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_bsp = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("bsp"));
        if is_bsp {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                maps.push(stem.to_string());
            }
        }
    }
    maps.sort_by_key(|a| a.to_ascii_lowercase());
    maps.dedup();
    maps
}

/// Builds engine command-line arguments from a `LaunchProfile`.
///
/// Always includes `-branch <name>` whenever `profile.branch` is non-empty.
pub fn build_launch_args(profile: &LaunchProfile) -> Vec<String> {
    let mut args = Vec::new();

    let branch = profile.branch.trim();
    if !branch.is_empty() {
        args.push("-branch".to_string());
        args.push(branch.to_string());
    }

    if profile.windowed {
        args.push("-windowed".to_string());
    }
    if profile.noborder {
        args.push("-noborder".to_string());
    }
    if let Some(w) = profile.width {
        if w > 0 {
            args.push("-w".to_string());
            args.push(w.to_string());
        }
    }
    if let Some(h) = profile.height {
        if h > 0 {
            args.push("-h".to_string());
            args.push(h.to_string());
        }
    }
    if profile.novid {
        args.push("-novid".to_string());
    }
    if profile.console {
        args.push("-console".to_string());
    }
    if profile.condebug {
        args.push("-condebug".to_string());
    }
    if profile.nocrashdialog {
        args.push("-nocrashdialog".to_string());
    }
    if profile.nosteam {
        args.push("-nosteam".to_string());
    }
    if profile.insecure {
        args.push("-insecure".to_string());
    }
    if profile.nomouse {
        args.push("-nomouse".to_string());
    }
    if profile.nojoy {
        args.push("-nojoy".to_string());
    }
    if profile.nosound {
        args.push("-nosound".to_string());
    }
    if let Some(map) = profile.map.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        args.push("+map".to_string());
        args.push(map.to_string());
    }
    if let Some(picmip) = profile.mat_picmip {
        args.push("+mat_picmip".to_string());
        args.push(picmip.to_string());
    }

    for extra in &profile.extra_args {
        let trimmed = extra.trim();
        if !trimmed.is_empty() {
            args.push(trimmed.to_string());
        }
    }

    args
}

/// One line in a `dxvk.conf` file, preserving comments and formatting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DxvkLine {
    Blank,
    Comment { text: String },
    Entry { key: String, value: String },
}

/// Parsed representation of `dxvk.conf` preserving unknown entries and comments.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DxvkConfig {
    pub lines: Vec<DxvkLine>,
}

impl DxvkConfig {
    /// Returns the last configured value for `key` (trimmed).
    pub fn get(&self, key: &str) -> Option<&str> {
        self.lines.iter().rev().find_map(|line| match line {
            DxvkLine::Entry { key: k, value } if k == key => Some(value.as_str()),
            _ => None,
        })
    }

    /// Updates `key` in place if present, otherwise appends a new entry.
    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let key = key.into();
        let value = value.into();
        for line in &mut self.lines {
            if let DxvkLine::Entry { key: k, value: v } = line {
                if *k == key {
                    *v = value;
                    return;
                }
            }
        }
        self.lines.push(DxvkLine::Entry { key, value });
    }

    /// Removes all entries matching `key`.
    pub fn remove(&mut self, key: &str) {
        self.lines
            .retain(|line| !matches!(line, DxvkLine::Entry { key: k, .. } if k == key));
    }

    /// Returns entries flattened into a key-value map.
    pub fn to_map(&self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for line in &self.lines {
            if let DxvkLine::Entry { key, value } = line {
                map.insert(key.clone(), value.clone());
            }
        }
        map
    }
}

/// Parses the contents of a `dxvk.conf` file.
pub fn parse_dxvk_conf(content: &str) -> DxvkConfig {
    let mut lines = Vec::new();
    for raw in content.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            lines.push(DxvkLine::Blank);
        } else if trimmed.starts_with('#') {
            lines.push(DxvkLine::Comment {
                text: raw.to_string(),
            });
        } else if let Some((k, v)) = trimmed.split_once('=') {
            lines.push(DxvkLine::Entry {
                key: k.trim().to_string(),
                value: v.trim().to_string(),
            });
        } else {
            lines.push(DxvkLine::Comment {
                text: raw.to_string(),
            });
        }
    }
    DxvkConfig { lines }
}

/// Serializes a `DxvkConfig` back into `dxvk.conf` text format.
pub fn format_dxvk_conf(config: &DxvkConfig) -> String {
    let mut out = String::new();
    for line in &config.lines {
        match line {
            DxvkLine::Blank => out.push('\n'),
            DxvkLine::Comment { text } => {
                out.push_str(text);
                out.push('\n');
            }
            DxvkLine::Entry { key, value } => {
                out.push_str(key);
                out.push_str(" = ");
                out.push_str(value);
                out.push('\n');
            }
        }
    }
    out
}

/// Reads `dxvk.conf` from disk, returning an empty config if the file does not exist.
pub fn read_dxvk_conf(path: &Path) -> CoreResult<DxvkConfig> {
    if !path.exists() {
        return Ok(DxvkConfig::default());
    }
    let text = fs::read_to_string(path).map_err(|e| CoreError::io(path, e))?;
    Ok(parse_dxvk_conf(&text))
}

/// Atomically writes `dxvk.conf` to `path`.
pub fn write_dxvk_conf(path: &Path, config: &DxvkConfig) -> CoreResult<()> {
    let text = format_dxvk_conf(config);
    atomic_write(path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn launch_args_includes_branch_and_flags() {
        let profile = LaunchProfile {
            id: "p1".to_string(),
            name: "Dev Test".to_string(),
            branch: "dev".to_string(),
            windowed: true,
            noborder: true,
            width: Some(1280),
            height: Some(720),
            novid: true,
            console: true,
            condebug: true,
            nocrashdialog: true,
            nosteam: false,
            insecure: true,
            nomouse: false,
            nojoy: true,
            nosound: false,
            map: Some("gm_construct".to_string()),
            mat_picmip: Some(1),
            extra_args: vec!["-tickrate".to_string(), "66".to_string(), "   ".to_string()],
        };

        let args = build_launch_args(&profile);
        assert_eq!(
            args,
            vec![
                "-branch",
                "dev",
                "-windowed",
                "-noborder",
                "-w",
                "1280",
                "-h",
                "720",
                "-novid",
                "-console",
                "-condebug",
                "-nocrashdialog",
                "-insecure",
                "-nojoy",
                "+map",
                "gm_construct",
                "+mat_picmip",
                "1",
                "-tickrate",
                "66",
            ]
        );
    }

    #[test]
    fn default_launch_profile_produces_no_args() {
        let profile = LaunchProfile::default();
        assert!(build_launch_args(&profile).is_empty());

        let zero_dims = LaunchProfile {
            width: Some(0),
            height: Some(0),
            branch: "   ".to_string(),
            ..LaunchProfile::default()
        };
        assert!(build_launch_args(&zero_dims).is_empty());
    }

    #[test]
    fn launch_args_omits_empty_branch() {
        let profile = LaunchProfile {
            branch: "   ".to_string(),
            windowed: false,
            novid: false,
            console: false,
            condebug: false,
            nocrashdialog: false,
            ..LaunchProfile::default()
        };
        assert!(build_launch_args(&profile).is_empty());
    }

    #[test]
    fn pe_and_elf_arch_detection() {
        let mut pe = vec![0u8; 0x100];
        pe[0] = b'M';
        pe[1] = b'Z';
        pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");

        pe[0x84..0x86].copy_from_slice(&0xAA64u16.to_le_bytes());
        assert_eq!(detect_binary_arch_bytes(&pe), BinaryArch::Arm64);

        pe[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        assert_eq!(detect_binary_arch_bytes(&pe), BinaryArch::Amd64);

        pe[0x84..0x86].copy_from_slice(&0x014Cu16.to_le_bytes());
        assert_eq!(detect_binary_arch_bytes(&pe), BinaryArch::X86);

        assert_eq!(detect_binary_arch_bytes(b"\x7fELF\x02\x01\x01\x00"), BinaryArch::Elf);
        assert_eq!(detect_binary_arch_bytes(b"NOPE"), BinaryArch::Unknown);
    }

    #[test]
    fn dxvk_conf_roundtrip_preserves_comments_and_unknowns() {
        let dir = tempdir().unwrap();
        let conf_path = dir.path().join("dxvk.conf");
        let raw = "# Graphics overrides\ndxvk.hud = fps\nd3d9.maxFrameRate = 120\n";

        let mut cfg = parse_dxvk_conf(raw);
        assert_eq!(cfg.get("dxvk.hud"), Some("fps"));
        assert_eq!(cfg.get("d3d9.maxFrameRate"), Some("120"));

        cfg.set("dxvk.hud", "fps,frametimes");
        cfg.set("dxvk.numCompilerThreads", "4");
        write_dxvk_conf(&conf_path, &cfg).unwrap();

        let reloaded = read_dxvk_conf(&conf_path).unwrap();
        assert_eq!(reloaded.get("dxvk.hud"), Some("fps,frametimes"));
        assert_eq!(reloaded.get("d3d9.maxFrameRate"), Some("120"));
        assert_eq!(reloaded.get("dxvk.numCompilerThreads"), Some("4"));
        assert!(matches!(reloaded.lines[0], DxvkLine::Comment { .. }));
    }

    #[test]
    fn detect_layout_finds_maps_and_exe() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("garrysmod/maps")).unwrap();
        fs::create_dir_all(root.join("garrysmod/addons")).unwrap();
        fs::write(root.join("garrysmod/gameinfo.txt"), "\"GameInfo\" {}").unwrap();
        fs::write(root.join("garrysmod/maps/gm_flatgrass.bsp"), b"").unwrap();
        fs::write(root.join("garrysmod/maps/gm_construct.BSP"), b"").unwrap();
        fs::write(root.join("dxvk.conf"), "dxvk.hud = fps\n").unwrap();

        let mut pe = vec![0u8; 0x90];
        pe[0] = b'M';
        pe[1] = b'Z';
        pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0xAA64u16.to_le_bytes());
        fs::write(root.join("hl2_launcher.exe"), &pe).unwrap();

        let layout = detect_game_layout(root).unwrap();
        assert_eq!(layout.arch, BinaryArch::Arm64);
        assert!(layout.gameinfo_path.is_some());
        assert!(layout.has_dxvk_conf);
        assert!(layout.has_addons_dir);
        assert!(!layout.is_android_layout);
        assert_eq!(layout.maps, vec!["gm_construct", "gm_flatgrass"]);
    }
}
