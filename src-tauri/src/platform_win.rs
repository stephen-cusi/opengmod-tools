//! Platform-specific implementations of `opengmod-core::platform` and
//! `opengmod-steam::TokenStorage` for Windows (ARM64/x64) with clean
//! cross-platform fallbacks for Linux/macOS.

use std::path::{Path, PathBuf};
use std::process::Command;

use opengmod_core::platform::{
    BrowserOpener, CredentialStore, FileLinkOps, ProcessHandle, ProcessLauncher, ProcessSpec,
    TrashOps,
};
use opengmod_core::{CoreError, CoreResult};
use opengmod_steam::{SteamError, SteamResult, TokenStorage};
#[cfg(not(windows))]
use opengmod_steam::MemoryTokenStorage;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};

/// Directory link operations using native NTFS Junctions on Windows and POSIX
/// symlinks via `DefaultFsOps` on non-Windows platforms.
#[derive(Debug, Default, Clone, Copy)]
pub struct WinFileLinkOps;

#[cfg(windows)]
impl WinFileLinkOps {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

    fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            PathBuf::from(format!(r"\\{rest}"))
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            PathBuf::from(rest)
        } else {
            path
        }
    }

    fn to_wide_null(s: &std::ffi::OsStr) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn create_junction_native(link_path: &Path, target_path: &Path) -> CoreResult<()> {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            OPEN_EXISTING,
        };
        use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
        use windows_sys::Win32::System::IO::DeviceIoControl;

        if !target_path.exists() {
            return Err(CoreError::NotFound(target_path.to_path_buf()));
        }
        if !target_path.is_dir() {
            return Err(CoreError::invalid_format(
                "junction",
                format!(
                    "target '{}' must be a directory",
                    target_path.display()
                ),
            ));
        }

        let abs_target = std::fs::canonicalize(target_path)
            .map_err(|e| CoreError::io(target_path, e))?;
        let clean_target = Self::strip_verbatim_prefix(abs_target);
        let print_name_str = clean_target.to_string_lossy().into_owned();
        let substitute_name_str = format!(r"\??\{print_name_str}");

        let substitute_utf16: Vec<u16> = substitute_name_str.encode_utf16().collect();
        let print_utf16: Vec<u16> = print_name_str.encode_utf16().collect();

        let sub_byte_len = substitute_utf16.len() * 2;
        let print_byte_len = print_utf16.len() * 2;
        let print_offset = sub_byte_len + 2; // null terminator for substitute name

        // REPARSE_DATA_BUFFER for IO_REPARSE_TAG_MOUNT_POINT:
        // Header (8 bytes) + MountPointReparseBuffer header (8 bytes) + path buffer
        let data_length = (8 + sub_byte_len + 2 + print_byte_len + 2) as u16;
        let mut buf = Vec::with_capacity(8 + data_length as usize);

        buf.extend_from_slice(&Self::IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        buf.extend_from_slice(&data_length.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // Reserved

        buf.extend_from_slice(&0u16.to_le_bytes()); // SubstituteNameOffset
        buf.extend_from_slice(&(sub_byte_len as u16).to_le_bytes()); // SubstituteNameLength
        buf.extend_from_slice(&(print_offset as u16).to_le_bytes()); // PrintNameOffset
        buf.extend_from_slice(&(print_byte_len as u16).to_le_bytes()); // PrintNameLength

        for code in substitute_utf16 {
            buf.extend_from_slice(&code.to_le_bytes());
        }
        buf.extend_from_slice(&0u16.to_le_bytes());
        for code in print_utf16 {
            buf.extend_from_slice(&code.to_le_bytes());
        }
        buf.extend_from_slice(&0u16.to_le_bytes());

        if link_path.exists() {
            return Err(CoreError::invalid_format(
                "junction",
                format!("link path '{}' already exists", link_path.display()),
            ));
        }

        if let Some(parent) = link_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| CoreError::io(parent, e))?;
        }
        std::fs::create_dir(link_path).map_err(|e| CoreError::io(link_path, e))?;

        let wide_link = Self::to_wide_null(link_path.as_os_str());
        let handle = unsafe {
            CreateFileW(
                wide_link.as_ptr(),
                FILE_GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };

        if handle == INVALID_HANDLE_VALUE {
            let err = std::io::Error::last_os_error();
            let _ = std::fs::remove_dir(link_path);
            return Err(CoreError::io(link_path, err));
        }

        let mut bytes_returned: u32 = 0;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_SET_REPARSE_POINT,
                buf.as_ptr().cast(),
                buf.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut bytes_returned,
                std::ptr::null_mut(),
            )
        };
        unsafe { CloseHandle(handle) };

        if ok == 0 {
            let err = std::io::Error::last_os_error();
            let _ = std::fs::remove_dir(link_path);
            return Err(CoreError::io(link_path, err));
        }

        Ok(())
    }
}

#[cfg(windows)]
impl FileLinkOps for WinFileLinkOps {
    fn is_link(&self, path: &Path) -> CoreResult<bool> {
        use std::os::windows::fs::MetadataExt;
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(CoreError::io(path, e)),
        };
        Ok(meta.file_type().is_symlink()
            || (meta.file_attributes() & Self::FILE_ATTRIBUTE_REPARSE_POINT) != 0)
    }

    fn link_target(&self, path: &Path) -> CoreResult<Option<PathBuf>> {
        if !self.is_link(path)? {
            return Ok(None);
        }
        match std::fs::read_link(path) {
            Ok(target) => Ok(Some(Self::strip_verbatim_prefix(target))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(CoreError::io(path, e)),
        }
    }

    fn create_link(&self, link_path: &Path, target_path: &Path) -> CoreResult<()> {
        Self::create_junction_native(link_path, target_path)
    }

    fn remove_link(&self, link_path: &Path) -> CoreResult<()> {
        if !self.is_link(link_path)? {
            return Err(CoreError::invalid_format(
                "junction",
                format!(
                    "'{}' is not a symlink or NTFS junction",
                    link_path.display()
                ),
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
impl FileLinkOps for WinFileLinkOps {
    fn is_link(&self, path: &Path) -> CoreResult<bool> {
        opengmod_core::platform::DefaultFsOps.is_link(path)
    }

    fn link_target(&self, path: &Path) -> CoreResult<Option<PathBuf>> {
        opengmod_core::platform::DefaultFsOps.link_target(path)
    }

    fn create_link(&self, link_path: &Path, target_path: &Path) -> CoreResult<()> {
        opengmod_core::platform::DefaultFsOps.create_link(link_path, target_path)
    }

    fn remove_link(&self, link_path: &Path) -> CoreResult<()> {
        opengmod_core::platform::DefaultFsOps.remove_link(link_path)
    }
}

/// Platform browser opener supporting HTTP/HTTPS URLs.
#[derive(Debug, Default, Clone, Copy)]
pub struct WinBrowserOpener;

impl BrowserOpener for WinBrowserOpener {
    fn open_url(&self, url: &str) -> CoreResult<()> {
        let lower = url.to_ascii_lowercase();
        if !lower.starts_with("https://") && !lower.starts_with("http://") {
            return Err(CoreError::invalid_format(
                "url",
                "only http:// and https:// URLs are permitted",
            ));
        }
        open_os_target(url).map_err(CoreError::Platform)
    }
}

/// Opens a validated local file or directory path in the OS shell.
pub fn open_local_path(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("路径不存在: {}", path.display()));
    }
    #[cfg(windows)]
    {
        Command::new("explorer")
            .arg(path)
            .spawn()
            .map_err(|e| format!("无法打开路径: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(path)
            .spawn()
            .map_err(|e| format!("无法打开路径: {e}"))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map_err(|e| format!("无法打开路径: {e}"))?;
        Ok(())
    }
}

fn open_os_target(target: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        Command::new("cmd")
            .args(["/C", "start", "", target])
            .spawn()
            .map_err(|e| format!("failed to open URL: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(target)
            .spawn()
            .map_err(|e| format!("failed to open URL: {e}"))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map_err(|e| format!("failed to open URL: {e}"))?;
        Ok(())
    }
}

/// Process launcher and monitor backed by `sysinfo`.
#[derive(Debug, Default, Clone, Copy)]
pub struct WinProcessLauncher;

impl WinProcessLauncher {
    /// Checks whether a game process matching known executable names is running.
    pub fn find_running_game(extra_exe_name: Option<&str>) -> Option<(u32, String)> {
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing()),
        );
        sys.refresh_processes(ProcessesToUpdate::All, true);

        let mut names = vec!["hl2_launcher.exe", "gmod_win64.exe", "gmod.exe", "hl2_linux"];
        if let Some(extra) = extra_exe_name {
            if !extra.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(extra)) {
                names.push(extra);
            }
        }

        for (pid, proc_info) in sys.processes() {
            let pname = proc_info.name().to_string_lossy();
            if names.iter().any(|target| pname.eq_ignore_ascii_case(target)) {
                return Some((pid.as_u32(), pname.into_owned()));
            }
        }
        None
    }
}

impl ProcessLauncher for WinProcessLauncher {
    fn launch(&self, spec: &ProcessSpec) -> CoreResult<ProcessHandle> {
        if !spec.program.is_file() {
            return Err(CoreError::NotFound(spec.program.clone()));
        }
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args);
        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd);
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        let child = cmd.spawn().map_err(|e| CoreError::io(&spec.program, e))?;
        Ok(ProcessHandle { pid: child.id() })
    }

    fn is_running(&self, handle: ProcessHandle) -> CoreResult<bool> {
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing()),
        );
        let pid = Pid::from_u32(handle.pid);
        sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
        Ok(sys.process(pid).is_some())
    }

    fn terminate(&self, handle: ProcessHandle) -> CoreResult<()> {
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing()),
        );
        let pid = Pid::from_u32(handle.pid);
        sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
        if let Some(proc_info) = sys.process(pid) {
            if proc_info.kill() {
                return Ok(());
            }
        }
        #[cfg(windows)]
        {
            let status = Command::new("taskkill")
                .args(["/PID", &handle.pid.to_string(), "/T", "/F"])
                .status()
                .map_err(|e| CoreError::Platform(format!("taskkill failed: {e}")))?;
            if status.success() {
                return Ok(());
            }
            return Err(CoreError::Platform(format!(
                "taskkill exited with status {status}"
            )));
        }
        #[cfg(not(windows))]
        {
            Err(CoreError::Platform(format!(
                "failed to terminate process {}",
                handle.pid
            )))
        }
    }
}

/// Platform trash stub. Never permanently deletes user files silently.
#[derive(Debug, Default, Clone, Copy)]
pub struct WinTrashOps;

impl TrashOps for WinTrashOps {
    fn move_to_trash(&self, _path: &Path) -> CoreResult<()> {
        Err(CoreError::Unsupported(
            "recycle bin integration is not enabled; user files are never deleted automatically"
                .to_string(),
        ))
    }
}

/// Secure credential store backed by Windows Credential Manager on Windows and
/// an ephemeral in-memory store on non-Windows targets (Linux Secret Service
/// can be plugged in later).
///
/// Only stores Steam refresh/machine tokens, never plaintext passwords.
pub struct WinTokenStorage {
    #[cfg(not(windows))]
    fallback: MemoryTokenStorage,
    #[cfg(windows)]
    prefix: String,
}

impl Default for WinTokenStorage {
    fn default() -> Self {
        Self::new()
    }
}

impl WinTokenStorage {
    pub fn new() -> Self {
        Self {
            #[cfg(not(windows))]
            fallback: MemoryTokenStorage::new(),
            #[cfg(windows)]
            prefix: "org.opengmod.tools/steam/".to_string(),
        }
    }

    #[cfg(windows)]
    fn target_name(&self, key: &str) -> Vec<u16> {
        format!("{}{}", self.prefix, key)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect()
    }
}

#[cfg(windows)]
impl CredentialStore for WinTokenStorage {
    fn get_secret(&self, key: &str) -> CoreResult<Option<Vec<u8>>> {
        use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;
        use windows_sys::Win32::Security::Credentials::{
            CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC,
        };

        let target = self.target_name(key);
        let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
                return Ok(None);
            }
            return Err(CoreError::Platform(format!("CredReadW failed: {err}")));
        }

        let bytes = unsafe {
            let cred = &*cred_ptr;
            let slice = if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
            };
            let out = slice.to_vec();
            CredFree(cred_ptr.cast());
            out
        };
        Ok(Some(bytes))
    }

    fn set_secret(&self, key: &str, value: &[u8]) -> CoreResult<()> {
        use windows_sys::Win32::Security::Credentials::{
            CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
        };

        let mut target = self.target_name(key);
        let mut user: Vec<u16> = key.encode_utf16().chain(std::iter::once(0)).collect();
        let cred = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            Comment: std::ptr::null_mut(),
            LastWritten: unsafe { std::mem::zeroed() },
            CredentialBlobSize: value.len() as u32,
            CredentialBlob: value.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: std::ptr::null_mut(),
            UserName: user.as_mut_ptr(),
        };

        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            return Err(CoreError::Platform(format!("CredWriteW failed: {err}")));
        }
        Ok(())
    }

    fn delete_secret(&self, key: &str) -> CoreResult<()> {
        use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;
        use windows_sys::Win32::Security::Credentials::{CredDeleteW, CRED_TYPE_GENERIC};

        let target = self.target_name(key);
        let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
                return Ok(());
            }
            return Err(CoreError::Platform(format!("CredDeleteW failed: {err}")));
        }
        Ok(())
    }
}

#[cfg(not(windows))]
impl CredentialStore for WinTokenStorage {
    fn get_secret(&self, key: &str) -> CoreResult<Option<Vec<u8>>> {
        self.fallback
            .load_refresh_token(key)
            .map(|opt| opt.map(|s| s.into_bytes()))
            .map_err(|e| CoreError::Platform(e.to_string()))
    }

    fn set_secret(&self, key: &str, value: &[u8]) -> CoreResult<()> {
        let text = String::from_utf8(value.to_vec())
            .map_err(|e| CoreError::Platform(format!("invalid UTF-8 secret: {e}")))?;
        self.fallback
            .save_refresh_token(key, &text)
            .map_err(|e| CoreError::Platform(e.to_string()))
    }

    fn delete_secret(&self, key: &str) -> CoreResult<()> {
        self.fallback
            .delete_refresh_token(key)
            .map_err(|e| CoreError::Platform(e.to_string()))
    }
}

impl TokenStorage for WinTokenStorage {
    fn load_refresh_token(&self, account_name: &str) -> SteamResult<Option<String>> {
        let bytes = self
            .get_secret(account_name)
            .map_err(|e| SteamError::Storage(e.to_string()))?;
        match bytes {
            Some(b) => String::from_utf8(b)
                .map(Some)
                .map_err(|e| SteamError::Storage(format!("corrupt token encoding: {e}"))),
            None => Ok(None),
        }
    }

    fn save_refresh_token(&self, account_name: &str, token: &str) -> SteamResult<()> {
        if account_name.trim().is_empty() || token.trim().is_empty() {
            return Err(SteamError::InvalidInput(
                "account_name and refresh token must be non-empty".into(),
            ));
        }
        self.set_secret(account_name, token.as_bytes())
            .map_err(|e| SteamError::Storage(e.to_string()))
    }

    fn delete_refresh_token(&self, account_name: &str) -> SteamResult<()> {
        self.delete_secret(account_name)
            .map_err(|e| SteamError::Storage(e.to_string()))
    }
}
