//! Platform abstraction traits so `opengmod-core` stays Android-ready and
//! free of Windows-only or GUI dependencies.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::{CoreError, CoreResult};

/// Handle identifying a launched child process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessHandle {
    pub pid: u32,
}

/// Parameters for launching an executable process.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProcessSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
}

/// Filesystem symlink/junction operations implemented per platform.
pub trait FileLinkOps: Send + Sync {
    /// Returns true if `path` is a symlink or reparse-point junction.
    fn is_link(&self, path: &Path) -> CoreResult<bool>;

    /// Returns the link target path if `path` is a link, otherwise `Ok(None)`.
    fn link_target(&self, path: &Path) -> CoreResult<Option<PathBuf>>;

    /// Creates a directory link at `link_path` pointing to `target_path`.
    fn create_link(&self, link_path: &Path, target_path: &Path) -> CoreResult<()>;

    /// Removes the link at `link_path` without deleting the target's contents.
    fn remove_link(&self, link_path: &Path) -> CoreResult<()>;
}

/// Secure secret storage interface (Keyring / Credential Manager / Android Keystore).
pub trait CredentialStore: Send + Sync {
    fn get_secret(&self, key: &str) -> CoreResult<Option<Vec<u8>>>;
    fn set_secret(&self, key: &str, value: &[u8]) -> CoreResult<()>;
    fn delete_secret(&self, key: &str) -> CoreResult<()>;
}

/// Opens external HTTP/HTTPS URLs or local URIs in the platform browser.
pub trait BrowserOpener: Send + Sync {
    fn open_url(&self, url: &str) -> CoreResult<()>;
}

/// Spawns, monitors, and terminates game processes.
pub trait ProcessLauncher: Send + Sync {
    fn launch(&self, spec: &ProcessSpec) -> CoreResult<ProcessHandle>;
    fn is_running(&self, handle: ProcessHandle) -> CoreResult<bool>;
    fn terminate(&self, handle: ProcessHandle) -> CoreResult<()>;
}

/// Sends user-selected files or directories to the OS trash/recycle bin.
pub trait TrashOps: Send + Sync {
    fn move_to_trash(&self, path: &Path) -> CoreResult<()>;
}

/// Lightweight default `FileLinkOps` implementation.
///
/// - On Windows: detects symlinks and NTFS junctions (`FILE_ATTRIBUTE_REPARSE_POINT`)
///   via standard library metadata. `create_link` returns `CoreError::Unsupported`
///   because NTFS junction creation is supplied by the desktop shell layer.
/// - On Unix / Android: uses POSIX symlinks directly.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultFsOps;

#[cfg(windows)]
impl FileLinkOps for DefaultFsOps {
    fn is_link(&self, path: &Path) -> CoreResult<bool> {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(CoreError::io(path, e)),
        };
        Ok(meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0)
    }

    fn link_target(&self, path: &Path) -> CoreResult<Option<PathBuf>> {
        if !self.is_link(path)? {
            return Ok(None);
        }
        match std::fs::read_link(path) {
            Ok(target) => Ok(Some(target)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(CoreError::io(path, e)),
        }
    }

    fn create_link(&self, _link_path: &Path, _target_path: &Path) -> CoreResult<()> {
        Err(CoreError::Unsupported(
            "NTFS junction creation must be supplied by the Windows host implementation".to_string(),
        ))
    }

    fn remove_link(&self, link_path: &Path) -> CoreResult<()> {
        if !self.is_link(link_path)? {
            return Err(CoreError::invalid_format(
                "link",
                format!("'{}' is not a symlink or junction", link_path.display()),
            ));
        }
        let meta = std::fs::symlink_metadata(link_path).map_err(|e| CoreError::io(link_path, e))?;
        if meta.is_dir() {
            std::fs::remove_dir(link_path).map_err(|e| CoreError::io(link_path, e))
        } else {
            std::fs::remove_file(link_path).map_err(|e| CoreError::io(link_path, e))
        }
    }
}

#[cfg(not(windows))]
impl FileLinkOps for DefaultFsOps {
    fn is_link(&self, path: &Path) -> CoreResult<bool> {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(CoreError::io(path, e)),
        };
        Ok(meta.file_type().is_symlink())
    }

    fn link_target(&self, path: &Path) -> CoreResult<Option<PathBuf>> {
        if !self.is_link(path)? {
            return Ok(None);
        }
        match std::fs::read_link(path) {
            Ok(target) => Ok(Some(target)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(CoreError::io(path, e)),
        }
    }

    fn create_link(&self, link_path: &Path, target_path: &Path) -> CoreResult<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target_path, link_path)
                .map_err(|e| CoreError::io(link_path, e))
        }
        #[cfg(not(unix))]
        {
            let _ = (link_path, target_path);
            Err(CoreError::Unsupported(
                "symlinks are not supported on this platform".to_string(),
            ))
        }
    }

    fn remove_link(&self, link_path: &Path) -> CoreResult<()> {
        if !self.is_link(link_path)? {
            return Err(CoreError::invalid_format(
                "link",
                format!("'{}' is not a symlink", link_path.display()),
            ));
        }
        std::fs::remove_file(link_path).map_err(|e| CoreError::io(link_path, e))
    }
}

/// No-op credential store stub for environments without secure storage wired.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopCredentialStore;

impl CredentialStore for NoopCredentialStore {
    fn get_secret(&self, _key: &str) -> CoreResult<Option<Vec<u8>>> {
        Ok(None)
    }

    fn set_secret(&self, _key: &str, _value: &[u8]) -> CoreResult<()> {
        Err(CoreError::Unsupported(
            "credential storage is not configured on this platform".to_string(),
        ))
    }

    fn delete_secret(&self, _key: &str) -> CoreResult<()> {
        Ok(())
    }
}

/// Ephemeral in-memory credential store useful for tests and non-persistent sessions.
#[derive(Debug, Default)]
pub struct MemoryCredentialStore {
    inner: RwLock<HashMap<String, Vec<u8>>>,
}

impl MemoryCredentialStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl CredentialStore for MemoryCredentialStore {
    fn get_secret(&self, key: &str) -> CoreResult<Option<Vec<u8>>> {
        let guard = self
            .inner
            .read()
            .map_err(|_| CoreError::Platform("credential store lock poisoned".to_string()))?;
        Ok(guard.get(key).cloned())
    }

    fn set_secret(&self, key: &str, value: &[u8]) -> CoreResult<()> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Platform("credential store lock poisoned".to_string()))?;
        guard.insert(key.to_string(), value.to_vec());
        Ok(())
    }

    fn delete_secret(&self, key: &str) -> CoreResult<()> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Platform("credential store lock poisoned".to_string()))?;
        guard.remove(key);
        Ok(())
    }
}

/// No-op browser opener stub.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopBrowserOpener;

impl BrowserOpener for NoopBrowserOpener {
    fn open_url(&self, _url: &str) -> CoreResult<()> {
        Err(CoreError::Unsupported(
            "browser opener is not configured on this platform".to_string(),
        ))
    }
}

/// No-op trash stub.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopTrashOps;

impl TrashOps for NoopTrashOps {
    fn move_to_trash(&self, _path: &Path) -> CoreResult<()> {
        Err(CoreError::Unsupported(
            "trash operation is not configured on this platform".to_string(),
        ))
    }
}
