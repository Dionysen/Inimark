//! 多库列表持久化（对齐 Web `libraries/store.ts` 的 registry 层）。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

use super::InimarkConfigDirs;

/// 单个库记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LibraryRecord {
    pub id: String,
    pub root_path: String,
    pub root_name: String,
    pub added_at: u64,
    pub last_opened_at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct LibrariesFile {
    version: u32,
    libraries: Vec<LibraryRecord>,
    last_library_id: Option<String>,
}

impl InimarkConfigDirs {
    pub(crate) fn libraries_file(&self) -> PathBuf {
        self.root.join("libraries.json")
    }

    pub(crate) fn sidebar_open_file(&self) -> PathBuf {
        self.root.join(".sidebar-open")
    }
}

/// 路径 → 库 id（对齐 Web：统一 `/` 并小写）。
pub(crate) fn library_id_from_path(root: &Path) -> String {
    root.to_string_lossy().replace('\\', "/").to_lowercase()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn load_file(dirs: &InimarkConfigDirs) -> anyhow::Result<LibrariesFile> {
    let path = dirs.libraries_file();
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let parsed: LibrariesFile = serde_json::from_str(&text)
                .with_context(|| format!("failed to parse '{}'", path.display()))?;
            Ok(LibrariesFile {
                version: 1,
                libraries: parsed.libraries,
                last_library_id: parsed.last_library_id,
            })
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(LibrariesFile {
            version: 1,
            libraries: Vec::new(),
            last_library_id: None,
        }),
        Err(err) => Err(err).with_context(|| format!("failed to read '{}'", path.display())),
    }
}

fn save_file(dirs: &InimarkConfigDirs, file: &LibrariesFile) -> anyhow::Result<()> {
    std::fs::create_dir_all(&dirs.root)
        .with_context(|| format!("failed to create '{}'", dirs.root.display()))?;
    let path = dirs.libraries_file();
    let text = serde_json::to_string_pretty(file)?;
    crate::atomic_file::write_text(&path, &text)
        .with_context(|| format!("failed to write '{}'", path.display()))
}

/// 按最近打开排序列出库。
pub(crate) fn list_libraries() -> anyhow::Result<Vec<LibraryRecord>> {
    list_libraries_with_dirs(&InimarkConfigDirs::from_system()?)
}

pub(crate) fn list_libraries_with_dirs(
    dirs: &InimarkConfigDirs,
) -> anyhow::Result<Vec<LibraryRecord>> {
    ensure_libraries_migrated_with_dirs(dirs)?;
    let mut list = load_file(dirs)?.libraries;
    list.sort_by(|a, b| {
        b.last_opened_at
            .cmp(&a.last_opened_at)
            .then_with(|| a.root_name.cmp(&b.root_name))
    });
    Ok(list)
}

/// 若 `libraries.json` 为空且 `.last-vault` 指向目录，则 upsert 一次以迁移旧安装。
#[allow(dead_code)]
pub(crate) fn ensure_libraries_migrated() -> anyhow::Result<()> {
    ensure_libraries_migrated_with_dirs(&InimarkConfigDirs::from_system()?)
}

pub(crate) fn ensure_libraries_migrated_with_dirs(
    dirs: &InimarkConfigDirs,
) -> anyhow::Result<()> {
    let file = load_file(dirs)?;
    if !file.libraries.is_empty() {
        return Ok(());
    }
    if let Ok(Some(vault)) = super::read_last_vault_with_dirs(dirs) {
        let _ = upsert_library_with_dirs(&vault, dirs)?;
    }
    Ok(())
}

/// 按 id 查找库记录。
pub(crate) fn find_library(id: &str) -> anyhow::Result<Option<LibraryRecord>> {
    find_library_with_dirs(id, &InimarkConfigDirs::from_system()?)
}

pub(crate) fn find_library_with_dirs(
    id: &str,
    dirs: &InimarkConfigDirs,
) -> anyhow::Result<Option<LibraryRecord>> {
    Ok(load_file(dirs)?
        .libraries
        .into_iter()
        .find(|lib| lib.id == id))
}

#[allow(dead_code)]
pub(crate) fn last_library_id() -> anyhow::Result<Option<String>> {
    Ok(load_file(&InimarkConfigDirs::from_system()?)?.last_library_id)
}

/// 打开/添加库：upsert 并记为 last。
pub(crate) fn upsert_library(root: &Path) -> anyhow::Result<LibraryRecord> {
    upsert_library_with_dirs(root, &InimarkConfigDirs::from_system()?)
}

pub(crate) fn upsert_library_with_dirs(
    root: &Path,
    dirs: &InimarkConfigDirs,
) -> anyhow::Result<LibraryRecord> {
    if root.as_os_str().is_empty() {
        bail!("library path cannot be empty");
    }
    let absolute = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if !absolute.is_dir() {
        bail!("library path is not a directory: {}", absolute.display());
    }
    let id = library_id_from_path(&absolute);
    let name = absolute
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| absolute.to_string_lossy().into_owned());
    let now = now_ms();
    let mut file = load_file(dirs)?;
    if let Some(existing) = file.libraries.iter_mut().find(|lib| lib.id == id) {
        existing.root_path = absolute.to_string_lossy().into_owned();
        existing.root_name = name;
        existing.last_opened_at = now;
        let record = existing.clone();
        file.last_library_id = Some(id);
        save_file(dirs, &file)?;
        let _ = super::record_last_vault_with_dirs(&absolute, dirs);
        return Ok(record);
    }
    let record = LibraryRecord {
        id: id.clone(),
        root_path: absolute.to_string_lossy().into_owned(),
        root_name: name,
        added_at: now,
        last_opened_at: now,
    };
    file.libraries.push(record.clone());
    file.last_library_id = Some(id);
    save_file(dirs, &file)?;
    let _ = super::record_last_vault_with_dirs(&absolute, dirs);
    Ok(record)
}

/// 从列表移除；若移除当前 last，切到列表第一项或清空。
pub(crate) fn remove_library(id: &str) -> anyhow::Result<Option<LibraryRecord>> {
    remove_library_with_dirs(id, &InimarkConfigDirs::from_system()?)
}

pub(crate) fn remove_library_with_dirs(
    id: &str,
    dirs: &InimarkConfigDirs,
) -> anyhow::Result<Option<LibraryRecord>> {
    let mut file = load_file(dirs)?;
    let before = file.libraries.len();
    file.libraries.retain(|lib| lib.id != id);
    if file.libraries.len() == before {
        return Ok(None);
    }
    if file.last_library_id.as_deref() == Some(id) {
        file.last_library_id = file.libraries.first().map(|lib| lib.id.clone());
    }
    save_file(dirs, &file)?;
    Ok(file
        .last_library_id
        .as_ref()
        .and_then(|next| file.libraries.iter().find(|lib| &lib.id == next))
        .cloned())
}

/// 读取侧栏开/关（缺省 true）。
pub(crate) fn read_sidebar_open() -> bool {
    read_sidebar_open_with_dirs(&InimarkConfigDirs::from_system().ok()).unwrap_or(true)
}

pub(crate) fn read_sidebar_open_with_dirs(dirs: &Option<InimarkConfigDirs>) -> Option<bool> {
    let dirs = dirs.as_ref()?;
    let path = dirs.sidebar_open_file();
    let text = std::fs::read_to_string(path).ok()?;
    match text.trim() {
        "0" | "false" | "off" => Some(false),
        "1" | "true" | "on" => Some(true),
        _ => None,
    }
}

pub(crate) fn record_sidebar_open(open: bool) -> anyhow::Result<()> {
    record_sidebar_open_with_dirs(open, &InimarkConfigDirs::from_system()?)
}

pub(crate) fn record_sidebar_open_with_dirs(
    open: bool,
    dirs: &InimarkConfigDirs,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(&dirs.root)
        .with_context(|| format!("failed to create '{}'", dirs.root.display()))?;
    let path = dirs.sidebar_open_file();
    let content = if open { "1\n" } else { "0\n" };
    crate::atomic_file::write_text(&path, content)
        .with_context(|| format!("failed to write '{}'", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dirs() -> InimarkConfigDirs {
        let root = std::env::temp_dir().join(format!("inimark-libs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        InimarkConfigDirs::from_root(root)
    }

    #[test]
    fn upsert_lists_and_remembers_last() {
        let dirs = temp_dirs();
        let vault = dirs.root.join("vault-a");
        std::fs::create_dir_all(&vault).unwrap();
        let rec = upsert_library_with_dirs(&vault, &dirs).unwrap();
        assert_eq!(rec.root_name, "vault-a");
        let list = list_libraries_with_dirs(&dirs).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(
            load_file(&dirs).unwrap().last_library_id.as_deref(),
            Some(rec.id.as_str())
        );
        let _ = std::fs::remove_dir_all(&dirs.root);
    }

    #[test]
    fn remove_switches_last_to_remaining() {
        let dirs = temp_dirs();
        let a = dirs.root.join("a");
        let b = dirs.root.join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let ra = upsert_library_with_dirs(&a, &dirs).unwrap();
        let rb = upsert_library_with_dirs(&b, &dirs).unwrap();
        let next = remove_library_with_dirs(&rb.id, &dirs).unwrap();
        assert_eq!(next.unwrap().id, ra.id);
        assert_eq!(list_libraries_with_dirs(&dirs).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dirs.root);
    }

    #[test]
    fn sidebar_open_roundtrip() {
        let dirs = temp_dirs();
        record_sidebar_open_with_dirs(false, &dirs).unwrap();
        assert_eq!(read_sidebar_open_with_dirs(&Some(dirs.clone())), Some(false));
        record_sidebar_open_with_dirs(true, &dirs).unwrap();
        assert_eq!(read_sidebar_open_with_dirs(&Some(dirs.clone())), Some(true));
        let _ = std::fs::remove_dir_all(&dirs.root);
    }

    #[test]
    fn migrate_empty_libraries_from_last_vault() {
        let dirs = temp_dirs();
        let vault = dirs.root.join("legacy-vault");
        std::fs::create_dir_all(&vault).unwrap();
        super::super::record_last_vault_with_dirs(&vault, &dirs).unwrap();
        assert!(load_file(&dirs).unwrap().libraries.is_empty());
        let list = list_libraries_with_dirs(&dirs).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].root_name, "legacy-vault");
        let _ = std::fs::remove_dir_all(&dirs.root);
    }
}
