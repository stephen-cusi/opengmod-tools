//! Addon discovery, enable/disable toggling, and conflict detection.
//!
//! Strictly read-only with respect to addon and vanilla game files. Only
//! `garrysmod/addons_disabled.txt` and `garrysmod/cfg/addonnomount.txt` are
//! written atomically by `set_addon_enabled`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::gma::{is_legacy_bin, read_gma_info};
use crate::platform::FileLinkOps;
use crate::vdf::{read_addon_nomount, write_addon_nomount};
use crate::{atomic_write, CoreError, CoreResult};

const CONFLICT_PREFIXES: &[&str] = &[
    "lua/",
    "materials/",
    "models/",
    "sound/",
    "maps/",
    "scripts/",
    "resource/",
];

const MAX_FOLDER_SCAN_FILES: usize = 2000;

/// Origin directory and storage layout of an addon entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddonSource {
    LocalFolder,
    LocalGma,
    ContentGarrysMod,
    ContentWorkshop,
}

/// Unified descriptor for a local or Workshop/content addon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddonEntry {
    pub id: String,
    pub name: String,
    pub folder_name: String,
    pub source: AddonSource,
    pub path: PathBuf,
    pub workshop_id: Option<String>,
    pub enabled: bool,
    pub is_link: bool,
    pub link_target: Option<PathBuf>,
    pub broken_link: bool,
    pub gma_path: Option<PathBuf>,
    pub has_legacy_bin: bool,
    pub size_bytes: u64,
    pub file_count: usize,
    pub author: Option<String>,
    pub addon_type: Option<String>,
    pub tags: Vec<String>,
    pub relative_files: Vec<String>,
}

/// Two or more addon entries sharing the same Workshop ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DuplicateWorkshopId {
    pub workshop_id: String,
    pub addon_ids: Vec<String>,
    pub paths: Vec<PathBuf>,
}

/// Symlink or NTFS junction whose target is missing or unreadable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenLinkIssue {
    pub addon_id: String,
    pub name: String,
    pub path: PathBuf,
    pub target: Option<PathBuf>,
}

/// Two or more enabled addons exposing the same relative Lua/material/model/etc. path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileOverlapIssue {
    pub relative_path: String,
    pub category: String,
    pub addon_ids: Vec<String>,
    pub addon_names: Vec<String>,
}

/// Aggregated conflict detection report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictReport {
    pub duplicate_workshop_ids: Vec<DuplicateWorkshopId>,
    pub broken_links: Vec<BrokenLinkIssue>,
    pub file_overlaps: Vec<FileOverlapIssue>,
}

/// Reads `garrysmod/addons_disabled.txt` (one name per line, `#` comments ignored).
pub fn read_addons_disabled(path: &Path) -> CoreResult<Vec<String>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let bytes = fs::read(path).map_err(|e| CoreError::io(path, e))?;
    let text = String::from_utf8_lossy(&bytes);
    let mut disabled = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !disabled.iter().any(|x| x == trimmed) {
            disabled.push(trimmed.to_string());
        }
    }
    Ok(disabled)
}

/// Atomically writes `garrysmod/addons_disabled.txt`.
pub fn write_addons_disabled(path: &Path, disabled: &[String]) -> CoreResult<()> {
    let mut out = String::from("# Disabled local addons (managed by OpenGMod Tools)\n");
    let mut seen = BTreeSet::new();
    for item in disabled {
        let trimmed = item.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    atomic_write(path, out.as_bytes())
}

fn normalize_rel_path(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches('/').to_ascii_lowercase()
}

fn is_conflict_relevant(norm_path: &str) -> bool {
    CONFLICT_PREFIXES.iter().any(|p| norm_path.starts_with(p))
}

fn category_for_path(norm_path: &str) -> String {
    norm_path
        .split('/')
        .next()
        .unwrap_or("other")
        .to_string()
}

fn collect_folder_files(dir: &Path) -> (Vec<String>, u64, usize) {
    let mut rel_files = Vec::new();
    let mut total_size = 0u64;
    let mut file_count = 0usize;
    let mut stack = vec![dir.to_path_buf()];

    while let Some(current) = stack.pop() {
        let Ok(rd) = fs::read_dir(&current) else {
            continue;
        };
        for item in rd.flatten() {
            let p = item.path();
            let Ok(meta) = item.metadata() else {
                continue;
            };
            if meta.is_dir() {
                if stack.len() < 512 {
                    stack.push(p);
                }
            } else if meta.is_file() {
                file_count += 1;
                total_size = total_size.saturating_add(meta.len());
                if rel_files.len() < MAX_FOLDER_SCAN_FILES {
                    if let Ok(rel) = p.strip_prefix(dir) {
                        let norm = normalize_rel_path(&rel.to_string_lossy());
                        if is_conflict_relevant(&norm) {
                            rel_files.push(norm);
                        }
                    }
                }
            }
        }
    }

    rel_files.sort();
    rel_files.dedup();
    (rel_files, total_size, file_count)
}

fn scan_local_addons(
    root: &Path,
    disabled_set: &BTreeSet<String>,
    link_ops: &dyn FileLinkOps,
    out: &mut Vec<AddonEntry>,
) {
    let addons_dir = root.join("garrysmod").join("addons");
    let Ok(rd) = fs::read_dir(&addons_dir) else {
        return;
    };

    for item in rd.flatten() {
        let path = item.path();
        let folder_name = item.file_name().to_string_lossy().into_owned();
        if folder_name.starts_with('.') {
            continue;
        }

        let is_link = link_ops.is_link(&path).unwrap_or(false);
        let link_target = if is_link {
            link_ops.link_target(&path).unwrap_or(None)
        } else {
            None
        };
        let meta = fs::metadata(&path);
        let broken_link = is_link && meta.is_err();

        let is_gma = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("gma"));

        if broken_link {
            let source = if is_gma {
                AddonSource::LocalGma
            } else {
                AddonSource::LocalFolder
            };
            out.push(AddonEntry {
                id: format!("local:{folder_name}"),
                name: folder_name.clone(),
                folder_name: folder_name.clone(),
                source,
                path,
                workshop_id: None,
                enabled: !disabled_set.contains(&folder_name),
                is_link,
                link_target,
                broken_link: true,
                gma_path: None,
                has_legacy_bin: false,
                size_bytes: 0,
                file_count: 0,
                author: None,
                addon_type: None,
                tags: Vec::new(),
                relative_files: Vec::new(),
            });
            continue;
        }

        let Ok(meta) = meta else {
            continue;
        };

        if meta.is_file() && is_gma {
            let enabled = !disabled_set.contains(&folder_name);
            let mut entry = AddonEntry {
                id: format!("local:{folder_name}"),
                name: folder_name.clone(),
                folder_name: folder_name.clone(),
                source: AddonSource::LocalGma,
                path: path.clone(),
                workshop_id: None,
                enabled,
                is_link,
                link_target,
                broken_link: false,
                gma_path: Some(path.clone()),
                has_legacy_bin: false,
                size_bytes: meta.len(),
                file_count: 0,
                author: None,
                addon_type: None,
                tags: Vec::new(),
                relative_files: Vec::new(),
            };
            if let Ok(info) = read_gma_info(&path) {
                if !info.title.trim().is_empty() {
                    entry.name = info.title;
                }
                if !info.author.trim().is_empty() {
                    entry.author = Some(info.author);
                }
                if let Some(desc) = info.description_parsed {
                    entry.addon_type = desc.addon_type;
                    entry.tags = desc.tags;
                }
                entry.file_count = info.files.len();
                entry.relative_files = info
                    .files
                    .into_iter()
                    .map(|f| normalize_rel_path(&f.name))
                    .filter(|p| is_conflict_relevant(p))
                    .collect();
                entry.relative_files.sort();
                entry.relative_files.dedup();
            }
            out.push(entry);
        } else if meta.is_dir() {
            let enabled = !disabled_set.contains(&folder_name);
            let (relative_files, size_bytes, file_count) = collect_folder_files(&path);
            out.push(AddonEntry {
                id: format!("local:{folder_name}"),
                name: folder_name.clone(),
                folder_name,
                source: AddonSource::LocalFolder,
                path,
                workshop_id: None,
                enabled,
                is_link,
                link_target,
                broken_link: false,
                gma_path: None,
                has_legacy_bin: false,
                size_bytes,
                file_count,
                author: None,
                addon_type: None,
                tags: Vec::new(),
                relative_files,
            });
        }
    }
}

fn scan_content_dir(
    dir: &Path,
    source: AddonSource,
    prefix: &str,
    nomount_set: &BTreeSet<String>,
    link_ops: &dyn FileLinkOps,
    out: &mut Vec<AddonEntry>,
) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };

    for item in rd.flatten() {
        let path = item.path();
        let wsid = item.file_name().to_string_lossy().into_owned();
        if wsid.starts_with('.') {
            continue;
        }

        let is_link = link_ops.is_link(&path).unwrap_or(false);
        let link_target = if is_link {
            link_ops.link_target(&path).unwrap_or(None)
        } else {
            None
        };
        let meta = fs::metadata(&path);
        let broken_link = is_link && meta.is_err();
        let enabled = !nomount_set.contains(&wsid);

        if broken_link {
            out.push(AddonEntry {
                id: format!("{prefix}:{wsid}"),
                name: wsid.clone(),
                folder_name: wsid.clone(),
                source,
                path,
                workshop_id: Some(wsid),
                enabled,
                is_link,
                link_target,
                broken_link: true,
                gma_path: None,
                has_legacy_bin: false,
                size_bytes: 0,
                file_count: 0,
                author: None,
                addon_type: None,
                tags: Vec::new(),
                relative_files: Vec::new(),
            });
            continue;
        }

        let Ok(meta) = meta else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }

        let mut gma_path: Option<PathBuf> = None;
        let mut has_legacy_bin = false;
        let mut size_bytes = 0u64;

        if let Ok(inner) = fs::read_dir(&path) {
            for f in inner.flatten() {
                let fp = f.path();
                if !fp.is_file() {
                    continue;
                }
                if let Ok(fm) = f.metadata() {
                    size_bytes = size_bytes.saturating_add(fm.len());
                }
                let is_gma = fp
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("gma"));
                if is_gma && gma_path.is_none() {
                    gma_path = Some(fp);
                } else if is_legacy_bin(&fp) {
                    has_legacy_bin = true;
                    if gma_path.is_none() {
                        gma_path = Some(fp);
                    }
                }
            }
        }

        let mut entry = AddonEntry {
            id: format!("{prefix}:{wsid}"),
            name: wsid.clone(),
            folder_name: wsid.clone(),
            source,
            path,
            workshop_id: Some(wsid),
            enabled,
            is_link,
            link_target,
            broken_link: false,
            gma_path: gma_path.clone(),
            has_legacy_bin,
            size_bytes,
            file_count: 0,
            author: None,
            addon_type: None,
            tags: Vec::new(),
            relative_files: Vec::new(),
        };

        if let Some(gp) = gma_path {
            if let Ok(info) = read_gma_info(&gp) {
                if !info.title.trim().is_empty() && !info.is_legacy_bin {
                    entry.name = info.title;
                }
                if !info.author.trim().is_empty() {
                    entry.author = Some(info.author);
                }
                if let Some(desc) = info.description_parsed {
                    entry.addon_type = desc.addon_type;
                    entry.tags = desc.tags;
                }
                entry.file_count = info.files.len();
                entry.relative_files = info
                    .files
                    .into_iter()
                    .map(|f| normalize_rel_path(&f.name))
                    .filter(|p| is_conflict_relevant(p))
                    .collect();
                entry.relative_files.sort();
                entry.relative_files.dedup();
            }
        }

        out.push(entry);
    }
}

/// Scans `garrysmod/addons`, `content/garrysmod`, and `content/workshop/<appid>`.
///
/// The legacy `content/workshop/garrysmod` layout is still scanned; when the
/// same Workshop ID exists in both layouts the `<appid>` directory wins.
pub fn scan_all_addons(root: &Path, link_ops: &dyn FileLinkOps) -> CoreResult<Vec<AddonEntry>> {
    if !root.exists() {
        return Err(CoreError::NotFound(root.to_path_buf()));
    }

    let disabled_path = root.join("garrysmod").join("addons_disabled.txt");
    let nomount_path = root.join("garrysmod").join("cfg").join("addonnomount.txt");

    let disabled_set: BTreeSet<String> = read_addons_disabled(&disabled_path)?.into_iter().collect();
    let nomount_set: BTreeSet<String> = read_addon_nomount(&nomount_path)?.into_iter().collect();

    let mut entries = Vec::new();
    scan_local_addons(root, &disabled_set, link_ops, &mut entries);
    scan_content_dir(
        &root.join("content").join("garrysmod"),
        AddonSource::ContentGarrysMod,
        "content",
        &nomount_set,
        link_ops,
        &mut entries,
    );
    let workshop_root = root.join("content").join("workshop");
    let mut appid_entries = Vec::new();
    let mut appid_dirs: Vec<(String, PathBuf)> = fs::read_dir(&workshop_root)
        .map(|rd| {
            rd.flatten()
                .filter_map(|entry| {
                    let path = entry.path();
                    if !path.is_dir() {
                        return None;
                    }
                    let name = path.file_name()?.to_str()?.to_string();
                    if !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()) {
                        Some((name, path))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    appid_dirs.sort_by(|a, b| a.0.cmp(&b.0));
    for (appid, dir) in &appid_dirs {
        let prefix = if appid == "4000" {
            "workshop".to_string()
        } else {
            format!("workshop:{appid}")
        };
        scan_content_dir(
            dir,
            AddonSource::ContentWorkshop,
            &prefix,
            &nomount_set,
            link_ops,
            &mut appid_entries,
        );
    }

    // Legacy layout kept for junctions and downloads created by older builds.
    let mut legacy_entries = Vec::new();
    scan_content_dir(
        &workshop_root.join("garrysmod"),
        AddonSource::ContentWorkshop,
        "workshop",
        &nomount_set,
        link_ops,
        &mut legacy_entries,
    );
    let appid_ids: BTreeSet<String> = appid_entries
        .iter()
        .filter_map(|entry| entry.workshop_id.clone())
        .collect();
    entries.extend(appid_entries);
    entries.extend(legacy_entries.into_iter().filter(|entry| match &entry.workshop_id {
        Some(id) => !appid_ids.contains(id),
        None => true,
    }));

    entries.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    Ok(entries)
}

/// Toggles an addon's enabled state by atomically updating `addons_disabled.txt`
/// (for local addons) or `addonnomount.txt` (for content/workshop addons).
pub fn set_addon_enabled(root: &Path, entry: &AddonEntry, enabled: bool) -> CoreResult<()> {
    match entry.source {
        AddonSource::LocalFolder | AddonSource::LocalGma => {
            let path = root.join("garrysmod").join("addons_disabled.txt");
            let mut list = read_addons_disabled(&path)?;
            if enabled {
                list.retain(|x| x != &entry.folder_name);
            } else if !list.iter().any(|x| x == &entry.folder_name) {
                list.push(entry.folder_name.clone());
            }
            write_addons_disabled(&path, &list)
        }
        AddonSource::ContentGarrysMod | AddonSource::ContentWorkshop => {
            let path = root.join("garrysmod").join("cfg").join("addonnomount.txt");
            let wsid = entry
                .workshop_id
                .as_deref()
                .unwrap_or(entry.folder_name.as_str());
            let mut list = read_addon_nomount(&path)?;
            if enabled {
                list.retain(|x| x != wsid);
            } else if !list.iter().any(|x| x == wsid) {
                list.push(wsid.to_string());
            }
            write_addon_nomount(&path, &list)
        }
    }
}

/// Detects duplicate Workshop IDs, broken symlinks/junctions, and overlapping
/// Lua/material/model/sound/map/script/resource paths among enabled addons.
pub fn detect_conflicts(entries: &[AddonEntry]) -> ConflictReport {
    let mut wsid_map: BTreeMap<String, Vec<&AddonEntry>> = BTreeMap::new();
    let mut broken_links = Vec::new();
    let mut path_map: BTreeMap<String, Vec<&AddonEntry>> = BTreeMap::new();

    for entry in entries {
        if let Some(wsid) = &entry.workshop_id {
            wsid_map.entry(wsid.clone()).or_default().push(entry);
        }
        if entry.broken_link {
            broken_links.push(BrokenLinkIssue {
                addon_id: entry.id.clone(),
                name: entry.name.clone(),
                path: entry.path.clone(),
                target: entry.link_target.clone(),
            });
        }
        if entry.enabled {
            for rel in &entry.relative_files {
                let norm = normalize_rel_path(rel);
                if is_conflict_relevant(&norm) {
                    path_map.entry(norm).or_default().push(entry);
                }
            }
        }
    }

    let duplicate_workshop_ids = wsid_map
        .into_iter()
        .filter(|(_, list)| list.len() > 1)
        .map(|(workshop_id, list)| DuplicateWorkshopId {
            workshop_id,
            addon_ids: list.iter().map(|e| e.id.clone()).collect(),
            paths: list.iter().map(|e| e.path.clone()).collect(),
        })
        .collect();

    let file_overlaps = path_map
        .into_iter()
        .filter(|(_, list)| list.len() > 1)
        .map(|(relative_path, list)| {
            let mut seen_ids = BTreeSet::new();
            let mut addon_ids = Vec::new();
            let mut addon_names = Vec::new();
            for e in list {
                if seen_ids.insert(e.id.clone()) {
                    addon_ids.push(e.id.clone());
                    addon_names.push(e.name.clone());
                }
            }
            let category = category_for_path(&relative_path);
            FileOverlapIssue {
                relative_path,
                category,
                addon_ids,
                addon_names,
            }
        })
        .filter(|issue| issue.addon_ids.len() > 1)
        .collect();

    ConflictReport {
        duplicate_workshop_ids,
        broken_links,
        file_overlaps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::DefaultFsOps;
    use tempfile::tempdir;

    fn make_gma_bytes(title: &str, files: &[&str]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"GMAD");
        buf.push(3);
        buf.extend_from_slice(&0u64.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());
        buf.push(0); // required content end
        buf.extend_from_slice(title.as_bytes());
        buf.push(0);
        buf.extend_from_slice(b"{\"description\":\"d\",\"type\":\"tool\",\"tags\":[]}\0");
        buf.extend_from_slice(b"dev\0");
        buf.extend_from_slice(&1i32.to_le_bytes());
        for (i, f) in files.iter().enumerate() {
            buf.extend_from_slice(&((i + 1) as u32).to_le_bytes());
            buf.extend_from_slice(f.as_bytes());
            buf.push(0);
            buf.extend_from_slice(&10i64.to_le_bytes());
            buf.extend_from_slice(&1u32.to_le_bytes());
        }
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf
    }

    #[test]
    fn scans_appid_workshop_layout_and_prefers_it_over_legacy() {
        let dir = tempdir().unwrap();
        let root = dir.path();

        fs::create_dir_all(root.join("content/workshop/4000/777")).unwrap();
        fs::write(
            root.join("content/workshop/4000/777/gmpublisher.gma"),
            make_gma_bytes("Appid Layout", &["lua/autorun/appid.lua"]),
        )
        .unwrap();
        fs::create_dir_all(root.join("content/workshop/garrysmod/777")).unwrap();
        fs::write(
            root.join("content/workshop/garrysmod/777/777.gma"),
            make_gma_bytes("Legacy Layout", &["lua/autorun/legacy.lua"]),
        )
        .unwrap();
        fs::create_dir_all(root.join("content/workshop/garrysmod/999")).unwrap();
        fs::write(
            root.join("content/workshop/garrysmod/999/999.gma"),
            make_gma_bytes("Legacy Only", &["models/legacy.mdl"]),
        )
        .unwrap();

        let entries = scan_all_addons(root, &DefaultFsOps).unwrap();
        let workshop: Vec<&AddonEntry> = entries
            .iter()
            .filter(|e| e.source == AddonSource::ContentWorkshop)
            .collect();

        // The `<appid>` copy wins and the legacy-only item is still discovered.
        assert_eq!(workshop.len(), 2);
        let seven = workshop
            .iter()
            .find(|e| e.workshop_id.as_deref() == Some("777"))
            .unwrap();
        assert!(seven.path.to_string_lossy().contains("4000"));
        assert!(workshop
            .iter()
            .any(|e| e.workshop_id.as_deref() == Some("999")));
    }

    #[test]
    fn disambiguates_duplicate_wsid_across_multiple_appid_dirs() {
        let dir = tempdir().unwrap();
        let root = dir.path();

        fs::create_dir_all(root.join("content/workshop/4000/555")).unwrap();
        fs::write(
            root.join("content/workshop/4000/555/555.gma"),
            make_gma_bytes("GMod Item", &["lua/autorun/gmod.lua"]),
        )
        .unwrap();
        fs::create_dir_all(root.join("content/workshop/240/555")).unwrap();
        fs::write(
            root.join("content/workshop/240/555/555.gma"),
            make_gma_bytes("Other App Item", &["lua/autorun/other.lua"]),
        )
        .unwrap();
        // Stray numeric file under content/workshop must be ignored cleanly.
        fs::write(root.join("content/workshop/12345"), b"not a dir").unwrap();

        let entries = scan_all_addons(root, &DefaultFsOps).unwrap();
        assert_eq!(entries.len(), 2);

        let ids: BTreeSet<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains("workshop:555"));
        assert!(ids.contains("workshop:240:555"));

        let report = detect_conflicts(&entries);
        assert_eq!(report.duplicate_workshop_ids.len(), 1);
        assert_eq!(report.duplicate_workshop_ids[0].workshop_id, "555");
    }

    #[test]
    fn scan_and_toggle_local_and_workshop_addons() {
        let dir = tempdir().unwrap();
        let root = dir.path();

        fs::create_dir_all(root.join("garrysmod/addons/my_local/lua/autorun")).unwrap();
        fs::write(
            root.join("garrysmod/addons/my_local/lua/autorun/shared.lua"),
            "-- local",
        )
        .unwrap();
        fs::create_dir_all(root.join("garrysmod/cfg")).unwrap();
        fs::create_dir_all(root.join("content/garrysmod/123456")).unwrap();
        fs::write(
            root.join("content/garrysmod/123456/123456.gma"),
            make_gma_bytes("Workshop One", &["lua/autorun/shared.lua"]),
        )
        .unwrap();
        fs::create_dir_all(root.join("content/workshop/garrysmod/123456")).unwrap();
        fs::write(
            root.join("content/workshop/garrysmod/123456/123456.gma"),
            make_gma_bytes("Workshop Dup", &["models/test.mdl"]),
        )
        .unwrap();

        let entries = scan_all_addons(root, &DefaultFsOps).unwrap();
        assert_eq!(entries.len(), 3);
        assert!(entries.iter().all(|e| e.enabled));

        let report = detect_conflicts(&entries);
        assert_eq!(report.duplicate_workshop_ids.len(), 1);
        assert_eq!(report.duplicate_workshop_ids[0].workshop_id, "123456");
        assert_eq!(report.file_overlaps.len(), 1);
        assert_eq!(report.file_overlaps[0].relative_path, "lua/autorun/shared.lua");
        assert_eq!(report.file_overlaps[0].category, "lua");

        // Disable local addon and verify file overlap clears
        let local = entries
            .iter()
            .find(|e| e.source == AddonSource::LocalFolder)
            .unwrap();
        set_addon_enabled(root, local, false).unwrap();

        // Disable workshop addon via addonnomount.txt
        let ws = entries
            .iter()
            .find(|e| e.source == AddonSource::ContentGarrysMod)
            .unwrap();
        set_addon_enabled(root, ws, false).unwrap();

        let rescanned = scan_all_addons(root, &DefaultFsOps).unwrap();
        let local_after = rescanned
            .iter()
            .find(|e| e.source == AddonSource::LocalFolder)
            .unwrap();
        let ws_after = rescanned
            .iter()
            .find(|e| e.source == AddonSource::ContentGarrysMod)
            .unwrap();
        assert!(!local_after.enabled);
        assert!(!ws_after.enabled);

        let report_after = detect_conflicts(&rescanned);
        assert!(report_after.file_overlaps.is_empty());

        // Re-enable local addon
        set_addon_enabled(root, local_after, true).unwrap();
        let disabled = read_addons_disabled(&root.join("garrysmod/addons_disabled.txt")).unwrap();
        assert!(disabled.is_empty());
    }

    #[test]
    fn detects_broken_link_issues() {
        let entries = vec![AddonEntry {
            id: "workshop:999".to_string(),
            name: "999".to_string(),
            folder_name: "999".to_string(),
            source: AddonSource::ContentWorkshop,
            path: PathBuf::from("content/workshop/garrysmod/999"),
            workshop_id: Some("999".to_string()),
            enabled: true,
            is_link: true,
            link_target: Some(PathBuf::from("D:/missing/999")),
            broken_link: true,
            gma_path: None,
            has_legacy_bin: false,
            size_bytes: 0,
            file_count: 0,
            author: None,
            addon_type: None,
            tags: Vec::new(),
            relative_files: Vec::new(),
        }];

        let report = detect_conflicts(&entries);
        assert_eq!(report.broken_links.len(), 1);
        assert_eq!(report.broken_links[0].addon_id, "workshop:999");
    }
}
