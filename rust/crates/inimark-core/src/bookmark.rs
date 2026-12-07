//! 书签：把常用笔记钉起来，并用分组整理。
//!
//! 存储与 Web 版一致，落在库内 `.inimark/bookmarks.json`，字段命名保持
//! camelCase，方便与既有库文件互读（迁移期间两个版本可以共存）。

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::util::normalize_slashes;
use crate::vault::Vault;

/// 书签文件相对库根的路径。
pub const BOOKMARK_FILE: &str = ".inimark/bookmarks.json";

/// 一条书签（当前模型以文件为主）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bookmark {
    /// 库内相对路径。
    pub path: String,
    /// 展示名，缺省时用文件名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// 所属分组 id。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// 创建时间（毫秒时间戳），用于保持用户添加顺序。
    #[serde(default)]
    pub created_at: u64,
}

impl Bookmark {
    /// 显示名：优先自定义标签，否则文件名（不含扩展名）。
    pub fn display_name(&self) -> String {
        match &self.label {
            Some(label) if !label.trim().is_empty() => label.clone(),
            _ => crate::util::file_stem_of(&self.path).to_string(),
        }
    }
}

/// 书签分组。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkGroup {
    /// 稳定 id。
    pub id: String,
    /// 展示名。
    pub name: String,
    /// 排序权重（小的在前）。
    #[serde(default)]
    pub order: i64,
}

/// 书签存储（整份文件）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BookmarkStore {
    pub groups: Vec<BookmarkGroup>,
    pub bookmarks: Vec<Bookmark>,
}

impl BookmarkStore {
    /// 从库内 `.inimark/bookmarks.json` 读取；文件不存在时返回空存储。
    pub fn load(vault: &Vault) -> std::io::Result<Self> {
        Self::load_from(vault.meta_dir().join("bookmarks.json"))
    }

    /// 从指定路径读取。
    pub fn load_from(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(path)?;
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        serde_json::from_str(&text).map_err(|err| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("bookmarks.json 解析失败：{err}"),
            )
        })
    }

    /// 写回库内 `.inimark/bookmarks.json`。
    pub fn save(&self, vault: &Vault) -> std::io::Result<()> {
        self.save_to(vault.meta_dir().join("bookmarks.json"))
    }

    /// 写到指定路径（自动建父目录，原子写盘）。
    pub fn save_to(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        write_atomically(path, &text)
    }

    /// 添加书签（同一文件重复添加时更新分组与标签）。
    pub fn add(&mut self, bookmark: Bookmark) {
        let mut bookmark = bookmark;
        bookmark.path = normalize_slashes(&bookmark.path);
        match self
            .bookmarks
            .iter_mut()
            .find(|existing| existing.path == bookmark.path)
        {
            Some(existing) => {
                existing.label = bookmark.label;
                existing.group = bookmark.group;
            }
            None => self.bookmarks.push(bookmark),
        }
    }

    /// 移除某个文件的书签，返回是否真的删掉了。
    pub fn remove(&mut self, relative_path: &str) -> bool {
        let path = normalize_slashes(relative_path);
        let before = self.bookmarks.len();
        self.bookmarks.retain(|bookmark| bookmark.path != path);
        before != self.bookmarks.len()
    }

    /// 创建一个分组，返回 id；同名分组已存在时直接复用。
    pub fn add_group(&mut self, name: impl Into<String>) -> String {
        let name = name.into();
        if let Some(group) = self.groups.iter().find(|group| group.name == name) {
            return group.id.clone();
        }
        let id = slugify(&name);
        let order = self.groups.iter().map(|g| g.order).max().unwrap_or(0) + 1;
        self.groups.push(BookmarkGroup {
            id: id.clone(),
            name,
            order,
        });
        id
    }

    /// 删除分组；分组内的书签不删，只是回到“未分组”。
    pub fn remove_group(&mut self, id: &str) {
        self.groups.retain(|group| group.id != id);
        for bookmark in self.bookmarks.iter_mut() {
            if bookmark.group.as_deref() == Some(id) {
                bookmark.group = None;
            }
        }
    }

    /// 文件改名 / 移动后同步书签路径。
    pub fn rename(&mut self, from: &str, to: &str) {
        let from = normalize_slashes(from);
        let to = normalize_slashes(to);
        for bookmark in self.bookmarks.iter_mut() {
            if bookmark.path == from {
                bookmark.path = to.clone();
            }
        }
    }

    /// 某个分组下的书签（按创建时间排序，未指定时间时保持插入顺序）。
    pub fn in_group(&self, group: Option<&str>) -> Vec<&Bookmark> {
        let mut out: Vec<&Bookmark> = self
            .bookmarks
            .iter()
            .filter(|bookmark| bookmark.group.as_deref() == group)
            .collect();
        out.sort_by_key(|bookmark| bookmark.created_at);
        out
    }

    /// 清理指向已不存在文件的悬空书签，返回被移除的数量。
    pub fn prune_missing(&mut self, vault: &Vault) -> usize {
        let before = self.bookmarks.len();
        self.bookmarks
            .retain(|bookmark| vault.absolute(&bookmark.path).exists());
        before - self.bookmarks.len()
    }
}

/// 从名称生成稳定 id（非 ASCII 字符退化为序号，避免空 id）。
fn slugify(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch.is_whitespace() || ch == '-' || ch == '_') && !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        format!("group-{}", name.chars().count())
    } else {
        trimmed
    }
}

/// 原子写盘：同目录临时文件 → `sync_all` → 重命名。
///
/// 中途失败不会留下半截 JSON，避免用户书签被写坏。
fn write_atomically(path: &Path, text: &str) -> std::io::Result<()> {
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
    }
    match std::fs::rename(&temp, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&temp);
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_update_and_remove_bookmarks() {
        let mut store = BookmarkStore::default();
        store.add(Bookmark {
            path: "a.md".into(),
            label: None,
            group: None,
            created_at: 1,
        });
        store.add(Bookmark {
            path: "a.md".into(),
            label: Some("甲".into()),
            group: Some("main".into()),
            created_at: 2,
        });
        assert_eq!(store.bookmarks.len(), 1);
        assert_eq!(store.bookmarks[0].display_name(), "甲");
        assert!(store.remove("a.md"));
        assert!(!store.remove("a.md"));
    }

    #[test]
    fn groups_are_deduped_and_removable() {
        let mut store = BookmarkStore::default();
        let id = store.add_group("本周主线");
        let same = store.add_group("本周主线");
        assert_eq!(id, same);

        store.add(Bookmark {
            path: "b.md".into(),
            label: None,
            group: Some(id.clone()),
            created_at: 0,
        });
        store.remove_group(&id);
        assert!(store.groups.is_empty());
        assert_eq!(store.bookmarks.len(), 1);
        assert!(store.bookmarks[0].group.is_none());
    }

    #[test]
    fn json_uses_camel_case_and_round_trips() {
        let mut store = BookmarkStore::default();
        store.add(Bookmark {
            path: "docs/a.md".into(),
            label: Some("A".into()),
            group: None,
            created_at: 7,
        });
        let json = serde_json::to_string(&store).unwrap();
        assert!(json.contains("createdAt"));
        let parsed: BookmarkStore = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, store);
    }

    #[test]
    fn save_and_load_through_vault_meta_dir() {
        let root = std::env::temp_dir().join(format!(
            "inimark-bookmark-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.md"), "").unwrap();
        let vault = Vault::open(&root).unwrap();

        let mut store = BookmarkStore::load(&vault).unwrap();
        store.add(Bookmark {
            path: "a.md".into(),
            label: None,
            group: None,
            created_at: 1,
        });
        store.save(&vault).unwrap();
        assert!(root.join(BOOKMARK_FILE).exists());

        let loaded = BookmarkStore::load(&vault).unwrap();
        assert_eq!(loaded.bookmarks.len(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn prune_drops_missing_files() {
        let root = std::env::temp_dir().join(format!(
            "inimark-bookmark-prune-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.md"), "").unwrap();
        let vault = Vault::open(&root).unwrap();

        let mut store = BookmarkStore::default();
        for path in ["a.md", "gone.md"] {
            store.add(Bookmark {
                path: path.into(),
                label: None,
                group: None,
                created_at: 0,
            });
        }
        assert_eq!(store.prune_missing(&vault), 1);
        assert_eq!(store.bookmarks[0].path, "a.md");
        let _ = std::fs::remove_dir_all(root);
    }
}
