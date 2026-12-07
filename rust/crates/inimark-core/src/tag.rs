//! 标签：行内 `#tag` 与 front matter `tags:` 的抽取，以及库级标签索引。
//!
//! 与 Web 版 `tag-parse.ts` 同一套语义：
//!
//! - 标签必须出现在文本开头或空白之后（`的#define` 不是标签）；
//! - `#` 后紧跟空格视为标题，不是标签；
//! - 标签体允许字母、数字、`_`、`-`、`/`（嵌套）与中文；
//! - 双链 `[[note#heading]]` 里的 `#` 不当作标签。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::frontmatter;
use crate::util::normalize_slashes;

/// 标签条目：名字 + 包含它的笔记（用于侧栏频次与子列表）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagEntry {
    /// 标签名，不含 `#`，可能包含 `/`。
    pub name: String,
    /// 包含该标签的笔记路径列表（已排序）。
    pub files: Vec<String>,
}

impl TagEntry {
    /// 出现次数（包含该标签的笔记数）。
    pub fn count(&self) -> usize {
        self.files.len()
    }

    /// 是否为嵌套标签的父级（存在 `name/子项`）。
    pub fn is_nested(&self, child: &str) -> bool {
        child
            .strip_prefix(&self.name)
            .is_some_and(|rest| rest.starts_with('/'))
    }
}

/// 判断标签体是否合法（不含 `#`）。
pub fn is_valid_tag_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut last_was_separator = true;
    for ch in name.chars() {
        let allowed = ch.is_alphanumeric() || ch == '_' || ch == '-' || ch == '/';
        if !allowed {
            return false;
        }
        if ch == '/' {
            if last_was_separator {
                return false;
            }
            last_was_separator = true;
        } else {
            last_was_separator = false;
        }
    }
    !last_was_separator
}

/// 扫描纯文本中的标签位置。
///
/// 返回 `(name, byte_start, byte_end)`；`consumed` 可跳过已被高优先级语义
/// （代码、双链）占用的字节区间。
pub fn scan_tags(text: &str, consumed: Option<&[bool]>) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut index = 0usize;

    while index < bytes.len() {
        if bytes[index] != b'#' {
            index += 1;
            continue;
        }
        // 必须位于文本开头或空白之后。
        if index > 0 {
            let prev = text[..index].chars().next_back();
            if !prev.is_some_and(char::is_whitespace) {
                index += 1;
                continue;
            }
        }

        let body_start = index + 1;
        let mut end = body_start;
        for (offset, ch) in text[body_start..].char_indices() {
            let allowed = ch.is_alphanumeric() || ch == '_' || ch == '-' || ch == '/';
            if !allowed {
                break;
            }
            end = body_start + offset + ch.len_utf8();
        }

        if end == body_start {
            index += 1;
            continue;
        }

        let name = &text[body_start..end];
        if !is_valid_tag_name(name) {
            index = end;
            continue;
        }

        let blocked = consumed.is_some_and(|flags| {
            flags
                .get(index..end)
                .is_some_and(|slice| slice.iter().any(|flag| *flag))
        });
        if blocked {
            index = end;
            continue;
        }

        out.push((name.to_string(), index, end));
        index = end;
    }

    out
}

/// 从 Markdown 全文抽取标签：行内标签 + front matter 标签，去重。
pub fn collect_tags_from_markdown(markdown: &str) -> Vec<String> {
    let (front_matter, content_start) = frontmatter::split_frontmatter(markdown);
    let mut tags: BTreeSet<String> = BTreeSet::new();

    if let Some(front_matter) = front_matter {
        for raw in frontmatter::tag_fields(front_matter) {
            let name = raw.trim().trim_start_matches('#').trim();
            if is_valid_tag_name(name) {
                tags.insert(name.to_string());
            }
        }
    }

    let content = &markdown[content_start..];
    let consumed = wiki_link_mask(content);
    for (name, _, _) in scan_tags(content, Some(&consumed)) {
        tags.insert(name);
    }

    tags.into_iter().collect()
}

/// 标记双链区间，避免把 `[[note#heading]]` 的 `#heading` 当作标签。
fn wiki_link_mask(content: &str) -> Vec<bool> {
    let mut mask = vec![false; content.len()];
    for link in crate::wikilink::parse_wiki_links(content) {
        if let Some(slice) = mask.get_mut(link.start..link.end) {
            slice.fill(true);
        }
    }
    mask
}

/// 库级标签索引：标签 ↔ 笔记双向映射。
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TagIndex {
    /// 标签 → 笔记路径集合。
    pub tag_to_files: BTreeMap<String, BTreeSet<String>>,
    /// 笔记路径 → 标签集合。
    pub file_to_tags: BTreeMap<String, BTreeSet<String>>,
}

impl TagIndex {
    /// 清空索引。
    pub fn clear(&mut self) {
        self.tag_to_files.clear();
        self.file_to_tags.clear();
    }

    /// 设置某个笔记的标签集合（内容未变化时无副作用）。
    pub fn set_file_tags<I, S>(&mut self, relative_path: &str, tags: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let path = normalize_slashes(relative_path);
        let next: BTreeSet<String> = tags.into_iter().map(Into::into).collect();

        let previous = self.file_to_tags.get(&path).cloned().unwrap_or_default();
        if previous == next {
            return;
        }

        for tag in previous.difference(&next) {
            if let Some(files) = self.tag_to_files.get_mut(tag) {
                files.remove(&path);
                if files.is_empty() {
                    self.tag_to_files.remove(tag);
                }
            }
        }
        for tag in next.iter() {
            self.tag_to_files
                .entry(tag.clone())
                .or_default()
                .insert(path.clone());
        }

        if next.is_empty() {
            self.file_to_tags.remove(&path);
        } else {
            self.file_to_tags.insert(path, next);
        }
    }

    /// 按 Markdown 内容更新某笔记的标签。
    pub fn set_file_content(&mut self, relative_path: &str, markdown: &str) {
        let tags = collect_tags_from_markdown(markdown);
        self.set_file_tags(relative_path, tags);
    }

    /// 笔记被删除或移走后移除它的所有标签。
    pub fn remove_file(&mut self, relative_path: &str) {
        let path = normalize_slashes(relative_path);
        let Some(tags) = self.file_to_tags.remove(&path) else {
            return;
        };
        for tag in tags {
            if let Some(files) = self.tag_to_files.get_mut(&tag) {
                files.remove(&path);
                if files.is_empty() {
                    self.tag_to_files.remove(&tag);
                }
            }
        }
    }

    /// 笔记改名 / 移动时同步路径。
    pub fn rename_file(&mut self, from: &str, to: &str) {
        let from = normalize_slashes(from);
        let Some(tags) = self.file_to_tags.remove(&from) else {
            return;
        };
        for tag in &tags {
            if let Some(files) = self.tag_to_files.get_mut(tag) {
                files.remove(&from);
            }
        }
        self.set_file_tags(to, tags);
    }

    /// 某个笔记的标签（排序后）。
    pub fn tags_of(&self, relative_path: &str) -> Vec<String> {
        self.file_to_tags
            .get(&normalize_slashes(relative_path))
            .map(|tags| tags.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// 包含某个标签的笔记（排序后）。
    pub fn files_with_tag(&self, tag: &str) -> Vec<String> {
        self.tag_to_files
            .get(tag.trim_start_matches('#'))
            .map(|files| files.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// 全部标签条目，按给定排序输出。
    pub fn entries(&self, sort: TagSort) -> Vec<TagEntry> {
        let mut entries: Vec<TagEntry> = self
            .tag_to_files
            .iter()
            .map(|(name, files)| TagEntry {
                name: name.clone(),
                files: files.iter().cloned().collect(),
            })
            .collect();
        match sort {
            TagSort::NameAsc => entries.sort_by(|a, b| a.name.cmp(&b.name)),
            TagSort::NameDesc => entries.sort_by(|a, b| b.name.cmp(&a.name)),
            TagSort::CountAsc => {
                entries.sort_by(|a, b| a.count().cmp(&b.count()).then(a.name.cmp(&b.name)))
            }
            TagSort::CountDesc => {
                entries.sort_by(|a, b| b.count().cmp(&a.count()).then(a.name.cmp(&b.name)))
            }
        }
        entries
    }

    /// 按标签名或笔记名过滤（侧栏标签面板的搜索框）。
    pub fn filter(&self, query: &str) -> Vec<TagEntry> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return self.entries(TagSort::NameAsc);
        }
        self.entries(TagSort::NameAsc)
            .into_iter()
            .filter(|entry| {
                entry.name.to_lowercase().contains(&needle)
                    || entry
                        .files
                        .iter()
                        .any(|file| file.to_lowercase().contains(&needle))
            })
            .collect()
    }
}

/// 标签排序方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TagSort {
    /// 名称升序。
    #[default]
    NameAsc,
    /// 名称降序。
    NameDesc,
    /// 频次升序。
    CountAsc,
    /// 频次降序。
    CountDesc,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_tags_need_leading_whitespace() {
        let source = "#标签 开头\n中间#define 不算\n前 #分类/子项";
        let tags = collect_tags_from_markdown(source);
        assert_eq!(tags, vec!["分类/子项".to_string(), "标签".to_string()]);
    }

    #[test]
    fn heading_is_not_a_tag() {
        assert!(collect_tags_from_markdown("# 一级标题\n## 二级").is_empty());
    }

    #[test]
    fn frontmatter_and_inline_tags_are_merged() {
        let md = "---\ntags: [alpha, beta/child]\n---\n正文 #gamma\n";
        assert_eq!(
            collect_tags_from_markdown(md),
            vec![
                "alpha".to_string(),
                "beta/child".to_string(),
                "gamma".to_string()
            ]
        );
    }

    #[test]
    fn wiki_link_heading_is_not_a_tag() {
        assert!(collect_tags_from_markdown("[[笔记#不是标签]]").is_empty());
    }

    #[test]
    fn index_tracks_counts_and_removals() {
        let mut index = TagIndex::default();
        index.set_file_tags("a.md", ["x", "y"]);
        index.set_file_tags("b.md", ["x"]);
        assert_eq!(index.files_with_tag("x").len(), 2);
        assert_eq!(index.entries(TagSort::CountDesc)[0].name, "x");

        index.set_file_tags("a.md", ["y"]);
        assert_eq!(index.files_with_tag("x"), vec!["b.md".to_string()]);

        index.remove_file("b.md");
        assert!(index.files_with_tag("x").is_empty());
    }

    #[test]
    fn rename_moves_tags() {
        let mut index = TagIndex::default();
        index.set_file_tags("old.md", ["t"]);
        index.rename_file("old.md", "new.md");
        assert_eq!(index.tags_of("new.md"), vec!["t".to_string()]);
        assert!(index.tags_of("old.md").is_empty());
        assert_eq!(index.files_with_tag("t"), vec!["new.md".to_string()]);
    }

    #[test]
    fn filter_matches_tag_or_note_name() {
        let mut index = TagIndex::default();
        index.set_file_tags("docs/欢迎.md", ["roadmap"]);
        assert_eq!(index.filter("road").len(), 1);
        assert_eq!(index.filter("欢迎").len(), 1);
        assert!(index.filter("missing").is_empty());
    }
}
