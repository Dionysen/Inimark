//! 库会话：记住上次打开的文件、光标、滚动位置、源码模式与展开目录。
//!
//! 落在 `.inimark/session.json`，与 Web 版字段保持一致（camelCase），
//! 迁移时两个版本可以读到同一份会话。

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::util::normalize_slashes;
use crate::vault::Vault;

/// 单篇笔记的视图状态。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NoteView {
    /// 光标所在的块序号（0 起）。
    pub caret_block: usize,
    /// 光标所在块内的字节偏移。
    pub caret_offset: usize,
    /// 滚动位置（像素，已按文档缩放）。
    pub scroll_top: f64,
    /// 是否处于源码模式。
    pub source_mode: bool,
}

/// 一个库的会话。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VaultSession {
    /// 当前打开的笔记（库内相对路径）。
    pub active_file: Option<String>,
    /// 每篇笔记的视图状态。
    pub views: std::collections::BTreeMap<String, NoteView>,
    /// 文件树里展开的目录。
    pub expanded_dirs: BTreeSet<String>,
    /// 最近打开（最新的在前，最多保留 50 条）。
    pub recent_files: Vec<String>,
    /// 导航历史（后退 / 前进）。
    pub history: Vec<String>,
    /// 历史当前下标。
    pub history_index: Option<usize>,
}

impl VaultSession {
    /// 最近文件保留上限。
    pub const RECENT_LIMIT: usize = 50;

    /// 从库内 `.inimark/session.json` 读取；不存在时返回空会话。
    pub fn load(vault: &Vault) -> std::io::Result<Self> {
        Self::load_from(vault.meta_dir().join("session.json"))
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
                format!("session.json 解析失败：{err}"),
            )
        })
    }

    /// 写回库内 `.inimark/session.json`。
    pub fn save(&self, vault: &Vault) -> std::io::Result<()> {
        self.save_to(vault.meta_dir().join("session.json"))
    }

    /// 写到指定路径（自动建父目录）。
    pub fn save_to(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        std::fs::write(path, text)
    }

    /// 切到某篇笔记，并把旧笔记的视图状态带进来、新笔记的视图状态恢复出去。
    pub fn open(&mut self, relative_path: &str) {
        let path = normalize_slashes(relative_path);
        self.active_file = Some(path.clone());
        self.record_recent(&path);
        self.push_history(&path);
    }

    /// 记录 / 更新某篇笔记的视图状态。
    pub fn set_view(&mut self, relative_path: &str, view: NoteView) {
        self.views.insert(normalize_slashes(relative_path), view);
    }

    /// 取某篇笔记的视图状态（无记录时给默认值）。
    pub fn view_of(&self, relative_path: &str) -> NoteView {
        self.views
            .get(&normalize_slashes(relative_path))
            .cloned()
            .unwrap_or_default()
    }

    /// 目录展开状态。
    pub fn is_expanded(&self, relative_dir: &str) -> bool {
        self.expanded_dirs
            .contains(&normalize_slashes(relative_dir))
    }

    /// 切换目录展开状态。
    pub fn toggle_dir(&mut self, relative_dir: &str) {
        let dir = normalize_slashes(relative_dir);
        if !self.expanded_dirs.remove(&dir) {
            self.expanded_dirs.insert(dir);
        }
    }

    /// 记录最近打开（去重、最新的在前、限量）。
    pub fn record_recent(&mut self, relative_path: &str) {
        let path = normalize_slashes(relative_path);
        self.recent_files.retain(|existing| existing != &path);
        self.recent_files.insert(0, path);
        self.recent_files.truncate(Self::RECENT_LIMIT);
    }

    /// 压入导航历史；与当前条目相同时不重复记录。
    pub fn push_history(&mut self, relative_path: &str) {
        let path = normalize_slashes(relative_path);
        if self.history.last() == Some(&path) {
            self.history_index = Some(self.history.len() - 1);
            return;
        }
        // 在历史中间导航后，丢掉“未来”条目。
        if let Some(index) = self.history_index
            && index + 1 < self.history.len()
        {
            self.history.truncate(index + 1);
        }
        self.history.push(path);
        self.history_index = Some(self.history.len() - 1);
    }

    /// 后退；没有更早的条目时返回 `None`。
    pub fn back(&mut self) -> Option<String> {
        let index = self.history_index?;
        if index == 0 {
            return None;
        }
        self.history_index = Some(index - 1);
        self.history.get(index - 1).cloned()
    }

    /// 前进；没有更晚的条目时返回 `None`。
    pub fn forward(&mut self) -> Option<String> {
        let index = self.history_index?;
        if index + 1 >= self.history.len() {
            return None;
        }
        self.history_index = Some(index + 1);
        self.history.get(index + 1).cloned()
    }

    /// 文件改名 / 移动后同步会话里的所有路径。
    pub fn rename(&mut self, from: &str, to: &str) {
        let from = normalize_slashes(from);
        let to = normalize_slashes(to);
        if self.active_file.as_deref() == Some(from.as_str()) {
            self.active_file = Some(to.clone());
        }
        if let Some(view) = self.views.remove(&from) {
            self.views.insert(to.clone(), view);
        }
        for path in self.recent_files.iter_mut() {
            if *path == from {
                *path = to.clone();
            }
        }
        for path in self.history.iter_mut() {
            if *path == from {
                *path = to.clone();
            }
        }
    }

    /// 文件删除后清掉会话里指向它的所有记录。
    pub fn forget_file(&mut self, relative_path: &str) {
        let path = normalize_slashes(relative_path);
        if self.active_file.as_deref() == Some(path.as_str()) {
            self.active_file = None;
        }
        self.views.remove(&path);
        self.recent_files.retain(|item| item != &path);
        self.history.retain(|item| item != &path);
        if let Some(index) = self.history_index {
            if self.history.is_empty() {
                self.history_index = None;
            } else {
                self.history_index = Some(index.min(self.history.len() - 1));
            }
        }
    }

    /// 丢掉指向已不存在文件的记录。
    pub fn prune_missing(&mut self, vault: &Vault) -> usize {
        let mut removed = 0usize;
        let exists = |path: &String| vault.absolute(path).exists();

        if self.active_file.as_ref().is_some_and(|path| !exists(path)) {
            self.active_file = None;
            removed += 1;
        }

        let before = self.recent_files.len();
        self.recent_files.retain(exists);
        removed += before - self.recent_files.len();

        let before = self.history.len();
        self.history.retain(exists);
        removed += before - self.history.len();
        if self.history.is_empty() {
            self.history_index = None;
        } else if self
            .history_index
            .is_some_and(|index| index >= self.history.len())
        {
            self.history_index = Some(self.history.len() - 1);
        }

        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_is_deduped_and_capped() {
        let mut session = VaultSession::default();
        for index in 0..(VaultSession::RECENT_LIMIT + 5) {
            session.record_recent(&format!("f{index}.md"));
        }
        assert_eq!(session.recent_files.len(), VaultSession::RECENT_LIMIT);
        assert_eq!(
            session.recent_files[0],
            format!("f{}.md", VaultSession::RECENT_LIMIT + 4)
        );

        session.record_recent("f0.md");
        assert_eq!(session.recent_files[0], "f0.md");
        assert_eq!(
            session
                .recent_files
                .iter()
                .filter(|p| p.as_str() == "f0.md")
                .count(),
            1
        );
    }

    #[test]
    fn history_back_and_forward() {
        let mut session = VaultSession::default();
        session.push_history("a.md");
        session.push_history("b.md");
        session.push_history("c.md");
        assert_eq!(session.back().as_deref(), Some("b.md"));
        assert_eq!(session.back().as_deref(), Some("a.md"));
        assert_eq!(session.back(), None);
        assert_eq!(session.forward().as_deref(), Some("b.md"));

        session.push_history("d.md");
        assert_eq!(session.history, vec!["a.md", "b.md", "d.md"]);
        assert_eq!(session.forward(), None);
    }

    #[test]
    fn views_and_expansion_round_trip() {
        let mut session = VaultSession::default();
        session.set_view(
            "a.md",
            NoteView {
                caret_block: 3,
                caret_offset: 12,
                scroll_top: 200.0,
                source_mode: true,
            },
        );
        assert_eq!(session.view_of("a.md").caret_block, 3);
        assert_eq!(session.view_of("missing.md"), NoteView::default());

        assert!(!session.is_expanded("docs"));
        session.toggle_dir("docs");
        assert!(session.is_expanded("docs"));
        session.toggle_dir("docs");
        assert!(!session.is_expanded("docs"));
    }

    #[test]
    fn rename_updates_every_reference() {
        let mut session = VaultSession::default();
        session.open("old.md");
        session.set_view("old.md", NoteView::default());
        session.rename("old.md", "new.md");
        assert_eq!(session.active_file.as_deref(), Some("new.md"));
        assert!(session.views.contains_key("new.md"));
        assert_eq!(session.recent_files[0], "new.md");
        assert_eq!(session.history, vec!["new.md"]);
    }

    #[test]
    fn json_round_trip_and_prune() {
        let root = std::env::temp_dir().join(format!(
            "inimark-session-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.md"), "").unwrap();
        let vault = Vault::open(&root).unwrap();

        let mut session = VaultSession::default();
        session.open("a.md");
        session.record_recent("gone.md");
        session.save(&vault).unwrap();

        let mut loaded = VaultSession::load(&vault).unwrap();
        assert_eq!(loaded.active_file.as_deref(), Some("a.md"));
        assert_eq!(loaded.prune_missing(&vault), 1);
        assert!(!loaded.recent_files.iter().any(|p| p == "gone.md"));
        let _ = std::fs::remove_dir_all(root);
    }
}
