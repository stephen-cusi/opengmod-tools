//! Platform-agnostic, Android-compatible core library for OpenGMod Tools.

pub mod addons;
pub mod config;
pub mod game;
pub mod gma;
pub mod logs;
pub mod platform;
pub mod vdf;

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use thiserror::Error;

/// Unified error type returned by `opengmod-core`.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("I/O error{path_display}: {source}", path_display = format_opt_path(.path))]
    Io {
        path: Option<PathBuf>,
        #[source]
        source: std::io::Error,
    },

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Invalid {context}: {message}")]
    InvalidFormat { context: String, message: String },

    #[error("Path not found: {0}")]
    NotFound(PathBuf),

    #[error("Unsupported operation: {0}")]
    Unsupported(String),

    #[error("Platform error: {0}")]
    Platform(String),
}

fn format_opt_path(path: &Option<PathBuf>) -> String {
    match path {
        Some(p) => format!(" at '{}'", p.display()),
        None => String::new(),
    }
}

impl CoreError {
    /// Construct an I/O error annotated with a path context.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: Some(path.into()),
            source,
        }
    }

    /// Construct a format validation/parsing error.
    pub fn invalid_format(context: impl Into<String>, message: impl Into<String>) -> Self {
        Self::InvalidFormat {
            context: context.into(),
            message: message.into(),
        }
    }
}

/// Convenience result alias for core operations.
pub type CoreResult<T> = Result<T, CoreError>;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Atomically writes `contents` to `path` via a sibling temporary file and rename.
///
/// Creates missing parent directories automatically. On failure before rename,
/// best-effort removes the temporary file.
pub fn atomic_write(path: &Path, contents: &[u8]) -> CoreResult<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|e| CoreError::io(parent, e))?;
    }

    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "tmp".to_string());
    let pid = std::process::id();
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = parent.join(format!(".{file_name}.{pid}.{nanos}.{seq}.tmp"));

    let write_res = (|| -> CoreResult<()> {
        let mut file = File::create(&tmp_path).map_err(|e| CoreError::io(&tmp_path, e))?;
        file.write_all(contents)
            .map_err(|e| CoreError::io(&tmp_path, e))?;
        file.flush().map_err(|e| CoreError::io(&tmp_path, e))?;
        file.sync_all().map_err(|e| CoreError::io(&tmp_path, e))?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::io(path, err));
    }

    Ok(())
}

/// Returns Unix modification timestamp in seconds if available.
pub(crate) fn file_modified_unix_secs(meta: &fs::Metadata) -> Option<u64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}
