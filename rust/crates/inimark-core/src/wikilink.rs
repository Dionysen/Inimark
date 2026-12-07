//! Obsidian 风格双链：解析、库级链接索引（出链 / 回链 / 按名解析）。
//!
//! 语法与 Web 版一致：
//!
//! ```text
//! [[笔记]]
//! [[笔记|别名]]
//! [[笔记#标题]]
//! [[笔记#标题|别名]]
//! ![[嵌入笔记或图片]]
//! ```
//!
//! 解析器按字节遍历并保证返回的偏移是字符边界，不依赖正则库。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::util::{self, normalize_slashes};

/// 一条双链（或嵌入）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiLink {
    /// 原始文本，含 `[[...]]` 或 `![[...]]`。
    pub raw: String,
    /// 去掉扩展名的目标笔记名（可能带目录）。
    pub target: String,
    /// `#` 之后的标题锚点。
    pub heading: Option<String>,
    /// `|` 之后的显示文案。
    pub alias: Option<String>,
    /// 是否为 `![[...]]` 嵌入。
    pub embed: bool,
    /// 在源文本中的字节起始偏移。
    pub start: usize,
    /// 在源文本中的字节结束偏移（不含）。
    pub end: usize,
}

impl WikiLink {
    /// 显示文案：优先别名，其次目标名；带标题时附在名字后面。
    pub fn display_text(&self) -> String {
        if let Some(alias) = &self.alias {
            return alias.clone();
        }
        match &self.heading {
            Some(heading) => format!("{} › {}", self.target, heading),
            None => self.target.clone(),
        }
    }

    /// 目标是否为图片文件（`![[photo.png]]`）。
    pub fn is_image_target(&self) -> bool {
        util::is_image_path(&self.target)
    }
}

/// 解析文本中的全部双链。
///
/// 跳过行内代码与围栏代码块里的 `[[…]]`，避免代码样例被误判为链接。
pub fn parse_wiki_links(source: &str) -> Vec<WikiLink> {
    let bytes = source.as_bytes();
    let mut links = Vec::new();
    let mut index = 0usize;
    let mut fence: Option<u8> = None;

    while index < bytes.len() {
        let at_line_start = index == 0 || bytes[index - 1] == b'\n';
        if at_line_start {
            let line_end = source[index..]
                .find('\n')
                .map(|offset| index + offset)
                .unwrap_or(bytes.len());
            let line = &source[index..line_end];
            let trimmed = line.trim_start();
            let fence_byte = trimmed.as_bytes().first().copied();
            let is_fence = matches!(fence_byte, Some(b'`') | Some(b'~'))
                && trimmed.len() >= 3
                && trimmed
                    .as_bytes()
                    .iter()
                    .take(3)
                    .all(|b| Some(*b) == fence_byte);
            if is_fence {
                let marker = fence_byte.unwrap();
                fence = match fence {
                    Some(open) if open == marker => None,
                    Some(open) => Some(open),
                    None => Some(marker),
                };
                index = line_end.min(bytes.len());
                if index < bytes.len() {
                    index += 1;
                }
                continue;
            }
            if fence.is_some() {
                index = line_end.min(bytes.len());
                if index < bytes.len() {
                    index += 1;
                }
                continue;
            }
        }

        if bytes[index] == b'`' {
            let mut run = 0;
            while index + run < bytes.len() && bytes[index + run] == b'`' {
                run += 1;
            }
            let needle = "`".repeat(run);
            if let Some(found) = source[index + run..].find(&needle) {
                index = index + run + found + run;
            } else {
                index += run;
            }
            continue;
        }

        let embed = bytes[index] == b'!';
        let open = if embed { index + 1 } else { index };
        if open + 1 < bytes.len()
            && bytes[open] == b'['
            && bytes[open + 1] == b'['
            && let Some(close) = find_link_close(bytes, open + 2)
        {
            let inner = &source[open + 2..close];
            links.push(build_link(source, index, close + 2, inner, embed));
            index = close + 2;
            continue;
        }
        index += 1;
    }

    links
}

/// 找到 `]]` 的起始位置；遇到换行视为不闭合（双链不跨行）。
fn find_link_close(bytes: &[u8], from: usize) -> Option<usize> {
    let mut index = from;
    while index + 1 < bytes.len() {
        match bytes[index] {
            b'\n' => return None,
            b']' if bytes[index + 1] == b']' => return Some(index),
            _ => index += 1,
        }
    }
    None
}

fn build_link(source: &str, start: usize, end: usize, inner: &str, embed: bool) -> WikiLink {
    let (target_part, alias) = match inner.split_once('|') {
        Some((left, right)) => {
            let alias = right.trim();
            (left, (!alias.is_empty()).then(|| alias.to_string()))
        }
        None => (inner, None),
    };
    let (target, heading) = match target_part.split_once('#') {
        Some((left, right)) => {
            let heading = right.trim();
            (left, (!heading.is_empty()).then(|| heading.to_string()))
        }
        None => (target_part, None),
    };
    WikiLink {
        raw: source[start..end].to_string(),
        target: target.trim().to_string(),
        heading,
        alias,
        embed,
        start,
        end,
    }
}

/// 库级链接索引：文件名解析表 + 每个文件的出链 / 回链。
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LinkIndex {
    /// 笔记名（不含扩展名、`/` 分隔）→ 库内相对路径；重名时偏好更浅的路径。
    pub by_name: BTreeMap<String, String>,
    /// 文件名（含扩展名、小写）→ 库内相对路径，用于解析 `![[photo.png]]`。
    pub by_file_name: BTreeMap<String, String>,
    /// 文件 → 出链目标（已解析为库内路径，未解析的保留原目标名）。
    pub outlinks: BTreeMap<String, Vec<LinkTarget>>,
    /// 文件 → 指向它的文件列表（按名去重）。
    pub backlinks: BTreeMap<String, BTreeSet<String>>,
}

/// 出链目标：解析成功时有 `path`，失败时只有 `name`（用于标记坏链）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkTarget {
    pub name: String,
    pub path: Option<String>,
    pub heading: Option<String>,
    pub embed: bool,
}

impl LinkIndex {
    /// 清空索引，准备重建。
    pub fn clear(&mut self) {
        self.by_name.clear();
        self.by_file_name.clear();
        self.outlinks.clear();
        self.backlinks.clear();
    }

    /// 登记库内文件，使 `[[名字]]` 与 `![[文件名]]` 可解析。
    ///
    /// 重名时保留路径更浅（段数更少、长度更短）的那个，与 Web 版一致。
    pub fn register_file(&mut self, relative_path: &str) {
        let path = normalize_slashes(relative_path);
        let note_name = util::path_to_note_name(&path);
        insert_prefer_shallow(&mut self.by_name, note_name, path.clone());

        let file_name = util::file_name_of(&path).to_ascii_lowercase();
        insert_prefer_shallow(&mut self.by_file_name, file_name, path);
    }

    /// 解析一个目标名：支持带目录的完整笔记名、裸文件名与带扩展名的文件名。
    pub fn resolve(&self, target: &str) -> Option<String> {
        let target = normalize_slashes(target.trim());
        if target.is_empty() {
            return None;
        }
        if let Some(path) = self.by_name.get(&target) {
            return Some(path.clone());
        }
        let lower = target.to_ascii_lowercase();
        if let Some(path) = self.by_file_name.get(&lower) {
            return Some(path.clone());
        }
        let suffix = format!("/{target}");
        self.by_name
            .iter()
            .find(|(name, _)| name.ends_with(&suffix))
            .map(|(_, path)| path.clone())
    }

    /// 记录一个文件的出链，同时回填回链。
    ///
    /// 重建时必须先把旧回链摘掉，否则删掉一个链接后回链会残留。
    pub fn set_file_links(&mut self, relative_path: &str, source: &str) {
        let path = normalize_slashes(relative_path);
        self.remove_outlinks(&path);

        let mut targets = Vec::new();
        for link in parse_wiki_links(source) {
            if link.target.is_empty() {
                continue;
            }
            let resolved = self.resolve(&link.target);
            if let Some(target) = &resolved {
                self.backlinks
                    .entry(target.clone())
                    .or_default()
                    .insert(path.clone());
            }
            targets.push(LinkTarget {
                name: link.target.clone(),
                path: resolved,
                heading: link.heading.clone(),
                embed: link.embed,
            });
        }

        if targets.is_empty() {
            self.outlinks.remove(&path);
        } else {
            self.outlinks.insert(path, targets);
        }
    }

    /// 摘掉一个文件已有的出链与对应回链。
    pub fn remove_outlinks(&mut self, relative_path: &str) {
        let path = normalize_slashes(relative_path);
        if let Some(previous) = self.outlinks.remove(&path) {
            for target in previous {
                let Some(target_path) = target.path else {
                    continue;
                };
                if let Some(set) = self.backlinks.get_mut(&target_path) {
                    set.remove(&path);
                    if set.is_empty() {
                        self.backlinks.remove(&target_path);
                    }
                }
            }
        }
    }

    /// 文件被删除时清掉它的所有痕迹。
    pub fn remove_file(&mut self, relative_path: &str) {
        let path = normalize_slashes(relative_path);
        self.remove_outlinks(&path);
        self.backlinks.remove(&path);
        let note_name = util::path_to_note_name(&path);
        if self.by_name.get(&note_name).map(String::as_str) == Some(path.as_str()) {
            self.by_name.remove(&note_name);
        }
        let file_name = util::file_name_of(&path).to_ascii_lowercase();
        if self.by_file_name.get(&file_name).map(String::as_str) == Some(path.as_str()) {
            self.by_file_name.remove(&file_name);
        }
        // 出链 map 里若曾有空记录也清掉。
        self.outlinks.remove(&path);
    }

    /// 重命名 / 移动后同步索引里的路径（不改写其它文件的链接文本）。
    pub fn rename_file(&mut self, from: &str, to: &str) {
        let from = normalize_slashes(from);
        let to = normalize_slashes(to);

        // 先把“指向旧路径的回链集合”取出来：`remove_file`
        // 会把它一并清掉，之后就无法继承给新路径。
        let incoming = self.backlinks.remove(&from).unwrap_or_default();
        self.remove_file(&from);
        self.register_file(&to);

        // 把其它文件指向旧路径的出链改指新路径。
        for targets in self.outlinks.values_mut() {
            for target in targets.iter_mut() {
                if target.path.as_deref() == Some(from.as_str()) {
                    target.path = Some(to.clone());
                }
            }
        }

        if !incoming.is_empty() {
            let entry = self.backlinks.entry(to).or_default();
            for source in incoming {
                entry.insert(source);
            }
        }
    }

    /// 某个文件的出链列表。
    pub fn outlinks_of(&self, relative_path: &str) -> &[LinkTarget] {
        self.outlinks
            .get(&normalize_slashes(relative_path))
            .map(|targets| targets.as_slice())
            .unwrap_or(&[])
    }

    /// 指向某个文件的所有文件（排序后返回，界面列表稳定）。
    pub fn backlinks_of(&self, relative_path: &str) -> Vec<String> {
        self.backlinks
            .get(&normalize_slashes(relative_path))
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// 未解析的出链（坏链）目标名。
    pub fn unresolved_outlinks(&self, relative_path: &str) -> Vec<String> {
        self.outlinks_of(relative_path)
            .iter()
            .filter(|target| target.path.is_none())
            .map(|target| target.name.clone())
            .collect()
    }
}

fn insert_prefer_shallow(map: &mut BTreeMap<String, String>, key: String, path: String) {
    match map.get(&key) {
        Some(existing) if score(existing) <= score(&path) => {}
        _ => {
            map.insert(key, path);
        }
    }
}

fn score(path: &str) -> (usize, usize) {
    (path.matches('/').count(), path.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_target_heading_alias_and_embed() {
        let links = parse_wiki_links("看 [[欢迎]] 与 [[语法#表格|跳到表格]] 和 ![[卡片]]");
        assert_eq!(links.len(), 3);
        assert_eq!(links[0].target, "欢迎");
        assert_eq!(links[1].target, "语法");
        assert_eq!(links[1].heading.as_deref(), Some("表格"));
        assert_eq!(links[1].alias.as_deref(), Some("跳到表格"));
        assert!(links[2].embed);
        assert_eq!(links[2].display_text(), "卡片");
    }

    #[test]
    fn ignores_links_inside_code() {
        let source = "`[[行内]]`\n\n```md\n[[围栏]]\n```\n\n[[真实]]\n";
        let links = parse_wiki_links(source);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].target, "真实");
    }

    #[test]
    fn unclosed_link_is_ignored() {
        let links = parse_wiki_links("[[未闭合\n[[x]]");
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].target, "x");
    }

    #[test]
    fn index_resolves_backlinks_and_removes_stale_ones() {
        let mut index = LinkIndex::default();
        index.register_file("a.md");
        index.register_file("zh/b.md");
        index.set_file_links("a.md", "[[b]]");
        assert_eq!(
            index.outlinks_of("a.md")[0].path.as_deref(),
            Some("zh/b.md")
        );
        assert_eq!(index.backlinks_of("zh/b.md"), vec!["a.md".to_string()]);

        index.set_file_links("a.md", "没有链接");
        assert!(index.backlinks_of("zh/b.md").is_empty());
    }

    #[test]
    fn rename_moves_outlinks_and_backlinks() {
        let mut index = LinkIndex::default();
        index.register_file("a.md");
        index.register_file("b.md");
        index.set_file_links("a.md", "[[b]]");
        index.rename_file("b.md", "c.md");
        assert_eq!(index.outlinks_of("a.md")[0].path.as_deref(), Some("c.md"));
        assert_eq!(index.backlinks_of("c.md"), vec!["a.md".to_string()]);
        assert!(index.backlinks_of("b.md").is_empty());
    }

    #[test]
    fn unresolved_links_are_reported() {
        let mut index = LinkIndex::default();
        index.register_file("a.md");
        index.set_file_links("a.md", "[[不存在]]");
        assert_eq!(
            index.unresolved_outlinks("a.md"),
            vec!["不存在".to_string()]
        );
    }

    #[test]
    fn duplicate_names_prefer_shallower_path() {
        let mut index = LinkIndex::default();
        index.register_file("deep/dir/note.md");
        index.register_file("note.md");
        assert_eq!(index.resolve("note").as_deref(), Some("note.md"));
    }
}
