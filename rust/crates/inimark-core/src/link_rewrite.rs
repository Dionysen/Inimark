//! 重命名 / 移动后改写其它笔记正文里的 `[[wikilinks]]`。
//!
//! 纯逻辑：不读盘、不写盘。匹配规则对齐 Web `rewriteWikiLinksBatch` 的 note-name
//! 前缀替换，但通过 [`parse_wiki_links`] 跳过代码块（比 Web 正则更稳）。

use std::collections::{BTreeMap, BTreeSet};

use crate::util::{normalize_slashes, path_to_note_name};
use crate::wikilink::{LinkIndex, WikiLink, parse_wiki_links};

/// 一次路径重命名 / 移动。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathRename {
    pub from: String,
    pub to: String,
}

impl PathRename {
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            from: normalize_slashes(&from.into()),
            to: normalize_slashes(&to.into()),
        }
    }
}

/// 改链影响范围与按文件的替换表（old_note → new_note）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkRewritePlan {
    pub files_count: usize,
    pub links_count: usize,
    /// 需要改写的文件（库相对路径）→ note-name 替换表。
    pub replacements_by_file: BTreeMap<String, BTreeMap<String, String>>,
}

impl LinkRewritePlan {
    pub fn is_empty(&self) -> bool {
        self.links_count == 0 || self.replacements_by_file.is_empty()
    }
}

/// 根据索引估算哪些文件、多少条链接会因 `pairs` 被改写。
///
/// 笔记名不变（仅换目录）的 pair 会跳过，与 Web 一致。
pub fn plan_wiki_link_rewrites(index: &LinkIndex, pairs: &[PathRename]) -> LinkRewritePlan {
    let mut replacements_by_file: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut links_count = 0usize;
    let mut touched_files: BTreeSet<String> = BTreeSet::new();

    for pair in pairs {
        let old_note = path_to_note_name(&pair.from);
        let new_note = path_to_note_name(&pair.to);
        if old_note == new_note || pair.from == pair.to {
            continue;
        }

        for source in index.backlinks_of(&pair.from) {
            let hits = count_outlinks_named(index, &source, &old_note);
            if hits == 0 {
                continue;
            }
            links_count += hits;
            touched_files.insert(source.clone());
            replacements_by_file
                .entry(source)
                .or_default()
                .insert(old_note.clone(), new_note.clone());
        }
    }

    LinkRewritePlan {
        files_count: touched_files.len(),
        links_count,
        replacements_by_file,
    }
}

fn count_outlinks_named(index: &LinkIndex, source: &str, old_note: &str) -> usize {
    index
        .outlinks_of(source)
        .iter()
        .filter(|target| target.name == old_note)
        .count()
}

/// 把正文里目标名为 `replacements` 键的双链改成对应新名；返回新文本与替换次数。
pub fn rewrite_wiki_link_targets(
    source: &str,
    replacements: &BTreeMap<String, String>,
) -> (String, usize) {
    if replacements.is_empty() {
        return (source.to_string(), 0);
    }

    let links = parse_wiki_links(source);
    let mut out = String::with_capacity(source.len());
    let mut last = 0usize;
    let mut count = 0usize;

    for link in links {
        let Some(new_note) = replacements.get(&link.target) else {
            continue;
        };
        if new_note == &link.target {
            continue;
        }
        out.push_str(&source[last..link.start]);
        out.push_str(&rebuild_wiki_link(&link, new_note));
        last = link.end;
        count += 1;
    }

    out.push_str(&source[last..]);
    if count == 0 {
        (source.to_string(), 0)
    } else {
        (out, count)
    }
}

fn rebuild_wiki_link(link: &WikiLink, new_target: &str) -> String {
    let mut inner = String::from(new_target);
    if let Some(heading) = &link.heading {
        inner.push('#');
        inner.push_str(heading);
    }
    if let Some(alias) = &link.alias {
        inner.push('|');
        inner.push_str(alias);
    }
    if link.embed {
        format!("![[{inner}]]")
    } else {
        format!("[[{inner}]]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index_with_link(from: &str, to: &str, body: &str) -> LinkIndex {
        let mut index = LinkIndex::default();
        index.register_file(from);
        index.register_file(to);
        index.set_file_links(from, body);
        index
    }

    #[test]
    fn plan_counts_backlinks_and_skips_same_note_name() {
        let index = index_with_link("a.md", "b.md", "见 [[b]] 与 ![[b#节|别名]]");
        let plan = plan_wiki_link_rewrites(
            &index,
            &[
                PathRename::new("b.md", "c.md"),
                PathRename::new("a.md", "notes/a.md"),
            ],
        );
        assert_eq!(plan.files_count, 1);
        assert_eq!(plan.links_count, 2);
        assert_eq!(
            plan.replacements_by_file["a.md"]
                .get("b")
                .map(String::as_str),
            Some("c")
        );
    }

    #[test]
    fn rewrite_preserves_heading_alias_and_skips_code() {
        let source = "`[[b]]`\n\n```md\n[[b]]\n```\n\n[[b#H|x]] 与 ![[b]]\n";
        let mut map = BTreeMap::new();
        map.insert("b".into(), "c".into());
        let (next, count) = rewrite_wiki_link_targets(source, &map);
        assert_eq!(count, 2);
        assert!(next.contains("[[c#H|x]]"));
        assert!(next.contains("![[c]]"));
        assert!(next.contains("`[[b]]`"));
        assert!(next.contains("```md\n[[b]]\n```"));
    }

    #[test]
    fn rewrite_noop_when_no_match() {
        let mut map = BTreeMap::new();
        map.insert("missing".into(), "other".into());
        let (next, count) = rewrite_wiki_link_targets("[[still]]", &map);
        assert_eq!(count, 0);
        assert_eq!(next, "[[still]]");
    }
}
