//! 库内搜索：按文件名与内容做不区分大小写的子串匹配，带行号与上下文预览。
//!
//! 这是“跨文件搜索”，与编辑器内的 `Ctrl+F`（单文档、支持正则）是两回事：
//! 库级搜索追求快与可扫视，因此只做子串匹配，不解析正则。

use serde::{Deserialize, Serialize};

use crate::vault::Vault;

/// 搜索选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchOptions {
    /// 是否区分大小写。
    pub case_sensitive: bool,
    /// 是否要求全词匹配。
    pub whole_word: bool,
    /// 最多返回多少条命中（默认 500，与 Web 版一致）。
    pub max_hits: usize,
    /// 命中预览在匹配之前保留的字符数。
    pub preview_before: usize,
    /// 命中预览在匹配之后保留的字符数。
    pub preview_after: usize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            case_sensitive: false,
            whole_word: false,
            max_hits: 500,
            preview_before: 32,
            preview_after: 120,
        }
    }
}

/// 一条命中（文件名命中时 `line` 为 0）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    /// 库内相对路径。
    pub path: String,
    /// 行号（1 起）；文件名命中时为 0。
    pub line: usize,
    /// 截取的上下文，已去掉换行。
    pub preview: String,
    /// 匹配在 `preview` 中的字符起始位置。
    pub match_start: usize,
    /// 匹配在 `preview` 中的字符结束位置。
    pub match_end: usize,
}

/// 一次搜索的结果。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchResult {
    pub hits: Vec<SearchHit>,
    /// 因上限被截断时置位，界面应提示“结果过多”。
    pub truncated: bool,
    /// 已扫描的笔记数。
    pub scanned: usize,
}

impl SearchResult {
    /// 是否无命中。
    pub fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }
}

/// 在库内搜索。
///
/// 先扫文件名（命中会排在前面），再扫内容；遇到上限立即停止并标记截断。
pub fn search_vault(vault: &Vault, query: &str, options: &SearchOptions) -> SearchResult {
    let needle = query.trim();
    if needle.is_empty() {
        return SearchResult::default();
    }

    let matcher = Matcher::new(needle, options);
    let mut result = SearchResult::default();

    for file in vault.notes() {
        if result.hits.len() >= options.max_hits {
            result.truncated = true;
            break;
        }

        if let Some((start, end)) = matcher.find_in(file.file_name()) {
            result.hits.push(SearchHit {
                path: file.path.clone(),
                line: 0,
                preview: file.file_name().to_string(),
                match_start: file.file_name()[..start].chars().count(),
                match_end: file.file_name()[..end].chars().count(),
            });
        }

        let Ok(text) = vault.read_text(&file.path) else {
            continue;
        };
        result.scanned += 1;

        for (line_index, line) in text.lines().enumerate() {
            if result.hits.len() >= options.max_hits {
                result.truncated = true;
                break;
            }
            let Some((start, end)) = matcher.find_in(line) else {
                continue;
            };
            let preview = build_preview(line, start, end, options);
            result.hits.push(SearchHit {
                path: file.path.clone(),
                line: line_index + 1,
                preview: preview.text,
                match_start: preview.match_start,
                match_end: preview.match_end,
            });
        }

        if result.truncated {
            break;
        }
    }

    result
}

/// 快速打开：只按文件名模糊匹配，返回按相关度排序的候选。
pub fn quick_open(vault: &Vault, query: &str, limit: usize) -> Vec<String> {
    let needle = query.trim().to_lowercase();
    let mut scored: Vec<(i64, String)> = Vec::new();

    for file in vault.notes() {
        if needle.is_empty() {
            scored.push((0, file.path.clone()));
            continue;
        }
        let name = file.file_name().to_lowercase();
        let stem = file.file_stem().to_lowercase();
        let path = file.path.to_lowercase();

        let score = if stem == needle {
            1000
        } else if stem.starts_with(&needle) {
            900
        } else if stem.contains(&needle) {
            800
        } else if name.contains(&needle) {
            700
        } else if is_subsequence(&needle, &stem) {
            500
        } else if path.contains(&needle) {
            300
        } else {
            continue;
        };
        // 同等分数下偏好更浅的路径。
        scored.push((score - path.matches('/').count() as i64, file.path.clone()));
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, path)| path)
        .collect()
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut chars = haystack.chars();
    needle.chars().all(|want| chars.any(|have| have == want))
}

struct Preview {
    text: String,
    match_start: usize,
    match_end: usize,
}

fn build_preview(line: &str, start: usize, end: usize, options: &SearchOptions) -> Preview {
    let chars: Vec<char> = line.chars().collect();
    let start_char = line[..start].chars().count();
    let end_char = start_char + line[start..end].chars().count();

    let from = start_char.saturating_sub(options.preview_before);
    let to = (end_char + options.preview_after).min(chars.len());
    let mut text: String = chars[from..to].iter().collect();
    let mut match_start = start_char - from;
    if from > 0 {
        text.insert(0, '…');
        match_start += 1;
    }
    if to < chars.len() {
        text.push('…');
    }

    Preview {
        text,
        match_start,
        match_end: match_start + (end_char - start_char),
    }
}

/// 大小写折叠后的匹配器。
///
/// `to_lowercase` 可能把少数字符展开成多个字符（如 `İ` → `i` + 组合点），
/// 因此折叠时同时记录每个折叠字节所属**原字符**的起止位置，
/// 命中后才能准确切回原文区间。
struct Matcher {
    needle: String,
    case_sensitive: bool,
    whole_word: bool,
}

impl Matcher {
    fn new(needle: &str, options: &SearchOptions) -> Self {
        Self {
            needle: if options.case_sensitive {
                needle.to_string()
            } else {
                needle.to_lowercase()
            },
            case_sensitive: options.case_sensitive,
            whole_word: options.whole_word,
        }
    }

    /// 在单行文本中找第一处匹配，返回原串的字节区间。
    fn find_in(&self, haystack: &str) -> Option<(usize, usize)> {
        if self.case_sensitive {
            return self.find_direct(haystack);
        }

        let mut folded = String::with_capacity(haystack.len());
        let mut starts: Vec<usize> = Vec::with_capacity(haystack.len());
        let mut ends: Vec<usize> = Vec::with_capacity(haystack.len());
        for (offset, ch) in haystack.char_indices() {
            let char_end = offset + ch.len_utf8();
            for low in ch.to_lowercase() {
                let before = folded.len();
                folded.push(low);
                for _ in before..folded.len() {
                    starts.push(offset);
                    ends.push(char_end);
                }
            }
        }

        let mut search_from = 0usize;
        while let Some(found) = folded[search_from..].find(&self.needle) {
            let start = search_from + found;
            let end = start + self.needle.len();
            if end == 0 || end > starts.len() {
                return None;
            }
            let orig_start = starts[start];
            let orig_end = ends[end - 1];
            if self.whole_word && !is_word_boundary(haystack, orig_start, orig_end) {
                search_from = end;
                continue;
            }
            return Some((orig_start, orig_end));
        }
        None
    }

    fn find_direct(&self, haystack: &str) -> Option<(usize, usize)> {
        let mut search_from = 0usize;
        while let Some(found) = haystack[search_from..].find(&self.needle) {
            let start = search_from + found;
            let end = start + self.needle.len();
            if self.whole_word && !is_word_boundary(haystack, start, end) {
                search_from = end;
                continue;
            }
            return Some((start, end));
        }
        None
    }
}

/// 全词匹配的边界判断：两侧都不能紧邻字母 / 数字 / 下划线。
fn is_word_boundary(text: &str, start: usize, end: usize) -> bool {
    let before_ok = text[..start]
        .chars()
        .next_back()
        .is_none_or(|ch| !is_word_char(ch));
    let after_ok = text[end..]
        .chars()
        .next()
        .is_none_or(|ch| !is_word_char(ch));
    before_ok && after_ok
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault_with(files: &[(&str, &str)]) -> (std::path::PathBuf, Vault) {
        let root = std::env::temp_dir().join(format!(
            "inimark-search-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for (relative, content) in files {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
        }
        std::fs::create_dir_all(&root).unwrap();
        let vault = Vault::open(&root).unwrap();
        (root, vault)
    }

    #[test]
    fn finds_content_hits_with_line_numbers() {
        let (root, vault) = vault_with(&[("a.md", "第一行\n包含 Needle 的行\n")]);
        let result = search_vault(&vault, "needle", &SearchOptions::default());
        assert_eq!(result.hits.len(), 1);
        assert_eq!(result.hits[0].line, 2);
        let hit = &result.hits[0];
        let chars: Vec<char> = hit.preview.chars().collect();
        let matched: String = chars[hit.match_start..hit.match_end].iter().collect();
        assert_eq!(matched, "Needle");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn filename_hits_come_first_with_line_zero() {
        let (root, vault) = vault_with(&[("needle.md", "无内容命中")]);
        let result = search_vault(&vault, "needle", &SearchOptions::default());
        assert_eq!(result.hits[0].line, 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn case_sensitive_and_whole_word_options() {
        let (root, vault) = vault_with(&[("a.md", "Needle needle needles")]);
        let options = SearchOptions {
            case_sensitive: true,
            ..Default::default()
        };
        assert_eq!(search_vault(&vault, "Needle", &options).hits.len(), 1);

        let options = SearchOptions {
            whole_word: true,
            ..Default::default()
        };
        assert_eq!(search_vault(&vault, "needle", &options).hits.len(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn truncates_at_max_hits() {
        let (root, vault) = vault_with(&[("a.md", "x\nx\nx\nx\nx\n")]);
        let options = SearchOptions {
            max_hits: 2,
            ..Default::default()
        };
        let result = search_vault(&vault, "x", &options);
        assert_eq!(result.hits.len(), 2);
        assert!(result.truncated);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn handles_lowercase_expanding_characters() {
        let matcher = Matcher::new("i", &SearchOptions::default());
        // 土耳其大写 I 带点：小写后字节数变化，命中区间必须仍落在原字符上。
        let haystack = "İstanbul";
        let (start, end) = matcher.find_in(haystack).unwrap();
        assert!(haystack.is_char_boundary(start));
        assert!(haystack.is_char_boundary(end));
        assert_eq!(&haystack[start..end], "İ");
    }

    #[test]
    fn quick_open_prefers_exact_stem_then_shallower_path() {
        let (root, vault) =
            vault_with(&[("a/note.md", ""), ("note-long.md", ""), ("other.md", "")]);
        let results = quick_open(&vault, "note", 10);
        // 精确命中文件名主干优先，其次才是前缀命中。
        assert_eq!(results[0], "a/note.md");
        assert_eq!(results[1], "note-long.md");
        let _ = std::fs::remove_dir_all(root);
    }
}
