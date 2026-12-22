//! Persistent application configuration, game instances, and launch profiles.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{atomic_write, CoreError, CoreResult};

/// Target runtime platform for a managed game instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PlatformKind {
    WindowsArm64,
    WindowsX64,
    WindowsX86,
    Linux,
    Android,
    #[default]
    Unknown,
}

impl PlatformKind {
    /// Returns the compile-time host platform kind.
    pub fn current() -> Self {
        #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
        {
            Self::WindowsArm64
        }
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        {
            Self::WindowsX64
        }
        #[cfg(all(target_os = "windows", target_arch = "x86"))]
        {
            Self::WindowsX86
        }
        #[cfg(target_os = "android")]
        {
            Self::Android
        }
        #[cfg(all(target_os = "linux", not(target_os = "android")))]
        {
            Self::Linux
        }
        #[cfg(not(any(
            all(target_os = "windows", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64"),
            all(target_os = "windows", target_arch = "x86"),
            target_os = "android",
            target_os = "linux",
        )))]
        {
            Self::Unknown
        }
    }

    /// Default game launcher binary name for this platform.
    pub fn default_executable(self) -> &'static str {
        match self {
            Self::WindowsArm64 | Self::WindowsX64 | Self::WindowsX86 => "hl2_launcher.exe",
            Self::Android => "liblauncher.so",
            Self::Linux => "hl2_linux",
            Self::Unknown => "hl2_launcher.exe",
        }
    }
}

/// Configured game installation instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameInstance {
    pub id: String,
    pub name: String,
    pub root_path: PathBuf,
    #[serde(default = "default_game_dir")]
    pub game_dir: String,
    #[serde(default = "default_executable")]
    pub executable: String,
    #[serde(default)]
    pub platform: PlatformKind,
}

fn default_game_dir() -> String {
    "garrysmod".to_string()
}

fn default_executable() -> String {
    PlatformKind::current().default_executable().to_string()
}

/// Launch options preset mapped to engine command-line arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchProfile {
    pub id: String,
    pub name: String,
    #[serde(default = "default_branch")]
    pub branch: String,
    #[serde(default)]
    pub windowed: bool,
    #[serde(default)]
    pub noborder: bool,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub novid: bool,
    #[serde(default)]
    pub console: bool,
    #[serde(default)]
    pub condebug: bool,
    #[serde(default)]
    pub nocrashdialog: bool,
    #[serde(default)]
    pub nosteam: bool,
    #[serde(default)]
    pub insecure: bool,
    #[serde(default)]
    pub nomouse: bool,
    #[serde(default)]
    pub nojoy: bool,
    #[serde(default)]
    pub nosound: bool,
    #[serde(default)]
    pub map: Option<String>,
    #[serde(default)]
    pub mat_picmip: Option<i32>,
    #[serde(default)]
    pub extra_args: Vec<String>,
}

fn default_branch() -> String {
    String::new()
}

impl Default for LaunchProfile {
    fn default() -> Self {
        Self {
            id: "default".to_string(),
            name: "默认启动（无参数）".to_string(),
            branch: String::new(),
            windowed: false,
            noborder: false,
            width: None,
            height: None,
            novid: false,
            console: false,
            condebug: false,
            nocrashdialog: false,
            nosteam: false,
            insecure: false,
            nomouse: false,
            nojoy: false,
            nosound: false,
            map: None,
            mat_picmip: None,
            extra_args: Vec::new(),
        }
    }
}

/// Top-level application configuration persisted as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_config_version")]
    pub version: u32,
    #[serde(default)]
    pub instances: Vec<GameInstance>,
    #[serde(default)]
    pub active_instance_id: Option<String>,
    #[serde(default = "default_profiles")]
    pub profiles: Vec<LaunchProfile>,
    #[serde(default)]
    pub active_profile_id: Option<String>,
    #[serde(default)]
    pub steam_path: Option<PathBuf>,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default)]
    pub developer_mode: bool,
    #[serde(default)]
    pub ipc_auto_start: bool,
}

fn default_config_version() -> u32 {
    1
}

fn default_profiles() -> Vec<LaunchProfile> {
    vec![LaunchProfile::default()]
}

fn default_theme() -> String {
    "dark".to_string()
}

impl Default for AppConfig {
    fn default() -> Self {
        let profiles = default_profiles();
        let active_profile_id = profiles.first().map(|p| p.id.clone());
        Self {
            version: default_config_version(),
            instances: Vec::new(),
            active_instance_id: None,
            profiles,
            active_profile_id,
            steam_path: None,
            theme: default_theme(),
            developer_mode: false,
            ipc_auto_start: false,
        }
    }
}

/// Reads and deserializes `AppConfig` from a JSON file.
pub fn load_config(path: &Path) -> CoreResult<AppConfig> {
    if !path.exists() {
        return Err(CoreError::NotFound(path.to_path_buf()));
    }
    let data = fs::read_to_string(path).map_err(|e| CoreError::io(path, e))?;
    let config: AppConfig = serde_json::from_str(&data)?;
    Ok(config)
}

/// Loads `AppConfig` from `path`, returning `AppConfig::default()` if the file does not exist.
pub fn load_config_or_default(path: &Path) -> CoreResult<AppConfig> {
    if !path.exists() {
        return Ok(AppConfig::default());
    }
    load_config(path)
}

/// Atomically serializes and saves `AppConfig` as pretty-printed JSON.
pub fn save_config(path: &Path, config: &AppConfig) -> CoreResult<()> {
    let mut json = serde_json::to_string_pretty(config)?;
    json.push('\n');
    atomic_write(path, json.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn config_roundtrip_atomic() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nested").join("config.json");

        let mut cfg = AppConfig::default();
        cfg.instances.push(GameInstance {
            id: "main".to_string(),
            name: "GarrysMod".to_string(),
            root_path: PathBuf::from("D:/srceng/gmos/GarrysMod"),
            game_dir: "garrysmod".to_string(),
            executable: "hl2_launcher.exe".to_string(),
            platform: PlatformKind::WindowsArm64,
        });
        cfg.active_instance_id = Some("main".to_string());
        cfg.developer_mode = true;

        save_config(&path, &cfg).unwrap();
        let loaded = load_config(&path).unwrap();
        assert_eq!(loaded, cfg);
    }

    #[test]
    fn load_missing_or_default() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("missing.json");
        assert!(matches!(load_config(&missing), Err(CoreError::NotFound(_))));
        let def = load_config_or_default(&missing).unwrap();
        assert_eq!(def.version, 1);
        assert_eq!(def.profiles.len(), 1);
        assert!(def.profiles[0].branch.is_empty());
        assert!(crate::game::build_launch_args(&def.profiles[0]).is_empty());
    }
}
