//! 库（vault）：目录扫描、可编辑笔记清单与 `.inimark/` 元数据目录。
//!
//! 扫描规则对齐 Web 版：只列 Markdown / 纯文本笔记，跳过以 `.` 开头的条目与
//! 构建 / 依赖目录；深层目录达到上限后不再递归，避免卡住 UI。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::INIMARK_DIR;
use crate::util::{self, normalize_slashes};

/// 扫描时跳过的目录：版本控制、依赖与构建产物。
pub const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    "dist",
    "build",
    ".venv",
    "venv",
    "__pycache__",
    ".idea",
    ".vscode",
    ".next",
    ".cache",
];

/// 扫描上限：最大递归深度。
const MAX_DEPTH: usize = 12;
/// 扫描上限：单个目录读取的条目数。
const MAX_ENTRIES_PER_DIR: usize = 2000;
/// 扫描上限：整个库保留的笔记数，防止误选 `C:\` 时扫爆内存。
const MAX_FILES: usize = 50_000;

/// 库内文件类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultFileKind {
    /// Markdown 笔记。
    Note,
    /// 纯文本（可编辑，但不进入双链 / 标签 / 发布索引）。
    PlainText,
}

/// 库内可编辑文件。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct VaultFile {
    /// `/` 分隔的库内相对路径。
    pub path: String,
    /// 文件类型。
    pub kind: VaultFileKind,
}

impl VaultFile {
    /// 文件名（含扩展名）。
    pub fn file_name(&self) -> &str {
        util::file_name_of(&self.path)
    }

    /// 文件名（不含扩展名）。
    pub fn file_stem(&self) -> &str {
        util::file_stem_of(&self.path)
    }

    /// 是否是 Markdown 笔记（参与索引与发布）。
    pub fn is_note(&self) -> bool {
        self.kind == VaultFileKind::Note
    }
}

/// 打开的库：根目录 + 可编辑笔记清单。
#[derive(Debug, Clone)]
pub struct Vault {
    root: PathBuf,
    files: Vec<VaultFile>,
}

impl Vault {
    /// 扫描一个目录，构建库清单。
    ///
    /// 根目录不存在或不是目录时直接报错。子目录读不了（权限、占用）可以忽略，
    /// 但根本身不对就不是“空库”，必须让调用方把“目录不存在”与
    /// “库里没有笔记”区分开，否则 UI 会把错误路径当成空库展示。
    pub fn open(root: impl AsRef<Path>) -> std::io::Result<Self> {
        let root = root.as_ref().to_path_buf();
        let meta = std::fs::metadata(&root)?;
        if !meta.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                format!("库路径不是目录：{}", root.display()),
            ));
        }
        let mut files = Vec::new();
        scan_dir(&root, &root, 0, &mut files)?;
        files.sort();
        Ok(Self { root, files })
    }

    /// 库根目录。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 库名（根目录最后一段）。
    pub fn name(&self) -> String {
        self.root
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| self.root.to_string_lossy().to_string())
    }

    /// 全部可编辑文件。
    pub fn files(&self) -> &[VaultFile] {
        &self.files
    }

    /// 只含 Markdown 笔记（双链 / 标签 / 图谱 / 发布都只读这些）。
    pub fn notes(&self) -> impl Iterator<Item = &VaultFile> {
        self.files.iter().filter(|file| file.is_note())
    }

    /// 重新扫描。
    pub fn rescan(&mut self) -> std::io::Result<()> {
        let scanned = Vault::open(&self.root)?;
        self.files = scanned.files;
        Ok(())
    }

    /// 把库内相对路径解析为绝对路径。
    pub fn absolute(&self, relative: &str) -> PathBuf {
        util::join_relative(&self.root, relative)
    }

    /// 绝对路径转库内相对路径；不在库内时返回 `None`。
    pub fn relative(&self, path: impl AsRef<Path>) -> Option<String> {
        util::to_relative(&self.root, path.as_ref())
    }

    /// `.inimark/` 元数据目录。
    pub fn meta_dir(&self) -> PathBuf {
        self.root.join(INIMARK_DIR)
    }

    /// 读取笔记文本；非 UTF-8 返回错误，与 Web 版“只支持 UTF-8”的定位一致。
    pub fn read_text(&self, relative: &str) -> std::io::Result<String> {
        let bytes = std::fs::read(self.absolute(relative))?;
        String::from_utf8(bytes)
            .map(|text| strip_bom(&text).to_string())
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("不是 UTF-8 文本：{relative}"),
                )
            })
    }

    /// 库内某目录下的直接子项（供文件树逐层展开，避免每次全扫）。
    pub fn list_dir(&self, relative_dir: &str) -> std::io::Result<Vec<VaultFile>> {
        let dir = if relative_dir.is_empty() {
            self.root.clone()
        } else {
            self.absolute(relative_dir)
        };
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir)?.flatten().take(MAX_ENTRIES_PER_DIR) {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            if path.is_dir() {
                continue;
            }
            let Ok(relative) = path.strip_prefix(&self.root) else {
                continue;
            };
            let relative = normalize_slashes(&relative.to_string_lossy());
            if let Some(kind) = classify(&relative) {
                out.push(VaultFile {
                    path: relative,
                    kind,
                });
            }
        }
        out.sort();
        Ok(out)
    }

    /// 所有已出现的目录（含嵌套），用于文件树骨架。
    pub fn directories(&self) -> Vec<String> {
        let mut dirs = BTreeSet::new();
        for file in &self.files {
            let mut cursor = 0usize;
            while let Some(idx) = file.path[cursor..].find('/') {
                let end = cursor + idx;
                dirs.insert(file.path[..end].to_string());
                cursor = end + 1;
            }
        }
        dirs.into_iter().collect()
    }
}

fn scan_dir(
    root: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<VaultFile>,
) -> std::io::Result<()> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        // 单个目录读不了（权限、占用）不该让整个库打不开。
        Err(_) => return Ok(()),
    };

    for entry in entries.flatten().take(MAX_ENTRIES_PER_DIR) {
        if out.len() >= MAX_FILES {
            return Ok(());
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };

        if file_type.is_dir() {
            if IGNORED_DIRS.iter().any(|ignored| *ignored == name) {
                continue;
            }
            scan_dir(root, &path, depth + 1, out)?;
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let relative = normalize_slashes(&relative.to_string_lossy());
        if let Some(kind) = classify(&relative) {
            out.push(VaultFile {
                path: relative,
                kind,
            });
        }
    }

    Ok(())
}

/// 按扩展名分类；不可编辑的返回 `None`。
fn classify(relative_path: &str) -> Option<VaultFileKind> {
    if util::is_markdown_path(relative_path) {
        Some(VaultFileKind::Note)
    } else if util::is_plain_text_path(relative_path) {
        Some(VaultFileKind::PlainText)
    } else {
        None
    }
}

/// 剥掉 UTF-8 BOM。
pub fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

#[cfg(test)]
mod tests {
    #[test]
    fn missing_root_is_an_error_not_an_empty_vault() {
        let missing = std::env::temp_dir().join("inimark-vault-missing-root-xyz");
        assert!(Vault::open(&missing).is_err(), "不存在的根目录应报错");

        // 文件当目录也不行：否则“打开库”会在用户选中一个 .md 时静默成功。
        let file =
            std::env::temp_dir().join(format!("inimark-vault-root-file-{}.md", std::process::id()));
        std::fs::write(
            &file, "# x
",
        )
        .unwrap();
        assert!(Vault::open(&file).is_err(), "文件不能当库根");
        let _ = std::fs::remove_file(&file);
    }

    use super::*;

    fn temp_vault(files: &[(&str, &str)]) -> (PathBuf, Vault) {
        let root = std::env::temp_dir().join(format!(
            "inimark-vault-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for (relative, content) in files {
            let path = root.join(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&path, content).unwrap();
        }
        std::fs::create_dir_all(&root).unwrap();
        let vault = Vault::open(&root).unwrap();
        (root, vault)
    }

    #[test]
    fn scans_notes_and_skips_binary_and_hidden() {
        let (root, vault) = temp_vault(&[
            ("a.md", "# a"),
            ("docs/b.markdown", "# b"),
            ("notes/c.txt", "c"),
            ("img/photo.png", "x"),
            (".hidden/d.md", "# d"),
            ("node_modules/e.md", "# e"),
        ]);
        let paths: Vec<&str> = vault.files().iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["a.md", "docs/b.markdown", "notes/c.txt"]);
        assert_eq!(vault.notes().count(), 2);
        assert_eq!(
            vault.directories(),
            vec!["docs".to_string(), "notes".to_string()]
        );
        assert_eq!(vault.name(), root.file_name().unwrap().to_string_lossy());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn reads_utf8_and_rejects_binary() {
        let (root, vault) = temp_vault(&[("a.md", "\u{feff}正文"), ("bad.md", "x")]);
        assert_eq!(vault.read_text("a.md").unwrap(), "正文");
        std::fs::write(root.join("bad.md"), [0xff, 0xfe, 0x00]).unwrap();
        assert!(vault.read_text("bad.md").is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn meta_dir_lives_under_root() {
        let (root, vault) = temp_vault(&[("a.md", "")]);
        assert_eq!(vault.meta_dir(), root.join(INIMARK_DIR));
        let _ = std::fs::remove_dir_all(root);
    }
}
