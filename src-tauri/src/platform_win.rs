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
use serde::{Deserialize, Serialize};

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
            CredWriteW, CREDENTIALW, CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE,
            CRED_TYPE_GENERIC,
        };

        if value.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
            return Err(CoreError::Platform(format!(
                "secret exceeds Windows Credential Manager limit ({} > {} bytes)",
                value.len(),
                CRED_MAX_CREDENTIAL_BLOB_SIZE
            )));
        }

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

#[cfg(windows)]
impl WinTokenStorage {
    fn enumerate_accounts_windows(&self) -> SteamResult<Vec<String>> {
        use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;
        use windows_sys::Win32::Security::Credentials::{
            CredEnumerateW, CredFree, CREDENTIALW, CRED_TYPE_GENERIC,
        };

        let filter: Vec<u16> = format!("{}*", self.prefix)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut count: u32 = 0;
        let mut creds_ptr: *mut *mut CREDENTIALW = std::ptr::null_mut();
        let ok = unsafe { CredEnumerateW(filter.as_ptr(), 0, &mut count, &mut creds_ptr) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
                return Ok(Vec::new());
            }
            return Err(SteamError::Storage(format!("CredEnumerateW failed: {err}")));
        }

        let mut accounts = Vec::new();
        unsafe {
            if !creds_ptr.is_null() && count > 0 {
                let slice = std::slice::from_raw_parts(creds_ptr, count as usize);
                for &cred_ptr in slice {
                    if cred_ptr.is_null() {
                        continue;
                    }
                    let cred = &*cred_ptr;
                    if cred.Type != CRED_TYPE_GENERIC || cred.TargetName.is_null() {
                        continue;
                    }
                    let mut len = 0usize;
                    while *cred.TargetName.add(len) != 0 {
                        len += 1;
                    }
                    let name_utf16 = std::slice::from_raw_parts(cred.TargetName, len);
                    let target = String::from_utf16_lossy(name_utf16);
                    if let Some(account) = target.strip_prefix(&self.prefix) {
                        if !account.trim().is_empty() {
                            accounts.push(account.to_string());
                        }
                    }
                }
            }
            if !creds_ptr.is_null() {
                CredFree(creds_ptr.cast());
            }
        }
        accounts.sort();
        accounts.dedup();
        Ok(accounts)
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

    fn list_accounts(&self) -> SteamResult<Vec<String>> {
        #[cfg(windows)]
        {
            self.enumerate_accounts_windows()
        }
        #[cfg(not(windows))]
        {
            self.fallback.list_accounts()
        }
    }
}

// ---------------------------------------------------------------------------
// Autostart, single instance and process helpers
// ---------------------------------------------------------------------------

pub const AUTOSTART_REG_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
pub const AUTOSTART_VALUE_NAME: &str = "OpenGModTools";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AutostartStatus {
    pub supported: bool,
    pub enabled: bool,
    pub registered_command: Option<String>,
    pub current_exe: Option<String>,
    pub exe_matches: bool,
}

/// start_minimized 为 true 时输出 `"<exe>" --silent`，否则输出 `"<exe>"`。
pub fn build_autostart_command(exe: &Path, start_minimized: bool) -> String {
    let quoted = format!("\"{}\"", exe.display());
    if start_minimized {
        format!("{quoted} --silent")
    } else {
        quoted
    }
}

pub fn current_exe_path() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

#[cfg_attr(not(windows), allow(dead_code))]
fn parse_registered_command_exe(command: &str) -> Option<&str> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let exe = &rest[..end];
        if exe.is_empty() {
            None
        } else {
            Some(exe)
        }
    } else {
        let end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
        let exe = &trimmed[..end];
        if exe.is_empty() {
            None
        } else {
            Some(exe)
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn normalize_exe_for_compare(raw: &str) -> String {
    let mut s = raw.trim().trim_matches('"').trim().replace('/', "\\");
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        s = format!(r"\\{rest}");
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest.to_string();
    }
    s.to_lowercase()
}

#[cfg_attr(not(windows), allow(dead_code))]
fn command_matches_exe(registered: &str, current: &Path) -> bool {
    match parse_registered_command_exe(registered) {
        Some(parsed) => {
            normalize_exe_for_compare(parsed)
                == normalize_exe_for_compare(&current.to_string_lossy())
        }
        None => false,
    }
}

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
struct RegKey(windows_sys::Win32::System::Registry::HKEY);

#[cfg(windows)]
impl Drop for RegKey {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Registry::RegCloseKey(self.0);
        }
    }
}

#[cfg(windows)]
fn open_run_key(access: u32) -> Result<RegKey, u32> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{RegOpenKeyExW, HKEY, HKEY_CURRENT_USER};

    let subkey = to_wide_null(AUTOSTART_REG_KEY);
    let mut key: HKEY = std::ptr::null_mut();
    let res = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            access,
            &mut key,
        )
    };
    if res == ERROR_SUCCESS {
        Ok(RegKey(key))
    } else {
        Err(res)
    }
}

#[cfg(windows)]
fn open_or_create_run_key() -> Result<RegKey, String> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegCreateKeyExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
    };

    match open_run_key(KEY_SET_VALUE) {
        Ok(key) => Ok(key),
        Err(ERROR_FILE_NOT_FOUND) => {
            let subkey = to_wide_null(AUTOSTART_REG_KEY);
            let mut key: HKEY = std::ptr::null_mut();
            let res = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                    0,
                    std::ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    std::ptr::null(),
                    &mut key,
                    std::ptr::null_mut(),
                )
            };
            if res == ERROR_SUCCESS {
                Ok(RegKey(key))
            } else {
                Err(format!("创建开机自启动注册表项失败 (Win32 错误 {res})"))
            }
        }
        Err(code) => Err(format!("打开开机自启动注册表项失败 (Win32 错误 {code})")),
    }
}

#[cfg(windows)]
fn read_autostart_command() -> Result<Option<String>, String> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{RegQueryValueExW, KEY_READ, REG_VALUE_TYPE};

    let key = match open_run_key(KEY_READ) {
        Ok(k) => k,
        Err(ERROR_FILE_NOT_FOUND) => return Ok(None),
        Err(code) => return Err(format!("打开开机自启动注册表项失败 (Win32 错误 {code})")),
    };

    let value_name = to_wide_null(AUTOSTART_VALUE_NAME);
    let mut value_type: REG_VALUE_TYPE = 0;
    let mut size: u32 = 0;
    let res = unsafe {
        RegQueryValueExW(
            key.0,
            value_name.as_ptr(),
            std::ptr::null(),
            &mut value_type,
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if res == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if res != ERROR_SUCCESS && res != ERROR_MORE_DATA {
        return Err(format!("查询开机自启动注册表项失败 (Win32 错误 {res})"));
    }
    if size == 0 {
        return Ok(Some(String::new()));
    }

    let mut buf: Vec<u8> = vec![0u8; size as usize];
    let mut read_size = size;
    let res = unsafe {
        RegQueryValueExW(
            key.0,
            value_name.as_ptr(),
            std::ptr::null(),
            &mut value_type,
            buf.as_mut_ptr(),
            &mut read_size,
        )
    };
    if res != ERROR_SUCCESS {
        return Err(format!("读取开机自启动注册表项失败 (Win32 错误 {res})"));
    }

    let byte_len = (read_size as usize).min(buf.len());
    let units_len = byte_len / 2;
    let mut units = Vec::with_capacity(units_len);
    for chunk in buf[..units_len * 2].chunks_exact(2) {
        units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
    }
    while units.last() == Some(&0) {
        units.pop();
    }
    Ok(Some(String::from_utf16_lossy(&units)))
}

/// 读取 HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run 下键值 OpenGModTools（REG_SZ）。
pub fn get_autostart_status() -> AutostartStatus {
    #[cfg(windows)]
    {
        let current = current_exe_path();
        let registered_command = read_autostart_command().ok().flatten();
        let enabled = registered_command.is_some();
        let current_exe = current
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        let exe_matches = match (&registered_command, &current) {
            (Some(cmd), Some(exe)) => command_matches_exe(cmd, exe),
            _ => false,
        };
        AutostartStatus {
            supported: true,
            enabled,
            registered_command,
            current_exe,
            exe_matches,
        }
    }
    #[cfg(not(windows))]
    {
        let current_exe = current_exe_path().map(|p| p.to_string_lossy().into_owned());
        AutostartStatus {
            supported: false,
            enabled: false,
            registered_command: None,
            current_exe,
            exe_matches: false,
        }
    }
}

/// enabled=true 写入/覆盖 Run 项为 build_autostart_command(current_exe, start_minimized)；
/// enabled=false 删除该项（不存在也视为成功）。返回写入/删除后的真实状态。
pub fn set_autostart(enabled: bool, start_minimized: bool) -> Result<AutostartStatus, String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
        use windows_sys::Win32::System::Registry::{
            RegDeleteValueW, RegSetValueExW, KEY_SET_VALUE, REG_SZ,
        };

        if enabled {
            let exe = current_exe_path().ok_or_else(|| "无法获取当前程序路径".to_string())?;
            let command = build_autostart_command(&exe, start_minimized);
            let data: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
            let value_name = to_wide_null(AUTOSTART_VALUE_NAME);
            let key = open_or_create_run_key()?;
            let res = unsafe {
                RegSetValueExW(
                    key.0,
                    value_name.as_ptr(),
                    0,
                    REG_SZ,
                    data.as_ptr().cast::<u8>(),
                    (data.len() * 2) as u32,
                )
            };
            if res != ERROR_SUCCESS {
                return Err(format!("写入开机自启动注册表项失败 (Win32 错误 {res})"));
            }
        } else {
            match open_run_key(KEY_SET_VALUE) {
                Ok(key) => {
                    let value_name = to_wide_null(AUTOSTART_VALUE_NAME);
                    let res = unsafe { RegDeleteValueW(key.0, value_name.as_ptr()) };
                    if res != ERROR_SUCCESS && res != ERROR_FILE_NOT_FOUND {
                        return Err(format!("删除开机自启动注册表项失败 (Win32 错误 {res})"));
                    }
                }
                Err(ERROR_FILE_NOT_FOUND) => {}
                Err(code) => {
                    return Err(format!("打开开机自启动注册表项失败 (Win32 错误 {code})"));
                }
            }
        }
        Ok(get_autostart_status())
    }
    #[cfg(not(windows))]
    {
        let _ = start_minimized;
        if enabled {
            Err("开机自启动仅支持 Windows".to_string())
        } else {
            Ok(get_autostart_status())
        }
    }
}

/// 若当前已有注册表 Run 项（enabled），用当前 exe 与给定 start_minimized 重写以同步路径；
/// 否则原样返回状态。
pub fn sync_autostart_if_enabled(start_minimized: bool) -> Result<AutostartStatus, String> {
    #[cfg(windows)]
    {
        let status = get_autostart_status();
        if status.enabled {
            set_autostart(true, start_minimized)
        } else {
            Ok(status)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = start_minimized;
        Ok(get_autostart_status())
    }
}

/// 持有多实例互斥锁句柄（Windows Named Mutex），Drop 时 CloseHandle。
pub struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: isize,
}

unsafe impl Send for SingleInstanceGuard {}
unsafe impl Sync for SingleInstanceGuard {}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            if self.handle != 0 {
                use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
                unsafe {
                    CloseHandle(self.handle as HANDLE);
                }
            }
        }
    }
}

/// 尝试获取命名互斥锁：若已存在则返回 None。非 Windows 恒返回 Some。
pub fn try_acquire_single_instance(name: &str) -> Option<SingleInstanceGuard> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
        use windows_sys::Win32::System::Threading::CreateMutexW;

        let wide = to_wide_null(name);
        let handle = unsafe { CreateMutexW(std::ptr::null(), 1, wide.as_ptr()) };
        if handle.is_null() {
            return None;
        }
        let last_error = unsafe { GetLastError() };
        if last_error == ERROR_ALREADY_EXISTS {
            unsafe {
                CloseHandle(handle);
            }
            return None;
        }
        Some(SingleInstanceGuard {
            handle: handle as isize,
        })
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        Some(SingleInstanceGuard {})
    }
}

/// pid 是否存活。
pub fn is_pid_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{
            CloseHandle, GetLastError, ERROR_ACCESS_DENIED, STILL_ACTIVE,
        };
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        if pid == 0 {
            return false;
        }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
        }
        let mut exit_code: u32 = 0;
        let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
        unsafe {
            CloseHandle(handle);
        }
        ok != 0 && exit_code == STILL_ACTIVE as u32
    }
    #[cfg(not(windows))]
    {
        if pid == 0 {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            Path::new("/proc").join(pid.to_string()).exists()
        }
        #[cfg(not(target_os = "linux"))]
        {
            true
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn parse_windows_proxy_server(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if !trimmed.contains('=') {
        let with_scheme = if trimmed.contains("://") {
            trimmed.to_string()
        } else {
            format!("http://{trimmed}")
        };
        return Some(with_scheme);
    }

    let mut https_entry: Option<String> = None;
    let mut http_entry: Option<String> = None;
    for part in trimmed.split(';') {
        let part = part.trim();
        let Some((scheme, addr)) = part.split_once('=') else {
            continue;
        };
        let scheme_l = scheme.trim().to_ascii_lowercase();
        let addr = addr.trim();
        if addr.is_empty() {
            continue;
        }
        let val = if addr.contains("://") {
            addr.to_string()
        } else {
            format!("http://{addr}")
        };
        match scheme_l.as_str() {
            "https" => https_entry = Some(val),
            "http" => http_entry = Some(val),
            _ => {}
        }
    }
    https_entry.or(http_entry)
}

#[cfg(windows)]
fn read_windows_inet_proxy() -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD, REG_SZ,
    };

    let subkey = to_wide_null(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
    let mut key: HKEY = std::ptr::null_mut();
    let res = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_READ,
            &mut key,
        )
    };
    if res != ERROR_SUCCESS || key.is_null() {
        return None;
    }
    let key = RegKey(key);

    // Check ProxyEnable == 1
    let enable_name = to_wide_null("ProxyEnable");
    let mut val_type: u32 = 0;
    let mut enable_val: u32 = 0;
    let mut enable_size: u32 = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        RegQueryValueExW(
            key.0,
            enable_name.as_ptr(),
            std::ptr::null_mut(),
            &mut val_type,
            (&mut enable_val as *mut u32).cast(),
            &mut enable_size,
        )
    };
    if ok != ERROR_SUCCESS || val_type != REG_DWORD || enable_val != 1 {
        return None;
    }

    // Read ProxyServer string
    let server_name = to_wide_null("ProxyServer");
    let mut server_type: u32 = 0;
    let mut buf_bytes: u32 = 0;
    let ok = unsafe {
        RegQueryValueExW(
            key.0,
            server_name.as_ptr(),
            std::ptr::null_mut(),
            &mut server_type,
            std::ptr::null_mut(),
            &mut buf_bytes,
        )
    };
    if ok != ERROR_SUCCESS || server_type != REG_SZ || buf_bytes < 2 {
        return None;
    }
    let word_len = (buf_bytes as usize + 1) / 2;
    let mut buf = vec![0u16; word_len];
    let ok = unsafe {
        RegQueryValueExW(
            key.0,
            server_name.as_ptr(),
            std::ptr::null_mut(),
            &mut server_type,
            buf.as_mut_ptr().cast(),
            &mut buf_bytes,
        )
    };
    if ok != ERROR_SUCCESS {
        return None;
    }
    let nul_pos = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let server = String::from_utf16_lossy(&buf[..nul_pos]);
    parse_windows_proxy_server(&server)
}

/// Reads the system HTTP/HTTPS proxy from Windows Internet Settings registry
/// (`ProxyEnable=1` + `ProxyServer`), falling back to standard proxy env vars.
pub fn read_system_proxy() -> Option<String> {
    #[cfg(windows)]
    {
        if let Some(proxy) = read_windows_inet_proxy() {
            return Some(proxy);
        }
    }
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_windows_proxy_server_formats() {
        assert_eq!(
            parse_windows_proxy_server("127.0.0.1:7897").as_deref(),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(
            parse_windows_proxy_server("http://127.0.0.1:7897").as_deref(),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(
            parse_windows_proxy_server("http=127.0.0.1:7897;https=127.0.0.1:7898").as_deref(),
            Some("http://127.0.0.1:7898")
        );
        assert_eq!(
            parse_windows_proxy_server("http=127.0.0.1:7897;socks=127.0.0.1:1080").as_deref(),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(parse_windows_proxy_server("   "), None);
        assert_eq!(parse_windows_proxy_server("socks=127.0.0.1:1080"), None);
    }

    #[test]
    fn builds_autostart_command_without_silent() {
        let exe = Path::new(r"C:\Program Files\OpenGMod\opengmod-tools.exe");
        assert_eq!(
            build_autostart_command(exe, false),
            "\"C:\\Program Files\\OpenGMod\\opengmod-tools.exe\""
        );
    }

    #[test]
    fn builds_autostart_command_with_silent() {
        let exe = Path::new(r"D:\apps\opengmod.exe");
        assert_eq!(
            build_autostart_command(exe, true),
            "\"D:\\apps\\opengmod.exe\" --silent"
        );
    }

    #[test]
    fn parses_quoted_and_unquoted_registered_commands() {
        assert_eq!(
            parse_registered_command_exe("\"C:\\Program Files\\App\\app.exe\" --silent"),
            Some(r"C:\Program Files\App\app.exe")
        );
        assert_eq!(
            parse_registered_command_exe(r"C:\App\app.exe --silent"),
            Some(r"C:\App\app.exe")
        );
        assert_eq!(
            parse_registered_command_exe(r"C:\App\app.exe"),
            Some(r"C:\App\app.exe")
        );
        assert_eq!(parse_registered_command_exe("   "), None);
        assert_eq!(parse_registered_command_exe("\"unterminated"), None);
    }

    #[test]
    fn compares_exe_paths_case_insensitively() {
        let exe = Path::new(r"C:\Program Files\OpenGMod\opengmod-tools.exe");
        assert!(command_matches_exe(
            "\"c:\\program files\\opengmod\\OPENGMOD-TOOLS.EXE\" --silent",
            exe
        ));
        let exe2 = Path::new(r"C:\Apps\opengmod.exe");
        assert!(command_matches_exe("c:/apps/OpenGMod.exe --silent", exe2));
        assert!(!command_matches_exe("\"C:\\Other\\opengmod-tools.exe\"", exe));
    }
}

