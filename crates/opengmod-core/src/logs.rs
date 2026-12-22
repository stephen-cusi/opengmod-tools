//! Log enumeration, incremental UTF-8-lossy tailing, Lua error grouping,
//! DXVK summary extraction, and crash dump scanning.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{file_modified_unix_secs, CoreError, CoreResult};

/// Category of game or wrapper log file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogSourceKind {
    Engine,
    Chromium,
    Dxvk,
    LuaErrorsServer,
    ServerLog,
}

/// Discovered log file entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogFileEntry {
    pub kind: LogSourceKind,
    pub name: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub modified_unix_secs: Option<u64>,
}

/// Incremental log chunk returned by `read_log_tail`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogChunk {
    pub path: PathBuf,
    pub content: String,
    pub offset: u64,
    pub file_size: u64,
    pub truncated: bool,
}

/// Grouped Lua error entry with occurrence count and addon hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LuaErrorGroup {
    pub signature: String,
    pub message: String,
    pub location: Option<String>,
    pub addon_hint: Option<String>,
    pub stack_trace: Vec<String>,
    pub count: usize,
    pub last_seen_line: usize,
}

/// Key metadata extracted from DXVK logs (`hl2_launcher_d3d9.log`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DxvkSummary {
    pub version: Option<String>,
    pub arch: Option<String>,
    pub gpu: Option<String>,
    pub driver: Option<String>,
    pub api: Option<String>,
    pub warnings: Vec<String>,
}

/// Discovered crash dump file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashDumpEntry {
    pub name: String,
    pub path: PathBuf,
    pub source: String,
    pub size_bytes: u64,
    pub modified_unix_secs: Option<u64>,
}

/// Loaded module entry parsed from a Windows Minidump `ModuleListStream`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MinidumpModule {
    pub name: String,
    pub base_addr: u64,
    pub size: u64,
}

/// Exception record parsed from a Windows Minidump `ExceptionStream`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MinidumpException {
    pub thread_id: u32,
    pub code: u32,
    pub code_name: String,
    pub address: u64,
    pub fault_module: Option<String>,
    pub fault_offset: Option<u64>,
}

/// Structured analysis report for a Windows Minidump (`.mdmp`/`.dmp`) file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MinidumpReport {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub arch: String,
    pub timestamp_epoch: u64,
    pub stream_count: u32,
    pub os_version: Option<String>,
    pub exception: Option<MinidumpException>,
    pub module_count: usize,
    pub modules: Vec<MinidumpModule>,
}

fn push_if_exists(out: &mut Vec<LogFileEntry>, kind: LogSourceKind, path: PathBuf) {
    let Ok(meta) = fs::metadata(&path) else {
        return;
    };
    if !meta.is_file() {
        return;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    out.push(LogFileEntry {
        kind,
        name,
        path,
        size_bytes: meta.len(),
        modified_unix_secs: file_modified_unix_secs(&meta),
    });
}

/// Lists known log files under the game installation root.
pub fn list_log_files(root: &Path) -> Vec<LogFileEntry> {
    let mut out = Vec::new();
    push_if_exists(&mut out, LogSourceKind::Engine, root.join("engine.log"));
    push_if_exists(&mut out, LogSourceKind::Chromium, root.join("chromium.log"));
    push_if_exists(
        &mut out,
        LogSourceKind::Dxvk,
        root.join("hl2_launcher_d3d9.log"),
    );
    push_if_exists(
        &mut out,
        LogSourceKind::LuaErrorsServer,
        root.join("garrysmod").join("lua_errors_server.txt"),
    );

    let mut server_logs = Vec::new();
    if let Ok(rd) = fs::read_dir(root.join("garrysmod").join("logs")) {
        for entry in rd.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("L-") && name.to_ascii_lowercase().ends_with(".log") {
                push_if_exists(&mut server_logs, LogSourceKind::ServerLog, path);
            }
        }
    }
    server_logs.sort_by(|a, b| {
        b.modified_unix_secs
            .cmp(&a.modified_unix_secs)
            .then_with(|| b.name.cmp(&a.name))
    });
    out.extend(server_logs);
    out
}

/// Reads a UTF-8-lossy chunk from `path`, supporting incremental polling via `offset`.
///
/// - When `offset` is `None`, reads up to `max_bytes` from the end of the file.
/// - When `offset` is `Some(prev)` and `prev <= file_size`, reads new bytes starting
///   at `prev` (capped at `max_bytes`).
/// - When `offset` is `Some(prev)` and `prev > file_size` (rotated/truncated file),
///   falls back to reading the tail.
pub fn read_log_tail(path: &Path, max_bytes: u64, offset: Option<u64>) -> CoreResult<LogChunk> {
    if !path.exists() {
        return Err(CoreError::NotFound(path.to_path_buf()));
    }
    let mut file = File::open(path).map_err(|e| CoreError::io(path, e))?;
    let file_size = file.metadata().map_err(|e| CoreError::io(path, e))?.len();

    let (start, truncated) = match offset {
        Some(prev) if prev == file_size => {
            return Ok(LogChunk {
                path: path.to_path_buf(),
                content: String::new(),
                offset: file_size,
                file_size,
                truncated: false,
            });
        }
        Some(prev) if prev < file_size => {
            let remaining = file_size - prev;
            if max_bytes > 0 && remaining > max_bytes {
                (file_size - max_bytes, true)
            } else {
                (prev, false)
            }
        }
        _ => {
            if max_bytes > 0 && file_size > max_bytes {
                (file_size - max_bytes, true)
            } else {
                (0, false)
            }
        }
    };

    file.seek(SeekFrom::Start(start))
        .map_err(|e| CoreError::io(path, e))?;
    let to_read = (file_size - start) as usize;
    let mut buf = vec![0u8; to_read];
    file.read_exact(&mut buf)
        .map_err(|e| CoreError::io(path, e))?;

    Ok(LogChunk {
        path: path.to_path_buf(),
        content: String::from_utf8_lossy(&buf).into_owned(),
        offset: file_size,
        file_size,
        truncated,
    })
}

fn extract_addon_hint(text: &str) -> Option<String> {
    let norm = text.replace('\\', "/");
    if let Some(idx) = norm.find("addons/") {
        let rest = &norm[idx + "addons/".len()..];
        let name = rest.split('/').next().unwrap_or("").trim();
        if !name.is_empty() {
            return Some(name.to_string());
        }
    }
    if let Some(idx) = norm.find("gamemodes/") {
        let rest = &norm[idx + "gamemodes/".len()..];
        let name = rest.split('/').next().unwrap_or("").trim();
        if !name.is_empty() {
            return Some(format!("gamemode:{name}"));
        }
    }
    None
}

fn split_location_and_message(body: &str) -> (Option<String>, String) {
    // Typical GMod format: `addons/foo/lua/bar.lua:42: attempt to index nil`
    // or `[ERROR] lua/includes/init.lua:12: ...`
    let trimmed = body.trim();
    let bytes = trimmed.as_bytes();
    if let Some(lua_idx) = trimmed.find(".lua:") {
        let after_lua = lua_idx + ".lua:".len();
        let mut digit_end = after_lua;
        while digit_end < bytes.len() && bytes[digit_end].is_ascii_digit() {
            digit_end += 1;
        }
        if digit_end > after_lua && digit_end < bytes.len() && bytes[digit_end] == b':' {
            let location = trimmed[..digit_end].trim().to_string();
            let message = trimmed[digit_end + 1..].trim().to_string();
            return (Some(location), message);
        }
    }
    (None, trimmed.to_string())
}

/// Parses and groups Garry's Mod `[ERROR]` blocks and their stack traces.
pub fn parse_lua_errors(content: &str) -> Vec<LuaErrorGroup> {
    let lines: Vec<&str> = content.lines().collect();
    let mut groups: HashMap<String, LuaErrorGroup> = HashMap::new();
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        let err_body = if let Some(rest) = trimmed.strip_prefix("[ERROR]") {
            Some(rest.trim())
        } else {
            None
        };

        let Some(body) = err_body else {
            i += 1;
            continue;
        };

        let start_line_no = i + 1;
        let (location, message) = split_location_and_message(body);
        let mut stack_trace = Vec::new();
        i += 1;

        while i < lines.len() {
            let next = lines[i];
            let nt = next.trim_start();
            if nt.starts_with("[ERROR]") {
                break;
            }
            let is_stack_line = (next.starts_with(' ') || next.starts_with('\t')) && !nt.is_empty();
            if is_stack_line {
                stack_trace.push(nt.to_string());
                i += 1;
            } else {
                break;
            }
        }

        let addon_hint = location
            .as_deref()
            .and_then(extract_addon_hint)
            .or_else(|| stack_trace.iter().find_map(|s| extract_addon_hint(s)));

        let signature = match &location {
            Some(loc) => format!("{loc}|{message}"),
            None => message.clone(),
        };

        let entry = groups.entry(signature.clone()).or_insert_with(|| LuaErrorGroup {
            signature,
            message,
            location,
            addon_hint,
            stack_trace,
            count: 0,
            last_seen_line: start_line_no,
        });
        entry.count += 1;
        entry.last_seen_line = start_line_no;
    }

    let mut result: Vec<LuaErrorGroup> = groups.into_values().collect();
    result.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| b.last_seen_line.cmp(&a.last_seen_line))
    });
    result
}

/// Extracts DXVK version, target arch, GPU adapter, driver, API, and warnings.
pub fn parse_dxvk_summary(content: &str) -> DxvkSummary {
    let mut summary = DxvkSummary::default();
    let mut found_device_driver_fallback: Option<String> = None;

    for raw in content.lines() {
        let line = raw.trim();
        let lower = line.to_ascii_lowercase();

        if lower.starts_with("warn:") || lower.starts_with("err:") {
            if summary.warnings.len() < 100 {
                summary.warnings.push(line.to_string());
            }
            continue;
        }

        let body = line
            .strip_prefix("info:")
            .map(str::trim)
            .unwrap_or(line);
        let body_lower = body.to_ascii_lowercase();

        let kv_owned = body
            .split_once(':')
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim()));
        let kv = kv_owned.as_ref().map(|(k, v)| (k.as_str(), *v));

        if summary.version.is_none() {
            if let Some(("dxvk", ver)) = kv {
                if !ver.is_empty() {
                    summary.version = Some(ver.to_string());
                }
            }
        }

        if summary.api.is_none() {
            if body_lower.contains("d3d9") {
                summary.api = Some("D3D9".to_string());
            } else if body_lower.contains("d3d11") {
                summary.api = Some("D3D11".to_string());
            }
        }

        if summary.arch.is_none() {
            if body_lower.contains("arm64") || body_lower.contains("aarch64") {
                summary.arch = Some("ARM64".to_string());
            } else if body_lower.contains("x86_64")
                || body_lower.contains("amd64")
                || body_lower.contains("x64")
            {
                summary.arch = Some("x64".to_string());
            } else if body_lower.contains("win32") || body_lower.contains("x86") {
                summary.arch = Some("x86".to_string());
            }
        }

        if summary.gpu.is_none() {
            if let Some((k, val)) = kv {
                if !val.is_empty() {
                    match k {
                        "device name" | "adapter" | "gpu" => {
                            summary.gpu = Some(val.trim_end_matches(':').trim().to_string());
                        }
                        "found device" => {
                            if let Some((name, rest)) = val.rsplit_once(" (") {
                                if let Some(drv) = rest.strip_suffix(')') {
                                    let gpu_name = name.trim();
                                    if !gpu_name.is_empty() {
                                        summary.gpu = Some(gpu_name.to_string());
                                    }
                                    let drv_name = drv.trim();
                                    if !drv_name.is_empty()
                                        && found_device_driver_fallback.is_none()
                                    {
                                        found_device_driver_fallback = Some(drv_name.to_string());
                                    }
                                } else {
                                    summary.gpu = Some(val.trim().to_string());
                                }
                            } else {
                                summary.gpu = Some(val.trim().to_string());
                            }
                        }
                        _ => {}
                    }
                }
            }
            if summary.gpu.is_none() && is_vendor_adapter_line(&body_lower) {
                let candidate = body.trim_end_matches(':').trim();
                if !candidate.is_empty() {
                    summary.gpu = Some(candidate.to_string());
                }
            }
        }

        if summary.driver.is_none() {
            if let Some((k, val)) = kv {
                if (k == "driver version" || k == "driver") && !val.is_empty() {
                    summary.driver = Some(val.to_string());
                }
            }
        }
    }

    if summary.driver.is_none() {
        summary.driver = found_device_driver_fallback;
    }

    summary
}

fn is_vendor_adapter_line(body_lower: &str) -> bool {
    const VENDORS: &[&str] = &["amd", "nvidia", "intel", "qualcomm", "adreno", "apple"];
    VENDORS.iter().any(|v| {
        body_lower.strip_prefix(v).is_some_and(|rest| {
            rest.starts_with(' ') || rest.starts_with('(')
        })
    })
}

fn collect_dumps_in_dir(
    dir: &Path,
    source: &str,
    prefix_filter: Option<&str>,
    extensions: &[&str],
    out: &mut Vec<CrashDumpEntry>,
) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for item in rd.flatten() {
        let path = item.path();
        if !path.is_file() {
            continue;
        }
        let name = item.file_name().to_string_lossy().into_owned();
        if let Some(prefix) = prefix_filter {
            if !name.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase()) {
                continue;
            }
        }
        let ext_ok = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| extensions.iter().any(|want| e.eq_ignore_ascii_case(want)));
        if !ext_ok {
            continue;
        }
        let Ok(meta) = item.metadata() else {
            continue;
        };
        out.push(CrashDumpEntry {
            name,
            path,
            source: source.to_string(),
            size_bytes: meta.len(),
            modified_unix_secs: file_modified_unix_secs(&meta),
        });
    }
}

/// Scans `%TEMP%/hl2sb_crash_*.mdmp`, `<root>/dumps/`, and `<root>/dumps_wer/`.
pub fn scan_crash_dumps(root: &Path, temp_dir: Option<&Path>) -> Vec<CrashDumpEntry> {
    let mut dumps = Vec::new();
    if let Some(tmp) = temp_dir {
        collect_dumps_in_dir(tmp, "temp", Some("hl2sb_crash_"), &["mdmp", "dmp"], &mut dumps);
    }
    collect_dumps_in_dir(&root.join("dumps"), "dumps", None, &["mdmp", "dmp"], &mut dumps);
    collect_dumps_in_dir(
        &root.join("dumps_wer"),
        "dumps_wer",
        None,
        &["mdmp", "dmp"],
        &mut dumps,
    );
    dumps.sort_by(|a, b| {
        b.modified_unix_secs
            .cmp(&a.modified_unix_secs)
            .then_with(|| b.name.cmp(&a.name))
    });
    dumps
}

const MINIDUMP_SIGNATURE: &[u8; 4] = b"MDMP";
const STREAM_MODULE_LIST: u32 = 4;
const STREAM_EXCEPTION: u32 = 6;
const STREAM_SYSTEM_INFO: u32 = 7;
const MAX_MINIDUMP_STREAMS: u32 = 512;
const MAX_MINIDUMP_MODULES: u32 = 4096;
const MAX_MINIDUMP_STRING_BYTES: u32 = 65_536;

fn read_u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    let slice = bytes.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64_le(bytes: &[u8], off: usize) -> Option<u64> {
    let slice = bytes.get(off..off.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn read_range_from_reader<R: Read + Seek>(
    reader: &mut R,
    file_size: u64,
    offset: u64,
    len: usize,
) -> Option<Vec<u8>> {
    let end = offset.checked_add(len as u64)?;
    if end > file_size {
        return None;
    }
    reader.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn decode_utf16le_lossy(bytes: &[u8]) -> String {
    let even_len = bytes.len() & !1;
    let units: Vec<u16> = bytes[..even_len]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
        .trim_end_matches('\0')
        .to_string()
}

fn exception_code_name(code: u32) -> String {
    match code {
        0xC0000005 => "EXCEPTION_ACCESS_VIOLATION".to_string(),
        0xC0000006 => "EXCEPTION_IN_PAGE_ERROR".to_string(),
        0xC000001D => "EXCEPTION_ILLEGAL_INSTRUCTION".to_string(),
        0xC0000025 => "EXCEPTION_NONCONTINUABLE_EXCEPTION".to_string(),
        0xC0000026 => "EXCEPTION_INVALID_DISPOSITION".to_string(),
        0xC000008C => "EXCEPTION_ARRAY_BOUNDS_EXCEEDED".to_string(),
        0xC000008D => "EXCEPTION_FLT_DENORMAL_OPERAND".to_string(),
        0xC000008E => "EXCEPTION_FLT_DIVIDE_BY_ZERO".to_string(),
        0xC0000090 => "EXCEPTION_FLT_INVALID_OPERATION".to_string(),
        0xC0000091 => "EXCEPTION_FLT_OVERFLOW".to_string(),
        0xC0000093 => "EXCEPTION_FLT_UNDERFLOW".to_string(),
        0xC0000094 => "EXCEPTION_INT_DIVIDE_BY_ZERO".to_string(),
        0xC0000095 => "EXCEPTION_INT_OVERFLOW".to_string(),
        0xC00000FD => "STACK_OVERFLOW".to_string(),
        0xC0000374 => "STATUS_HEAP_CORRUPTION".to_string(),
        0xC0000409 => "STATUS_STACK_BUFFER_OVERRUN".to_string(),
        0x80000003 => "BREAKPOINT".to_string(),
        0x80000004 => "SINGLE_STEP".to_string(),
        0xE06D7363 => "CPP_EXCEPTION".to_string(),
        0x40010006 => "DBG_PRINTEXCEPTION_C".to_string(),
        _ => format!("UNKNOWN_0x{code:08X}"),
    }
}

fn parse_minidump_from_reader<R: Read + Seek>(
    reader: &mut R,
    file_size: u64,
    path: PathBuf,
) -> CoreResult<MinidumpReport> {
    let header = read_range_from_reader(reader, file_size, 0, 32).ok_or_else(|| {
        CoreError::invalid_format("minidump", "file too small for 32-byte MDMP header")
    })?;

    if &header[0..4] != MINIDUMP_SIGNATURE {
        return Err(CoreError::invalid_format(
            "minidump",
            format!("invalid signature: {:?}", &header[0..4]),
        ));
    }

    let stream_count = read_u32_le(&header, 8).unwrap_or(0);
    let stream_dir_rva = read_u32_le(&header, 12).unwrap_or(0) as u64;
    let timestamp_epoch = read_u32_le(&header, 20).unwrap_or(0) as u64;

    let mut arch = "Unknown".to_string();
    let mut os_version: Option<String> = None;
    let mut raw_exception: Option<(u32, u32, u64)> = None;
    let mut modules: Vec<MinidumpModule> = Vec::new();
    let mut module_count: usize = 0;

    let dir_entries = stream_count.min(MAX_MINIDUMP_STREAMS) as usize;
    let dir_bytes_len = dir_entries.saturating_mul(12);
    if let Some(dir_buf) = read_range_from_reader(reader, file_size, stream_dir_rva, dir_bytes_len) {
        for idx in 0..dir_entries {
            let entry_off = idx * 12;
            let Some(stream_type) = read_u32_le(&dir_buf, entry_off) else {
                break;
            };
            let Some(data_size) = read_u32_le(&dir_buf, entry_off + 4) else {
                break;
            };
            let Some(rva) = read_u32_le(&dir_buf, entry_off + 8) else {
                break;
            };

            match stream_type {
                STREAM_SYSTEM_INFO => {
                    let read_len = (data_size as usize).min(24);
                    if read_len >= 2 {
                        if let Some(sys) =
                            read_range_from_reader(reader, file_size, rva as u64, read_len)
                        {
                            if let Some(proc_arch) = read_u16_le(&sys, 0) {
                                arch = match proc_arch {
                                    0 => "X86".to_string(),
                                    5 => "ARM".to_string(),
                                    9 => "AMD64".to_string(),
                                    12 => "ARM64".to_string(),
                                    other => format!("Unknown({other})"),
                                };
                            }
                            if read_len >= 24 {
                                let major = read_u32_le(&sys, 8).unwrap_or(0);
                                let minor = read_u32_le(&sys, 12).unwrap_or(0);
                                let build = read_u32_le(&sys, 16).unwrap_or(0);
                                let platform_id = read_u32_le(&sys, 20).unwrap_or(0);
                                if major > 0 || build > 0 {
                                    os_version = Some(if platform_id == 2 {
                                        format!("Windows {major}.{minor} (build {build})")
                                    } else {
                                        format!("{major}.{minor} (build {build})")
                                    });
                                }
                            }
                        }
                    }
                }
                STREAM_EXCEPTION => {
                    if data_size >= 32 {
                        if let Some(exc) =
                            read_range_from_reader(reader, file_size, rva as u64, 32)
                        {
                            let thread_id = read_u32_le(&exc, 0).unwrap_or(0);
                            let code = read_u32_le(&exc, 8).unwrap_or(0);
                            let address = read_u64_le(&exc, 24).unwrap_or(0);
                            raw_exception = Some((thread_id, code, address));
                        }
                    }
                }
                STREAM_MODULE_LIST => {
                    if data_size >= 4 {
                        if let Some(count_buf) =
                            read_range_from_reader(reader, file_size, rva as u64, 4)
                        {
                            let count = read_u32_le(&count_buf, 0).unwrap_or(0);
                            module_count = count as usize;
                            let safe_count = count.min(MAX_MINIDUMP_MODULES) as usize;
                            let table_len = safe_count.saturating_mul(108);
                            let max_avail = (data_size - 4) as usize;
                            let clamped_len = table_len.min(max_avail);
                            let actual_entries = clamped_len / 108;

                            if actual_entries > 0 {
                                if let Some(table) = read_range_from_reader(
                                    reader,
                                    file_size,
                                    (rva as u64).saturating_add(4),
                                    actual_entries * 108,
                                ) {
                                    for m in 0..actual_entries {
                                        let m_off = m * 108;
                                        let base_addr = read_u64_le(&table, m_off).unwrap_or(0);
                                        let size = read_u32_le(&table, m_off + 8).unwrap_or(0) as u64;
                                        let name_rva = read_u32_le(&table, m_off + 20).unwrap_or(0);

                                        let mut name = String::new();
                                        if name_rva > 0 {
                                            if let Some(len_buf) = read_range_from_reader(
                                                reader,
                                                file_size,
                                                name_rva as u64,
                                                4,
                                            ) {
                                                let str_len = read_u32_le(&len_buf, 0)
                                                    .unwrap_or(0)
                                                    .min(MAX_MINIDUMP_STRING_BYTES);
                                                if str_len > 0 {
                                                    if let Some(str_buf) = read_range_from_reader(
                                                        reader,
                                                        file_size,
                                                        (name_rva as u64).saturating_add(4),
                                                        str_len as usize,
                                                    ) {
                                                        name = decode_utf16le_lossy(&str_buf);
                                                    }
                                                }
                                            }
                                        }

                                        modules.push(MinidumpModule {
                                            name,
                                            base_addr,
                                            size,
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let exception = raw_exception.map(|(thread_id, code, address)| {
        let mut fault_module = None;
        let mut fault_offset = None;
        for m in &modules {
            let end = m.base_addr.saturating_add(m.size);
            if m.size > 0 && address >= m.base_addr && address < end {
                fault_module = Some(m.name.clone());
                fault_offset = Some(address - m.base_addr);
                break;
            }
        }
        MinidumpException {
            thread_id,
            code,
            code_name: exception_code_name(code),
            address,
            fault_module,
            fault_offset,
        }
    });

    Ok(MinidumpReport {
        path,
        size_bytes: file_size,
        arch,
        timestamp_epoch,
        stream_count,
        os_version,
        exception,
        module_count,
        modules,
    })
}

/// Parses a Windows Minidump (`.mdmp`/`.dmp`) from an in-memory byte slice.
pub fn parse_minidump_bytes(bytes: &[u8], path: PathBuf) -> CoreResult<MinidumpReport> {
    let mut cursor = std::io::Cursor::new(bytes);
    parse_minidump_from_reader(&mut cursor, bytes.len() as u64, path)
}

/// Pure Rust Windows Minidump analyzer requiring no external tools or Python scripts.
///
/// Parses the `MDMP` header, `SystemInfoStream` (7), `ExceptionStream` (6),
/// and `ModuleListStream` (4) safely with strict bounds checks.
pub fn analyze_minidump(path: &Path) -> CoreResult<MinidumpReport> {
    if !path.exists() {
        return Err(CoreError::NotFound(path.to_path_buf()));
    }
    let mut file = File::open(path).map_err(|e| CoreError::io(path, e))?;
    let file_size = file.metadata().map_err(|e| CoreError::io(path, e))?.len();
    parse_minidump_from_reader(&mut file, file_size, path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn groups_lua_errors_and_extracts_addon_hint() {
        let log = r#"
[ERROR] addons/cool_hud/lua/autorun/cl_hud.lua:42: attempt to index global 'ply' (a nil value)
  1. unknown - addons/cool_hud/lua/autorun/cl_hud.lua:42
[ERROR] addons/cool_hud/lua/autorun/cl_hud.lua:42: attempt to index global 'ply' (a nil value)
  1. unknown - addons/cool_hud/lua/autorun/cl_hud.lua:42
[ERROR] lua/includes/init.lua:10: syntax error
  1. call - addons/helper_lib/lua/lib.lua:8
"#;
        let groups = parse_lua_errors(log);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].count, 2);
        assert_eq!(groups[0].addon_hint.as_deref(), Some("cool_hud"));
        assert_eq!(
            groups[0].location.as_deref(),
            Some("addons/cool_hud/lua/autorun/cl_hud.lua:42")
        );
        assert_eq!(groups[1].count, 1);
        assert_eq!(groups[1].addon_hint.as_deref(), Some("helper_lib"));
    }

    #[test]
    fn parses_dxvk_summary_fields() {
        let content = r#"
info:  Game: hl2_launcher.exe (ARM64)
info:  DXVK: v2.4.1
info:  Built-in extension providers:
info:  Qualcomm Adreno(TM) 750
info:    Driver: 512.762.0
info:  D3D9: VK_EXT_memory_budget supported
warn:  D3D9DeviceEx::SetRenderState: Unhandled state
"#;
        let s = parse_dxvk_summary(content);
        assert_eq!(s.version.as_deref(), Some("v2.4.1"));
        assert_eq!(s.arch.as_deref(), Some("ARM64"));
        assert_eq!(s.gpu.as_deref(), Some("Qualcomm Adreno(TM) 750"));
        assert_eq!(s.driver.as_deref(), Some("512.762.0"));
        assert_eq!(s.api.as_deref(), Some("D3D9"));
        assert_eq!(s.warnings.len(), 1);
    }

    #[test]
    fn parses_dxvk_v3_real_format() {
        let content = r#"
info:  DXVK: v3.2.1-11-ga2beff85
info:  Build: aarch64 msvc 19.44.35228
info:  Found device: Qualcomm(R) Adreno(TM) X1-85 GPU (Qualcomm Technologies Inc. Adreno Vulkan Driver 0.893.0)
info:  D3D9: VK_FORMAT_D16_UNORM_S8_UINT -> VK_FORMAT_D24_UNORM_S8_UINT
info:  Qualcomm(R) Adreno(TM) X1-85 GPU:
info:    Driver   : Qualcomm Technologies Inc. Adreno Vulkan Driver 0.893.0
"#;
        let s = parse_dxvk_summary(content);
        assert_eq!(s.version.as_deref(), Some("v3.2.1-11-ga2beff85"));
        assert_eq!(s.arch.as_deref(), Some("ARM64"));
        assert_eq!(s.gpu.as_deref(), Some("Qualcomm(R) Adreno(TM) X1-85 GPU"));
        assert_eq!(
            s.driver.as_deref(),
            Some("Qualcomm Technologies Inc. Adreno Vulkan Driver 0.893.0")
        );
        assert_eq!(s.api.as_deref(), Some("D3D9"));
    }

    #[test]
    fn parses_dxvk_v3_vendor_line_trailing_colon() {
        let content = r#"
info:  DXVK: v3.2.1
info:  Qualcomm(R) Adreno(TM) X1-85 GPU:
info:    Driver   : Adreno Vulkan Driver 0.893.0
"#;
        let s = parse_dxvk_summary(content);
        assert_eq!(s.gpu.as_deref(), Some("Qualcomm(R) Adreno(TM) X1-85 GPU"));
        assert_eq!(s.driver.as_deref(), Some("Adreno Vulkan Driver 0.893.0"));
    }

    #[test]
    fn incremental_log_tail_and_lossy_utf8() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("engine.log");
        fs::write(&path, b"hello \xff world\n").unwrap();

        let first = read_log_tail(&path, 1024, None).unwrap();
        assert!(first.content.contains("hello"));
        assert!(first.content.contains("world"));
        assert!(!first.truncated);

        // No new bytes
        let empty = read_log_tail(&path, 1024, Some(first.offset)).unwrap();
        assert!(empty.content.is_empty());

        // Append more data
        let mut content = fs::read(&path).unwrap();
        content.extend_from_slice(b"next line\n");
        fs::write(&path, &content).unwrap();

        let delta = read_log_tail(&path, 1024, Some(first.offset)).unwrap();
        assert_eq!(delta.content, "next line\n");
    }

    #[test]
    fn scans_crash_dumps_across_locations() {
        let dir = tempdir().unwrap();
        let tmp = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("dumps")).unwrap();
        fs::create_dir_all(dir.path().join("dumps_wer")).unwrap();

        fs::write(tmp.path().join("hl2sb_crash_001.mdmp"), b"123").unwrap();
        fs::write(tmp.path().join("unrelated.mdmp"), b"123").unwrap();
        fs::write(dir.path().join("dumps/engine.mdmp"), b"1234").unwrap();
        fs::write(dir.path().join("dumps_wer/wer.dmp"), b"12345").unwrap();

        let dumps = scan_crash_dumps(dir.path(), Some(tmp.path()));
        assert_eq!(dumps.len(), 3);
        assert!(dumps.iter().any(|d| d.source == "temp"));
        assert!(dumps.iter().any(|d| d.source == "dumps"));
        assert!(dumps.iter().any(|d| d.source == "dumps_wer"));
    }

    fn build_synthetic_minidump() -> Vec<u8> {
        let mut buf = Vec::new();
        // Header (32 bytes)
        buf.extend_from_slice(b"MDMP");
        buf.extend_from_slice(&0xA793u16.to_le_bytes()); // version
        buf.extend_from_slice(&0u16.to_le_bytes()); // impl version
        buf.extend_from_slice(&3u32.to_le_bytes()); // 3 streams
        buf.extend_from_slice(&32u32.to_le_bytes()); // stream dir RVA = 32
        buf.extend_from_slice(&0u32.to_le_bytes()); // checksum
        buf.extend_from_slice(&1766378807u32.to_le_bytes()); // timestamp
        buf.extend_from_slice(&0u64.to_le_bytes()); // flags

        // Stream directory (3 * 12 = 36 bytes -> ends at 68)
        let sys_rva = 68u32;
        let sys_size = 56u32;
        let exc_rva = sys_rva + sys_size;
        let exc_size = 168u32;
        let mod_rva = exc_rva + exc_size;
        let mod_size = 4u32 + 108u32;
        let str_rva = mod_rva + mod_size;

        // Dir 0: SystemInfo (7)
        buf.extend_from_slice(&STREAM_SYSTEM_INFO.to_le_bytes());
        buf.extend_from_slice(&sys_size.to_le_bytes());
        buf.extend_from_slice(&sys_rva.to_le_bytes());
        // Dir 1: Exception (6)
        buf.extend_from_slice(&STREAM_EXCEPTION.to_le_bytes());
        buf.extend_from_slice(&exc_size.to_le_bytes());
        buf.extend_from_slice(&exc_rva.to_le_bytes());
        // Dir 2: ModuleList (4)
        buf.extend_from_slice(&STREAM_MODULE_LIST.to_le_bytes());
        buf.extend_from_slice(&mod_size.to_le_bytes());
        buf.extend_from_slice(&mod_rva.to_le_bytes());

        // SystemInfoStream (56 bytes)
        assert_eq!(buf.len() as u32, sys_rva);
        let mut sys = vec![0u8; sys_size as usize];
        sys[0..2].copy_from_slice(&12u16.to_le_bytes()); // ARM64
        sys[8..12].copy_from_slice(&10u32.to_le_bytes()); // major
        sys[12..16].copy_from_slice(&0u32.to_le_bytes()); // minor
        sys[16..20].copy_from_slice(&26100u32.to_le_bytes()); // build
        sys[20..24].copy_from_slice(&2u32.to_le_bytes()); // VER_PLATFORM_WIN32_NT
        buf.extend_from_slice(&sys);

        // ExceptionStream (168 bytes)
        assert_eq!(buf.len() as u32, exc_rva);
        let mut exc = vec![0u8; exc_size as usize];
        exc[0..4].copy_from_slice(&4242u32.to_le_bytes()); // thread_id
        exc[8..12].copy_from_slice(&0xC0000409u32.to_le_bytes()); // STATUS_STACK_BUFFER_OVERRUN
        exc[24..32].copy_from_slice(&0x00007FF6_002C75BCu64.to_le_bytes()); // fault address
        buf.extend_from_slice(&exc);

        // ModuleListStream (4 + 108 bytes)
        assert_eq!(buf.len() as u32, mod_rva);
        buf.extend_from_slice(&1u32.to_le_bytes()); // 1 module
        let mut m = vec![0u8; 108];
        m[0..8].copy_from_slice(&0x00007FF6_00000000u64.to_le_bytes()); // base_addr
        m[8..12].copy_from_slice(&0x00500000u32.to_le_bytes()); // size
        m[20..24].copy_from_slice(&str_rva.to_le_bytes()); // name_rva
        buf.extend_from_slice(&m);

        // MINIDUMP_STRING (UTF-16LE)
        assert_eq!(buf.len() as u32, str_rva);
        let mod_name = "C:\\Games\\hl2_launcher.exe";
        let utf16: Vec<u8> = mod_name
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        buf.extend_from_slice(&(utf16.len() as u32).to_le_bytes());
        buf.extend_from_slice(&utf16);
        buf
    }

    #[test]
    fn analyzes_valid_synthetic_minidump() {
        let bytes = build_synthetic_minidump();
        let report = parse_minidump_bytes(&bytes, PathBuf::from("crash.mdmp")).unwrap();

        assert_eq!(report.arch, "ARM64");
        assert_eq!(report.timestamp_epoch, 1766378807);
        assert_eq!(report.stream_count, 3);
        assert_eq!(
            report.os_version.as_deref(),
            Some("Windows 10.0 (build 26100)")
        );
        assert_eq!(report.module_count, 1);
        assert_eq!(report.modules.len(), 1);
        assert_eq!(report.modules[0].name, "C:\\Games\\hl2_launcher.exe");
        assert_eq!(report.modules[0].base_addr, 0x00007FF6_00000000);
        assert_eq!(report.modules[0].size, 0x00500000);

        let exc = report.exception.unwrap();
        assert_eq!(exc.thread_id, 4242);
        assert_eq!(exc.code, 0xC0000409);
        assert_eq!(exc.code_name, "STATUS_STACK_BUFFER_OVERRUN");
        assert_eq!(exc.address, 0x00007FF6_002C75BC);
        assert_eq!(exc.fault_module.as_deref(), Some("C:\\Games\\hl2_launcher.exe"));
        assert_eq!(exc.fault_offset, Some(0x002C75BC));
    }

    #[test]
    fn handles_truncated_and_corrupt_minidump_safely() {
        assert!(parse_minidump_bytes(b"MDMP", PathBuf::from("tiny.mdmp")).is_err());
        assert!(parse_minidump_bytes(&vec![0u8; 64], PathBuf::from("bad.mdmp")).is_err());

        // Valid header pointing out-of-bounds should return gracefully without panicking.
        let mut oob = vec![0u8; 32];
        oob[0..4].copy_from_slice(b"MDMP");
        oob[8..12].copy_from_slice(&50u32.to_le_bytes());
        oob[12..16].copy_from_slice(&9999u32.to_le_bytes());
        let report = parse_minidump_bytes(&oob, PathBuf::from("oob.mdmp")).unwrap();
        assert_eq!(report.arch, "Unknown");
        assert!(report.exception.is_none());
        assert!(report.modules.is_empty());

        // Truncated module/exception payload should also not panic.
        let valid = build_synthetic_minidump();
        let partial = &valid[..150];
        let report = parse_minidump_bytes(partial, PathBuf::from("partial.mdmp")).unwrap();
        assert_eq!(report.arch, "ARM64");
        assert!(report.exception.is_none());
        assert!(report.modules.is_empty());
    }

    #[test]
    fn analyze_minidump_reads_from_disk() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("hl2sb_crash_test.mdmp");
        fs::write(&path, build_synthetic_minidump()).unwrap();

        let report = analyze_minidump(&path).unwrap();
        assert_eq!(report.arch, "ARM64");
        assert_eq!(
            report.exception.as_ref().map(|e| e.code_name.as_str()),
            Some("STATUS_STACK_BUFFER_OVERRUN")
        );
        assert!(matches!(
            analyze_minidump(&dir.path().join("missing.mdmp")),
            Err(CoreError::NotFound(_))
        ));
    }
}
