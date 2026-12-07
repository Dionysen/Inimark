//! 关系图谱：由链接索引派生节点 / 边，支持局部子图与颜色分组查询。
//!
//! 图只是同一份链接索引的另一个视图，不另建数据源；因此保存或修改双链后
//! 图谱跟着变化，不会和实际文件脱节。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::tag::TagIndex;
use crate::util::normalize_slashes;
use crate::wikilink::LinkIndex;

/// 图谱节点（一篇笔记）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphNode {
    /// 库内相对路径。
    pub path: String,
    /// 展示名（不含扩展名的文件名）。
    pub label: String,
    /// 出链数。
    pub out_degree: usize,
    /// 入链数。
    pub in_degree: usize,
    /// 命中的颜色分组下标（未命中为 `None`）。
    pub color_group: Option<usize>,
}

/// 图谱有向边。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GraphEdge {
    /// 源笔记路径。
    pub from: String,
    /// 目标笔记路径。
    pub to: String,
}

/// 图谱快照。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Graph {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    /// 未解析的出链：源笔记 → 目标名。
    pub unresolved: BTreeMap<String, Vec<String>>,
}

impl Graph {
    /// 从链接索引构建整库图谱。
    pub fn from_link_index(index: &LinkIndex) -> Self {
        let mut edge_set: BTreeSet<GraphEdge> = BTreeSet::new();
        let mut unresolved: BTreeMap<String, Vec<String>> = BTreeMap::new();

        for (from, targets) in &index.outlinks {
            for target in targets {
                match &target.path {
                    Some(to) => {
                        edge_set.insert(GraphEdge {
                            from: from.clone(),
                            to: to.clone(),
                        });
                    }
                    None => {
                        unresolved
                            .entry(from.clone())
                            .or_default()
                            .push(target.name.clone());
                    }
                }
            }
        }

        let edges: Vec<GraphEdge> = edge_set.into_iter().collect();
        let mut out_count: BTreeMap<&str, usize> = BTreeMap::new();
        let mut in_count: BTreeMap<&str, usize> = BTreeMap::new();
        for edge in &edges {
            *out_count.entry(edge.from.as_str()).or_default() += 1;
            *in_count.entry(edge.to.as_str()).or_default() += 1;
        }

        let nodes = index
            .by_name
            .values()
            .map(|path| GraphNode {
                label: crate::util::file_stem_of(path).to_string(),
                path: path.clone(),
                out_degree: out_count.get(path.as_str()).copied().unwrap_or(0),
                in_degree: in_count.get(path.as_str()).copied().unwrap_or(0),
                color_group: None,
            })
            .collect();

        Self {
            nodes,
            edges,
            unresolved,
        }
    }

    /// 局部子图：当前笔记 + 出链 + 回链，深度为 1。
    pub fn local_around(&self, index: &LinkIndex, relative_path: &str) -> Self {
        let center = normalize_slashes(relative_path);
        let mut keep: BTreeSet<String> = BTreeSet::new();
        keep.insert(center.clone());

        for target in index.outlinks_of(&center) {
            if let Some(path) = &target.path {
                keep.insert(path.clone());
            }
        }
        for backlink in index.backlinks_of(&center) {
            keep.insert(backlink);
        }

        self.subgraph(&keep)
    }

    /// 只保留给定节点集合及其之间的边。
    pub fn subgraph(&self, keep: &BTreeSet<String>) -> Self {
        let nodes: Vec<GraphNode> = self
            .nodes
            .iter()
            .filter(|node| keep.contains(&node.path))
            .cloned()
            .collect();
        let edges: Vec<GraphEdge> = self
            .edges
            .iter()
            .filter(|edge| keep.contains(&edge.from) && keep.contains(&edge.to))
            .cloned()
            .collect();
        let unresolved = self
            .unresolved
            .iter()
            .filter(|(from, _)| keep.contains(*from))
            .map(|(from, names)| (from.clone(), names.clone()))
            .collect();
        Self {
            nodes,
            edges,
            unresolved,
        }
    }

    /// 按颜色分组给节点上色（分组自上而下，先命中先生效）。
    pub fn apply_color_groups(&mut self, groups: &[ColorGroup], tags: Option<&TagIndex>) {
        for node in self.nodes.iter_mut() {
            node.color_group = groups
                .iter()
                .position(|group| group.matches(&node.path, tags));
        }
    }

    /// 节点数。
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// 边数。
    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    /// 孤立笔记（既无出链也无回链），用于“找孤儿”。
    pub fn orphans(&self) -> Vec<&GraphNode> {
        self.nodes
            .iter()
            .filter(|node| node.out_degree == 0 && node.in_degree == 0)
            .collect()
    }
}

/// 颜色分组：按路径 / 文件名 / 标签 / 名称匹配。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColorGroup {
    /// 是否启用（关掉的分组不参与匹配）。
    pub enabled: bool,
    /// 颜色（`#rrggbb` 等，由前端自行解释）。
    pub color: String,
    /// 匹配规则。
    pub rule: ColorGroupMatch,
}

/// 单条匹配规则。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ColorGroupMatch {
    /// 库内路径包含该串（不区分大小写）。
    Path(String),
    /// 文件名或笔记名包含该串。
    File(String),
    /// 带有该标签（支持 `inbox/later` 嵌套）。
    Tag(String),
    /// 笔记名 / 文件名包含该串。
    Name(String),
}

impl ColorGroup {
    /// 新建一个启用的分组。
    pub fn new(color: impl Into<String>, rule: ColorGroupMatch) -> Self {
        Self {
            enabled: true,
            color: color.into(),
            rule,
        }
    }

    /// 节点是否命中本分组。
    pub fn matches(&self, path: &str, tags: Option<&TagIndex>) -> bool {
        if !self.enabled {
            return false;
        }
        let path = normalize_slashes(path);
        let name = crate::util::file_stem_of(&path);
        let file_name = crate::util::file_name_of(&path);
        let contains = |needle: &str, haystack: &str| {
            !needle.trim().is_empty() && haystack.to_lowercase().contains(&needle.to_lowercase())
        };

        match &self.rule {
            ColorGroupMatch::Path(value) => contains(value, &path),
            ColorGroupMatch::File(value) => contains(value, file_name) || contains(value, name),
            ColorGroupMatch::Name(value) => contains(value, name) || contains(value, file_name),
            ColorGroupMatch::Tag(value) => {
                let wanted = value.trim().trim_start_matches('#');
                if wanted.is_empty() {
                    return false;
                }
                match tags {
                    Some(tags) => tags.tags_of(&path).iter().any(|tag| {
                        tag == wanted
                            || tag.strip_prefix(wanted).is_some_and(|r| r.starts_with('/'))
                    }),
                    None => false,
                }
            }
        }
    }
}

/// 图谱查询：空格分隔的 AND 条件，支持 `path:` / `file:` / `tag:` 与裸词。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphQuery {
    /// 原始查询串。
    pub raw: String,
    /// 拆分后的条件。
    pub terms: Vec<GraphQueryTerm>,
}

/// 单个查询条件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum GraphQueryTerm {
    Path(String),
    File(String),
    Tag(String),
    /// 裸词：匹配路径或笔记名。
    Bare(String),
    /// 可识别但不支持的操作符：永远不命中。
    Unknown {
        op: String,
        value: String,
    },
}

impl GraphQuery {
    /// 解析查询串。
    pub fn parse(query: &str) -> Self {
        let raw = query.trim().to_string();
        let mut terms = Vec::new();
        for token in raw.split_whitespace() {
            if token.is_empty() {
                continue;
            }
            if token.starts_with('[') && token.ends_with(']') && token.len() >= 2 {
                terms.push(GraphQueryTerm::Unknown {
                    op: "property".to_string(),
                    value: token[1..token.len() - 1].to_string(),
                });
                continue;
            }
            match token.split_once(':') {
                Some((op, value)) if !op.is_empty() => match op.to_ascii_lowercase().as_str() {
                    "path" => terms.push(GraphQueryTerm::Path(value.to_string())),
                    "file" => terms.push(GraphQueryTerm::File(value.to_string())),
                    "tag" => terms.push(GraphQueryTerm::Tag(value.to_string())),
                    _ => terms.push(GraphQueryTerm::Unknown {
                        op: op.to_string(),
                        value: value.to_string(),
                    }),
                },
                _ => terms.push(GraphQueryTerm::Bare(token.to_string())),
            }
        }
        Self { raw, terms }
    }

    /// 节点是否命中全部条件（空查询全命中）。
    pub fn matches(&self, path: &str, tags: Option<&TagIndex>) -> bool {
        let path = normalize_slashes(path);
        let name = crate::util::file_stem_of(&path).to_lowercase();
        let file_name = crate::util::file_name_of(&path).to_lowercase();
        let lower_path = path.to_lowercase();

        self.terms.iter().all(|term| match term {
            GraphQueryTerm::Path(value) => lower_path.contains(&value.to_lowercase()),
            GraphQueryTerm::File(value) => {
                let value = value.to_lowercase();
                file_name.contains(&value) || name.contains(&value)
            }
            GraphQueryTerm::Tag(value) => {
                let wanted = value.trim().trim_start_matches('#');
                tags.is_some_and(|tags| {
                    tags.tags_of(&path).iter().any(|tag| {
                        tag == wanted
                            || tag.strip_prefix(wanted).is_some_and(|r| r.starts_with('/'))
                    })
                })
            }
            GraphQueryTerm::Bare(value) => {
                let value = value.to_lowercase();
                lower_path.contains(&value) || name.contains(&value)
            }
            GraphQueryTerm::Unknown { .. } => false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_index() -> LinkIndex {
        let mut index = LinkIndex::default();
        index.register_file("moc.md");
        index.register_file("docs/welcome.md");
        index.register_file("orphan.md");
        index.set_file_links("moc.md", "[[welcome]] [[不存在]]");
        index.set_file_links("docs/welcome.md", "[[moc]]");
        index
    }

    #[test]
    fn builds_nodes_edges_and_unresolved() {
        let graph = Graph::from_link_index(&sample_index());
        assert_eq!(graph.node_count(), 3);
        assert_eq!(graph.edge_count(), 2);
        assert_eq!(graph.unresolved["moc.md"], vec!["不存在".to_string()]);
        assert_eq!(graph.orphans().len(), 1);
        assert_eq!(graph.orphans()[0].path, "orphan.md");
    }

    #[test]
    fn local_graph_keeps_neighbours_only() {
        let index = sample_index();
        let graph = Graph::from_link_index(&index);
        let local = graph.local_around(&index, "docs/welcome.md");
        let mut paths: Vec<&str> = local.nodes.iter().map(|n| n.path.as_str()).collect();
        paths.sort();
        assert_eq!(paths, vec!["docs/welcome.md", "moc.md"]);
        assert_eq!(local.edge_count(), 2);
    }

    #[test]
    fn color_groups_apply_top_down() {
        let index = sample_index();
        let mut tags = TagIndex::default();
        tags.set_file_tags("moc.md", ["hub"]);
        let mut graph = Graph::from_link_index(&index);
        let groups = vec![
            ColorGroup::new("#f00", ColorGroupMatch::Tag("hub".into())),
            ColorGroup::new("#0f0", ColorGroupMatch::Path("docs".into())),
        ];
        graph.apply_color_groups(&groups, Some(&tags));
        let moc = graph.nodes.iter().find(|n| n.path == "moc.md").unwrap();
        let welcome = graph
            .nodes
            .iter()
            .find(|n| n.path == "docs/welcome.md")
            .unwrap();
        assert_eq!(moc.color_group, Some(0));
        assert_eq!(welcome.color_group, Some(1));
    }

    #[test]
    fn query_combines_terms_with_and() {
        let query = GraphQuery::parse("path:docs tag:roadmap");
        assert_eq!(query.terms.len(), 2);
        assert!(!query.matches("docs/a.md", None));
        assert!(GraphQuery::parse("").matches("anything.md", None));
        assert!(!GraphQuery::parse("[x]").matches("a.md", None));
    }
}
