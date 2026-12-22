//! C ABI and JSON-RPC dispatch bridge for OpenGMod Tools.
//!
//! This crate exposes a stable, self-contained C11 interface (`include/opengmod_tools.h`)
//! so the Android launcher (`srceng-launcher_cn`) can integrate OpenGMod Tools
//! without Tauri or Windows-only dependencies.

use std::collections::HashSet;
use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::slice;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Binary ABI contract version matching `OGM_ABI_VERSION` in `opengmod_tools.h`.
pub const ABI_VERSION: u32 = 1;

/// Static NUL-terminated crate version string returned by [`ogm_version`].
const VERSION_CSTR: &CStr = match CStr::from_bytes_with_nul(
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes(),
) {
    Ok(cstr) => cstr,
    Err(_) => panic!("CARGO_PKG_VERSION must not contain NUL bytes"),
};

/// Log severity levels matching `OGM_LOG_*` in `opengmod_tools.h`.
pub const LOG_TRACE: i32 = 0;
pub const LOG_DEBUG: i32 = 1;
pub const LOG_INFO: i32 = 2;
pub const LOG_WARN: i32 = 3;
pub const LOG_ERROR: i32 = 4;

/// C callback table supplied by the host (e.g., Android Kotlin layer).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OgmPlatformCallbacks {
    pub user_data: *mut core::ffi::c_void,
    pub open_browser: Option<extern "C" fn(user_data: *mut core::ffi::c_void, url: *const c_char) -> i32>,
    pub store_secret: Option<
        extern "C" fn(
            user_data: *mut core::ffi::c_void,
            key: *const c_char,
            data: *const u8,
            len: usize,
        ) -> i32,
    >,
    pub load_secret: Option<
        extern "C" fn(
            user_data: *mut core::ffi::c_void,
            key: *const c_char,
            out_data: *mut *mut u8,
            out_len: *mut usize,
        ) -> i32,
    >,
    pub free_secret_buffer: Option<
        extern "C" fn(user_data: *mut core::ffi::c_void, data: *mut u8, len: usize),
    >,
    pub delete_secret: Option<extern "C" fn(user_data: *mut core::ffi::c_void, key: *const c_char) -> i32>,
    pub move_to_trash: Option<extern "C" fn(user_data: *mut core::ffi::c_void, path: *const c_char) -> i32>,
    pub log_callback: Option<
        extern "C" fn(
            user_data: *mut core::ffi::c_void,
            level: i32,
            tag: *const c_char,
            message: *const c_char,
        ),
    >,
}

// Safety: Host contract in opengmod_tools.h requires callbacks and user_data to be
// safe to invoke across threads when ogm_call_json is used concurrently.
unsafe impl Send for OgmPlatformCallbacks {}
unsafe impl Sync for OgmPlatformCallbacks {}

impl Default for OgmPlatformCallbacks {
    fn default() -> Self {
        Self {
            user_data: ptr::null_mut(),
            open_browser: None,
            store_secret: None,
            load_secret: None,
            free_secret_buffer: None,
            delete_secret: None,
            move_to_trash: None,
            log_callback: None,
        }
    }
}

impl OgmPlatformCallbacks {
    fn flags(&self) -> CallbackFlags {
        CallbackFlags {
            open_browser: self.open_browser.is_some(),
            store_secret: self.store_secret.is_some(),
            load_secret: self.load_secret.is_some(),
            delete_secret: self.delete_secret.is_some(),
            move_to_trash: self.move_to_trash.is_some(),
            log_callback: self.log_callback.is_some(),
        }
    }

    pub fn invoke_open_browser(&self, url: &str) -> Result<(), String> {
        let func = self
            .open_browser
            .ok_or_else(|| "open_browser callback is not registered".to_string())?;
        let c_url = CString::new(url).map_err(|_| "url contains NUL byte".to_string())?;
        let rc = func(self.user_data, c_url.as_ptr());
        if rc == 0 {
            Ok(())
        } else {
            Err(format!("open_browser callback returned error code {rc}"))
        }
    }

    pub fn invoke_store_secret(&self, key: &str, data: &[u8]) -> Result<(), String> {
        let func = self
            .store_secret
            .ok_or_else(|| "store_secret callback is not registered".to_string())?;
        let c_key = CString::new(key).map_err(|_| "key contains NUL byte".to_string())?;
        let rc = func(self.user_data, c_key.as_ptr(), data.as_ptr(), data.len());
        if rc == 0 {
            Ok(())
        } else {
            Err(format!("store_secret callback returned error code {rc}"))
        }
    }

    pub fn invoke_load_secret(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        let func = self
            .load_secret
            .ok_or_else(|| "load_secret callback is not registered".to_string())?;
        let c_key = CString::new(key).map_err(|_| "key contains NUL byte".to_string())?;
        let mut out_data: *mut u8 = ptr::null_mut();
        let mut out_len: usize = 0;
        let rc = func(self.user_data, c_key.as_ptr(), &mut out_data, &mut out_len);
        if rc != 0 {
            return Ok(None);
        }
        if out_data.is_null() {
            return Ok(Some(Vec::new()));
        }
        // Safety: host returned rc == 0 with non-null buffer of length `out_len`.
        let bytes = unsafe { slice::from_raw_parts(out_data, out_len) }.to_vec();
        if let Some(free_fn) = self.free_secret_buffer {
            free_fn(self.user_data, out_data, out_len);
        }
        Ok(Some(bytes))
    }

    pub fn invoke_delete_secret(&self, key: &str) -> Result<(), String> {
        let func = self
            .delete_secret
            .ok_or_else(|| "delete_secret callback is not registered".to_string())?;
        let c_key = CString::new(key).map_err(|_| "key contains NUL byte".to_string())?;
        let rc = func(self.user_data, c_key.as_ptr());
        if rc == 0 {
            Ok(())
        } else {
            Err(format!("delete_secret callback returned error code {rc}"))
        }
    }

    pub fn invoke_move_to_trash(&self, path: &str) -> Result<(), String> {
        let func = self
            .move_to_trash
            .ok_or_else(|| "move_to_trash callback is not registered".to_string())?;
        let c_path = CString::new(path).map_err(|_| "path contains NUL byte".to_string())?;
        let rc = func(self.user_data, c_path.as_ptr());
        if rc == 0 {
            Ok(())
        } else {
            Err(format!("move_to_trash callback returned error code {rc}"))
        }
    }

    pub fn invoke_log(&self, level: i32, tag: &str, message: &str) {
        if let Some(func) = self.log_callback {
            if let (Ok(c_tag), Ok(c_msg)) = (CString::new(tag), CString::new(message)) {
                func(self.user_data, level, c_tag.as_ptr(), c_msg.as_ptr());
            }
        }
    }
}

/// Optional runtime configuration passed to [`ogm_init`].
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct InitConfig {
    pub game_root: Option<String>,
    pub game_dir: String,
    pub default_branch: String,
    pub ipc_endpoint: Option<String>,
}

impl Default for InitConfig {
    fn default() -> Self {
        Self {
            game_root: None,
            game_dir: "garrysmod".to_string(),
            default_branch: "dev".to_string(),
            ipc_endpoint: None,
        }
    }
}

struct HandleState {
    config: InitConfig,
    callbacks: OgmPlatformCallbacks,
}

/// Opaque runtime handle exposed to C as `ogm_handle_t`.
#[repr(C)]
pub struct OgmHandle {
    state: Mutex<HandleState>,
}

/// Uniform JSON-RPC error payload.
#[derive(Debug, Clone, Serialize)]
struct RpcError {
    code: &'static str,
    message: String,
}

#[derive(Debug, Clone, Serialize)]
struct CallbackFlags {
    open_browser: bool,
    store_secret: bool,
    load_secret: bool,
    delete_secret: bool,
    move_to_trash: bool,
    log_callback: bool,
}

/// Launch profile parameters accepted by `game.build_launch_args`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct LaunchArgsParams {
    pub branch: Option<String>,
    pub game_dir: Option<String>,
    pub windowed: bool,
    pub noborder: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub novid: bool,
    pub no_background_level: bool,
    pub console: bool,
    pub condebug: bool,
    pub nocrashdialog: bool,
    pub nosteam: bool,
    pub insecure: bool,
    pub nomouse: bool,
    pub nojoy: bool,
    pub nosound: bool,
    pub language: Option<String>,
    pub map: Option<String>,
    pub mat_picmip: Option<i32>,
    pub extra_args: Vec<String>,
}

fn ok_envelope(data: Value) -> String {
    json!({
        "ok": true,
        "data": data
    })
    .to_string()
}

fn err_envelope(code: &'static str, message: impl Into<String>) -> String {
    json!({
        "ok": false,
        "error": RpcError {
            code,
            message: message.into(),
        }
    })
    .to_string()
}

fn string_to_c_heap(s: String) -> *mut c_char {
    match CString::new(s) {
        Ok(cs) => cs.into_raw(),
        Err(_) => {
            // Fallback envelope contains no NUL bytes.
            let sanitized = err_envelope("INTERNAL_ERROR", "response contained embedded NUL byte");
            CString::new(sanitized)
                .map(CString::into_raw)
                .unwrap_or(ptr::null_mut())
        }
    }
}

unsafe fn read_optional_cstr<'a>(ptr: *const c_char) -> Result<Option<&'a str>, &'static str> {
    if ptr.is_null() {
        return Ok(None);
    }
    CStr::from_ptr(ptr)
        .to_str()
        .map(Some)
        .map_err(|_| "INVALID_UTF8")
}

fn parse_init_config(raw: Option<&str>) -> Result<InitConfig, String> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(InitConfig::default());
    };
    let value: Value = serde_json::from_str(text).map_err(|e| format!("invalid config JSON: {e}"))?;
    if !value.is_object() {
        return Err("config JSON must be an object".to_string());
    }
    serde_json::from_value(value).map_err(|e| format!("invalid config fields: {e}"))
}

fn is_valid_loopback_endpoint(endpoint: &str) -> bool {
    let trimmed = endpoint.trim();
    let without_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    let authority = without_scheme.split('/').next().unwrap_or("");
    if authority.starts_with('[') {
        authority.starts_with("[::1]")
    } else {
        let host = authority.split(':').next().unwrap_or("");
        host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost")
    }
}

fn quote_arg_if_needed(arg: &str) -> String {
    if arg.is_empty() || arg.chars().any(|c| c.is_whitespace() || c == '"') {
        let escaped = arg.replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        arg.to_string()
    }
}

/// Build Source/GMod command-line arguments matching `opengmod-core` conventions
/// and `ValveActivity2.kt` Android flags.
pub fn build_launch_args(params: &LaunchArgsParams, default_branch: &str) -> Vec<String> {
    let mut args = Vec::new();

    if let Some(game_dir) = params.game_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push("-game".to_string());
        args.push(game_dir.to_string());
    }

    let branch = match params.branch.as_deref() {
        Some(raw) => raw.trim(),
        None => default_branch.trim(),
    };
    if !branch.is_empty() {
        args.push("-branch".to_string());
        args.push(branch.to_string());
    }

    if params.windowed {
        args.push("-windowed".to_string());
    }
    if params.noborder {
        args.push("-noborder".to_string());
    }
    if let Some(w) = params.width.filter(|&v| v > 0) {
        args.push("-w".to_string());
        args.push(w.to_string());
    }
    if let Some(h) = params.height.filter(|&v| v > 0) {
        args.push("-h".to_string());
        args.push(h.to_string());
    }
    if params.novid {
        args.push("-novid".to_string());
    }
    if params.no_background_level {
        args.push("-nobackgroundlevel".to_string());
    }
    if params.console {
        args.push("-console".to_string());
    }
    if params.condebug {
        args.push("-condebug".to_string());
    }
    if params.nocrashdialog {
        args.push("-nocrashdialog".to_string());
    }
    if params.nosteam {
        args.push("-nosteam".to_string());
    }
    if params.insecure {
        args.push("-insecure".to_string());
    }
    if params.nomouse {
        args.push("-nomouse".to_string());
    }
    if params.nojoy {
        args.push("-nojoy".to_string());
    }
    if params.nosound {
        args.push("-nosound".to_string());
    }
    if let Some(lang) = params.language.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push("-language".to_string());
        args.push(lang.to_string());
    }
    if let Some(picmip) = params.mat_picmip {
        args.push("+mat_picmip".to_string());
        args.push(picmip.to_string());
    }
    if let Some(map) = params.map.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push("+map".to_string());
        args.push(map.to_string());
    }
    for extra in &params.extra_args {
        let trimmed = extra.trim();
        if !trimmed.is_empty() {
            args.push(trimmed.to_string());
        }
    }

    args
}

/// Extract numeric Steam Workshop IDs from raw IDs, URLs, collection URLs, or
/// whitespace/comma/semicolon-separated batch lists.
pub fn parse_workshop_input(input: &str) -> (Vec<u64>, Vec<String>) {
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    let mut invalid = Vec::new();

    for raw in input.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }

        if let Some(id) = extract_workshop_id_from_token(token) {
            if seen.insert(id) {
                ids.push(id);
            }
        } else {
            invalid.push(token.to_string());
        }
    }

    (ids, invalid)
}

fn extract_workshop_id_from_token(token: &str) -> Option<u64> {
    if token.chars().all(|c| c.is_ascii_digit()) {
        return token.parse::<u64>().ok().filter(|&v| v > 0);
    }

    let lower = token.to_ascii_lowercase();
    let looks_like_steam_url = lower.contains("steamcommunity.com/")
        || lower.contains("filedetails")
        || lower.contains("id=");
    if !looks_like_steam_url {
        return None;
    }

    let query = token.split_once('?')?.1;
    let query_no_frag = query.split('#').next().unwrap_or(query);
    for pair in query_no_frag.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k.eq_ignore_ascii_case("id") {
            let digits = v.trim();
            if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
                return digits.parse::<u64>().ok().filter(|&id| id > 0);
            }
        }
    }

    None
}

fn dispatch_method(handle: &OgmHandle, method: &str, params: Value) -> String {
    let (default_branch, ipc_endpoint, callbacks) = {
        let guard = match handle.state.lock() {
            Ok(g) => g,
            Err(_) => return err_envelope("LOCK_POISONED", "runtime state mutex is poisoned"),
        };
        (
            guard.config.default_branch.clone(),
            guard.config.ipc_endpoint.clone(),
            guard.callbacks,
        )
    };

    match method {
        "version" => ok_envelope(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "abi_version": ABI_VERSION,
            "crate_name": env!("CARGO_PKG_NAME"),
            "target_arch": std::env::consts::ARCH,
            "target_os": std::env::consts::OS,
        })),
        "ping" => {
            let echo = params.get("echo").cloned().unwrap_or(Value::Null);
            ok_envelope(json!({
                "pong": true,
                "message": "ok",
                "echo": echo,
            }))
        }
        "capabilities.get" => {
            let cb_flags = callbacks.flags();
            ok_envelope(json!({
                "abi_version": ABI_VERSION,
                "ntfs_junctions": cfg!(windows),
                "symlinks": cfg!(unix),
                "legacy_gma_detection": true,
                "gma_conflict_model": "per_path",
                "steam_login_gate": true,
                "steam_ipc_loopback_only": true,
                "vac_supported": false,
                "min_android_sdk": 24,
                "supported_android_abis": ["arm64-v8a", "armeabi-v7a"],
                "use_legacy_jni_packaging": true,
                "preferences_file": "mod",
                "app_lib_path_source": "ApplicationInfo.nativeLibraryDir",
                "platform_callbacks": cb_flags,
            }))
        }
        "game.build_launch_args" => {
            let parsed: LaunchArgsParams = match serde_json::from_value(params) {
                Ok(p) => p,
                Err(e) => return err_envelope("INVALID_PARAMS", format!("invalid launch params: {e}")),
            };
            let args = build_launch_args(&parsed, &default_branch);
            let command_line = args
                .iter()
                .map(|a| quote_arg_if_needed(a))
                .collect::<Vec<_>>()
                .join(" ");
            ok_envelope(json!({
                "args": args,
                "command_line": command_line,
            }))
        }
        "workshop.parse_input" => {
            let input = match params.get("input").and_then(Value::as_str) {
                Some(s) => s,
                None => {
                    return err_envelope(
                        "INVALID_PARAMS",
                        "missing string field 'input'",
                    );
                }
            };
            let (ids, invalid_tokens) = parse_workshop_input(input);
            ok_envelope(json!({
                "ids": ids,
                "count": ids.len(),
                "invalid_tokens": invalid_tokens,
            }))
        }
        "steam.status" => {
            let safe_endpoint = ipc_endpoint
                .as_deref()
                .filter(|ep| is_valid_loopback_endpoint(ep));
            callbacks.invoke_log(
                LOG_DEBUG,
                "opengmod-ffi",
                "steam.status requested: login_required, vac_supported=false",
            );
            ok_envelope(json!({
                "logged_in": false,
                "state": "login_required",
                "login_required": true,
                "vac_supported": false,
                "vac_reason": "Unsigned game modules cannot join VAC-secured official servers.",
                "ipc_bind_policy": "loopback_only",
                "ipc_endpoint": safe_endpoint,
                "account": Value::Null,
            }))
        }
        _ => err_envelope("METHOD_NOT_FOUND", format!("unknown method: {method}")),
    }
}

fn init_inner(
    config_json: *const c_char,
    callbacks: Option<OgmPlatformCallbacks>,
) -> *mut OgmHandle {
    let raw_cfg = match unsafe { read_optional_cstr(config_json) } {
        Ok(s) => s,
        Err(_) => return ptr::null_mut(),
    };
    let config = match parse_init_config(raw_cfg) {
        Ok(c) => c,
        Err(_) => return ptr::null_mut(),
    };
    let cb = callbacks.unwrap_or_default();
    cb.invoke_log(LOG_INFO, "opengmod-ffi", "runtime handle initialized");

    let handle = Box::new(OgmHandle {
        state: Mutex::new(HandleState {
            config,
            callbacks: cb,
        }),
    });
    Box::into_raw(handle)
}

/// Create a new runtime handle with optional JSON configuration.
///
/// # Safety
/// If `config_json` is non-null, it must point to a valid NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C" fn ogm_init(config_json: *const c_char) -> *mut OgmHandle {
    catch_unwind(AssertUnwindSafe(|| init_inner(config_json, None))).unwrap_or(ptr::null_mut())
}

/// Create a new runtime handle with optional JSON configuration and host callbacks.
///
/// # Safety
/// If `config_json` is non-null, it must point to a valid NUL-terminated C string.
/// If `callbacks` is non-null, it must point to a valid `OgmPlatformCallbacks` struct.
#[no_mangle]
pub unsafe extern "C" fn ogm_init_with_callbacks(
    config_json: *const c_char,
    callbacks: *const OgmPlatformCallbacks,
) -> *mut OgmHandle {
    catch_unwind(AssertUnwindSafe(|| {
        let cb = if callbacks.is_null() {
            None
        } else {
            Some(*callbacks)
        };
        init_inner(config_json, cb)
    }))
    .unwrap_or(ptr::null_mut())
}

/// Replace or clear the host platform callbacks on an existing handle.
///
/// # Safety
/// `handle` must be null or a valid pointer returned by `ogm_init` / `ogm_init_with_callbacks`.
/// If `callbacks` is non-null, it must point to a valid `OgmPlatformCallbacks` struct.
#[no_mangle]
pub unsafe extern "C" fn ogm_set_callbacks(
    handle: *mut OgmHandle,
    callbacks: *const OgmPlatformCallbacks,
) {
    if handle.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let handle_ref = &*handle;
        if let Ok(mut guard) = handle_ref.state.lock() {
            guard.callbacks = if callbacks.is_null() {
                OgmPlatformCallbacks::default()
            } else {
                *callbacks
            };
        }
    }));
}

/// Destroy a handle created by [`ogm_init`] or [`ogm_init_with_callbacks`].
///
/// # Safety
/// `handle` must be null or a live pointer created by this library, and must not
/// be used by any other thread during or after this call.
#[no_mangle]
pub unsafe extern "C" fn ogm_free(handle: *mut OgmHandle) {
    if handle.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        drop(Box::from_raw(handle));
    }));
}

/// Invoke a JSON-RPC method and return a heap-allocated JSON envelope string.
///
/// # Safety
/// `handle` must be null or a valid live handle pointer.
/// `method` and `params_json`, when non-null, must point to valid NUL-terminated C strings.
/// The returned string must be freed with [`ogm_string_free`].
#[no_mangle]
pub unsafe extern "C" fn ogm_call_json(
    handle: *mut OgmHandle,
    method: *const c_char,
    params_json: *const c_char,
) -> *mut c_char {
    let response = catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return err_envelope("NULL_HANDLE", "ogm_handle_t pointer is null");
        }
        let method_str = match read_optional_cstr(method) {
            Ok(Some(m)) if !m.trim().is_empty() => m.trim(),
            Ok(_) => return err_envelope("INVALID_METHOD", "method name is null or empty"),
            Err(code) => return err_envelope(code, "method name is not valid UTF-8"),
        };
        let params_value = match read_optional_cstr(params_json) {
            Ok(None) => json!({}),
            Ok(Some(raw)) if raw.trim().is_empty() => json!({}),
            Ok(Some(raw)) => match serde_json::from_str::<Value>(raw) {
                Ok(v) => v,
                Err(e) => {
                    return err_envelope("INVALID_PARAMS", format!("invalid params JSON: {e}"));
                }
            },
            Err(code) => return err_envelope(code, "params JSON is not valid UTF-8"),
        };
        dispatch_method(&*handle, method_str, params_value)
    }))
    .unwrap_or_else(|_| err_envelope("PANIC", "unexpected panic inside FFI boundary"));

    string_to_c_heap(response)
}

/// Free a string previously returned by [`ogm_call_json`].
///
/// # Safety
/// `ptr` must be null or a pointer previously returned by `ogm_call_json` that has
/// not yet been freed. Do not pass the pointer returned by `ogm_version`.
#[no_mangle]
pub unsafe extern "C" fn ogm_string_free(ptr: *mut c_char) {
    if ptr.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        drop(CString::from_raw(ptr));
    }));
}

/// Return the static NUL-terminated crate version string.
#[no_mangle]
pub extern "C" fn ogm_version() -> *const c_char {
    VERSION_CSTR.as_ptr()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicI32, Ordering};

    fn call_and_parse(handle: *mut OgmHandle, method: &str, params: &str) -> Value {
        let c_method = CString::new(method).expect("method CString");
        let c_params = CString::new(params).expect("params CString");
        let raw_ptr = unsafe { ogm_call_json(handle, c_method.as_ptr(), c_params.as_ptr()) };
        assert!(!raw_ptr.is_null(), "ogm_call_json must return non-null");
        let text = unsafe { CStr::from_ptr(raw_ptr) }
            .to_str()
            .expect("valid UTF-8 envelope")
            .to_owned();
        unsafe { ogm_string_free(raw_ptr) };
        serde_json::from_str(&text).expect("valid JSON envelope")
    }

    #[test]
    fn test_version_static_string() {
        let ptr = ogm_version();
        assert!(!ptr.is_null());
        let ver = unsafe { CStr::from_ptr(ptr) }.to_str().expect("UTF-8");
        assert_eq!(ver, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn test_null_guards_and_invalid_init() {
        unsafe {
            ogm_free(ptr::null_mut());
            ogm_string_free(ptr::null_mut());
            ogm_set_callbacks(ptr::null_mut(), ptr::null());
        }

        let bad_json = CString::new("{not-json").unwrap();
        assert!(unsafe { ogm_init(bad_json.as_ptr()) }.is_null());

        let non_object = CString::new("[1,2,3]").unwrap();
        assert!(unsafe { ogm_init(non_object.as_ptr()) }.is_null());

        let raw = unsafe { ogm_call_json(ptr::null_mut(), ptr::null(), ptr::null()) };
        let val: Value = serde_json::from_str(
            unsafe { CStr::from_ptr(raw) }.to_str().unwrap(),
        )
        .unwrap();
        unsafe { ogm_string_free(raw) };
        assert_eq!(val["ok"], false);
        assert_eq!(val["error"]["code"], "NULL_HANDLE");
    }

    #[test]
    fn test_invalid_utf8_and_unknown_method() {
        let handle = unsafe { ogm_init(ptr::null()) };
        assert!(!handle.is_null());

        let invalid_utf8: [u8; 2] = [0xFF, 0x00];
        let raw = unsafe { ogm_call_json(handle, invalid_utf8.as_ptr().cast(), ptr::null()) };
        let val: Value = serde_json::from_str(
            unsafe { CStr::from_ptr(raw) }.to_str().unwrap(),
        )
        .unwrap();
        unsafe { ogm_string_free(raw) };
        assert_eq!(val["ok"], false);
        assert_eq!(val["error"]["code"], "INVALID_UTF8");

        let unknown = call_and_parse(handle, "does.not.exist", "{}");
        assert_eq!(unknown["ok"], false);
        assert_eq!(unknown["error"]["code"], "METHOD_NOT_FOUND");

        let bad_params = call_and_parse(handle, "ping", "{broken");
        assert_eq!(bad_params["ok"], false);
        assert_eq!(bad_params["error"]["code"], "INVALID_PARAMS");

        unsafe { ogm_free(handle) };
    }

    #[test]
    fn test_version_ping_capabilities_and_steam_status() {
        let cfg = CString::new(
            r#"{"game_root":"/sdcard/srceng","default_branch":"dev","ipc_endpoint":"http://127.0.0.1:41234"}"#,
        )
        .unwrap();
        let handle = unsafe { ogm_init(cfg.as_ptr()) };
        assert!(!handle.is_null());

        let ver = call_and_parse(handle, "version", "");
        assert_eq!(ver["ok"], true);
        assert_eq!(ver["data"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(ver["data"]["abi_version"], ABI_VERSION);

        let ping = call_and_parse(handle, "ping", r#"{"echo":"hello"}"#);
        assert_eq!(ping["ok"], true);
        assert_eq!(ping["data"]["pong"], true);
        assert_eq!(ping["data"]["echo"], "hello");

        let caps = call_and_parse(handle, "capabilities.get", "{}");
        assert_eq!(caps["ok"], true);
        assert_eq!(caps["data"]["gma_conflict_model"], "per_path");
        assert_eq!(caps["data"]["steam_login_gate"], true);
        assert_eq!(caps["data"]["steam_ipc_loopback_only"], true);
        assert_eq!(caps["data"]["vac_supported"], false);
        assert_eq!(caps["data"]["min_android_sdk"], 24);
        assert_eq!(caps["data"]["preferences_file"], "mod");

        let status = call_and_parse(handle, "steam.status", "{}");
        assert_eq!(status["ok"], true);
        assert_eq!(status["data"]["logged_in"], false);
        assert_eq!(status["data"]["state"], "login_required");
        assert_eq!(status["data"]["login_required"], true);
        assert_eq!(status["data"]["vac_supported"], false);
        assert_eq!(status["data"]["ipc_bind_policy"], "loopback_only");
        assert_eq!(status["data"]["ipc_endpoint"], "http://127.0.0.1:41234");
        assert!(status["data"]["account"].is_null());

        unsafe { ogm_free(handle) };
    }

    #[test]
    fn test_steam_status_rejects_non_loopback_ipc_endpoint() {
        let cfg = CString::new(r#"{"ipc_endpoint":"http://0.0.0.0:9999"}"#).unwrap();
        let handle = unsafe { ogm_init(cfg.as_ptr()) };
        assert!(!handle.is_null());

        let status = call_and_parse(handle, "steam.status", "{}");
        assert_eq!(status["ok"], true);
        assert!(status["data"]["ipc_endpoint"].is_null());

        unsafe { ogm_free(handle) };
    }

    #[test]
    fn test_game_build_launch_args_roundtrip() {
        let handle = unsafe { ogm_init(ptr::null()) };
        assert!(!handle.is_null());

        let params = json!({
            "game_dir": "garrysmod",
            "windowed": true,
            "noborder": true,
            "width": 1280,
            "height": 720,
            "novid": true,
            "no_background_level": true,
            "console": true,
            "language": "schinese",
            "mat_picmip": -1,
            "map": "gm_construct",
            "extra_args": ["-dxlevel", "95"]
        })
        .to_string();

        let res = call_and_parse(handle, "game.build_launch_args", &params);
        assert_eq!(res["ok"], true);
        let args: Vec<String> = res["data"]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert!(args.windows(2).any(|w| w == ["-game", "garrysmod"]));
        assert!(args.windows(2).any(|w| w == ["-branch", "dev"]));
        assert!(args.contains(&"-windowed".to_string()));
        assert!(args.contains(&"-nobackgroundlevel".to_string()));
        assert!(args.windows(2).any(|w| w == ["-w", "1280"]));
        assert!(args.windows(2).any(|w| w == ["-h", "720"]));
        assert!(args.windows(2).any(|w| w == ["-language", "schinese"]));
        assert!(args.windows(2).any(|w| w == ["+mat_picmip", "-1"]));
        assert!(args.windows(2).any(|w| w == ["+map", "gm_construct"]));
        assert!(args.windows(2).any(|w| w == ["-dxlevel", "95"]));

        // Explicit empty branch omits -branch
        let no_branch = call_and_parse(handle, "game.build_launch_args", r#"{"branch":""}"#);
        let no_branch_args = no_branch["data"]["args"].as_array().unwrap();
        assert!(!no_branch_args.iter().any(|v| v == "-branch"));

        unsafe { ogm_free(handle) };
    }

    #[test]
    fn test_workshop_parse_input_roundtrip() {
        let handle = unsafe { ogm_init(ptr::null()) };
        assert!(!handle.is_null());

        let input = [
            "104486597",
            "https://steamcommunity.com/sharedfiles/filedetails/?id=104486597&searchtext=wire",
            "https://steamcommunity.com/workshop/filedetails/?id=160250458",
            "2841234567,not-an-id;999999",
        ]
        .join("\n");

        let params = json!({ "input": input }).to_string();
        let res = call_and_parse(handle, "workshop.parse_input", &params);
        assert_eq!(res["ok"], true);
        assert_eq!(res["data"]["count"], 4);
        assert_eq!(
            res["data"]["ids"],
            json!([104486597u64, 160250458u64, 2841234567u64, 999999u64])
        );
        assert_eq!(res["data"]["invalid_tokens"], json!(["not-an-id"]));

        let missing = call_and_parse(handle, "workshop.parse_input", "{}");
        assert_eq!(missing["ok"], false);
        assert_eq!(missing["error"]["code"], "INVALID_PARAMS");

        unsafe { ogm_free(handle) };
    }

    struct MockHost {
        browser_calls: AtomicI32,
        log_calls: AtomicI32,
        trash_calls: AtomicI32,
        secret: Mutex<Option<Vec<u8>>>,
    }

    extern "C" fn mock_open_browser(ud: *mut c_void, url: *const c_char) -> i32 {
        let host = unsafe { &*(ud as *const MockHost) };
        let url_str = unsafe { CStr::from_ptr(url) }.to_str().unwrap();
        assert!(url_str.starts_with("https://"));
        host.browser_calls.fetch_add(1, Ordering::SeqCst);
        0
    }

    extern "C" fn mock_store_secret(
        ud: *mut c_void,
        _key: *const c_char,
        data: *const u8,
        len: usize,
    ) -> i32 {
        let host = unsafe { &*(ud as *const MockHost) };
        let bytes = unsafe { slice::from_raw_parts(data, len) }.to_vec();
        *host.secret.lock().unwrap() = Some(bytes);
        0
    }

    extern "C" fn mock_load_secret(
        ud: *mut c_void,
        _key: *const c_char,
        out_data: *mut *mut u8,
        out_len: *mut usize,
    ) -> i32 {
        let host = unsafe { &*(ud as *const MockHost) };
        let Some(bytes) = host.secret.lock().unwrap().clone() else {
            return 1;
        };
        let mut boxed = bytes.into_boxed_slice();
        unsafe {
            *out_len = boxed.len();
            *out_data = boxed.as_mut_ptr();
        }
        std::mem::forget(boxed);
        0
    }

    extern "C" fn mock_free_secret(_ud: *mut c_void, data: *mut u8, len: usize) {
        if !data.is_null() {
            unsafe {
                drop(Box::from_raw(slice::from_raw_parts_mut(data, len)));
            }
        }
    }

    extern "C" fn mock_delete_secret(ud: *mut c_void, _key: *const c_char) -> i32 {
        let host = unsafe { &*(ud as *const MockHost) };
        *host.secret.lock().unwrap() = None;
        0
    }

    extern "C" fn mock_move_to_trash(ud: *mut c_void, _path: *const c_char) -> i32 {
        let host = unsafe { &*(ud as *const MockHost) };
        host.trash_calls.fetch_add(1, Ordering::SeqCst);
        0
    }

    extern "C" fn mock_log(
        ud: *mut c_void,
        _level: i32,
        _tag: *const c_char,
        _message: *const c_char,
    ) {
        let host = unsafe { &*(ud as *const MockHost) };
        host.log_calls.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn test_platform_callbacks_lifecycle() {
        let host = Box::new(MockHost {
            browser_calls: AtomicI32::new(0),
            log_calls: AtomicI32::new(0),
            trash_calls: AtomicI32::new(0),
            secret: Mutex::new(None),
        });
        let cb = OgmPlatformCallbacks {
            user_data: (&*host as *const MockHost) as *mut c_void,
            open_browser: Some(mock_open_browser),
            store_secret: Some(mock_store_secret),
            load_secret: Some(mock_load_secret),
            free_secret_buffer: Some(mock_free_secret),
            delete_secret: Some(mock_delete_secret),
            move_to_trash: Some(mock_move_to_trash),
            log_callback: Some(mock_log),
        };

        let handle = unsafe { ogm_init_with_callbacks(ptr::null(), &cb) };
        assert!(!handle.is_null());

        let caps = call_and_parse(handle, "capabilities.get", "{}");
        assert_eq!(caps["data"]["platform_callbacks"]["open_browser"], true);
        assert_eq!(caps["data"]["platform_callbacks"]["store_secret"], true);
        assert_eq!(caps["data"]["platform_callbacks"]["load_secret"], true);
        assert_eq!(caps["data"]["platform_callbacks"]["delete_secret"], true);
        assert_eq!(caps["data"]["platform_callbacks"]["move_to_trash"], true);
        assert_eq!(caps["data"]["platform_callbacks"]["log_callback"], true);

        let _ = call_and_parse(handle, "steam.status", "{}");
        assert!(host.log_calls.load(Ordering::SeqCst) >= 2);

        cb.invoke_open_browser("https://steamcommunity.com/").unwrap();
        assert_eq!(host.browser_calls.load(Ordering::SeqCst), 1);

        cb.invoke_store_secret("refresh_token", b"opaque-token-bytes").unwrap();
        assert_eq!(
            cb.invoke_load_secret("refresh_token").unwrap(),
            Some(b"opaque-token-bytes".to_vec())
        );
        cb.invoke_delete_secret("refresh_token").unwrap();
        assert_eq!(cb.invoke_load_secret("refresh_token").unwrap(), None);

        cb.invoke_move_to_trash("/sdcard/srceng/garrysmod/addons/test").unwrap();
        assert_eq!(host.trash_calls.load(Ordering::SeqCst), 1);

        unsafe {
            ogm_set_callbacks(handle, ptr::null());
        }
        let caps_cleared = call_and_parse(handle, "capabilities.get", "{}");
        assert_eq!(caps_cleared["data"]["platform_callbacks"]["open_browser"], false);
        assert_eq!(caps_cleared["data"]["platform_callbacks"]["log_callback"], false);

        unsafe { ogm_free(handle) };
    }
}
