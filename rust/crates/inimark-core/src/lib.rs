//! Inimark 纯 Rust 知识层。
//!
//! 这里承载原 Web 应用里散落在 `apps/inimark/src/{wikilink,tags,graph,sidebar,bookmarks,workspace}`
//! 的知识库能力，作为不依赖任何 GUI 框架的独立 crate：
//!
//! - [`vault`]：库（vault）目录扫描与文件清单，只列可编辑笔记，统一跳过构建/依赖目录。
//! - [`wikilink`]：Obsidian 风格 `[[…]]` / `![[…]]` 解析、链接索引与出链/回链。
//! - [`link_rewrite`]：重命名/移动后改写其它笔记正文里的双链（纯函数，无 IO）。
//! - [`tag`]：行内 `#tag` 与 front matter `tags:` 标签抽取与库级标签索引。
//! - [`graph`]：由链接索引派生图谱（节点/边/局部子图）与颜色分组查询。
//! - [`search`]：库内按文件名 / 内容子串搜索，附带命中行预览。
//! - [`bookmark`]：书签与分组。
//! - [`session`]：库会话（当前文件、光标、展开目录等）。
//! - [`frontmatter`]：YAML front matter 的轻量解析（不引入完整 YAML 引擎）。
//!
//! 约定：所有对外路径都用 `/` 分隔的“库相对路径”，换平台也不会让索引缓存失配。

pub mod bookmark;
pub mod frontmatter;
pub mod graph;
pub mod link_rewrite;
pub mod search;
pub mod session;
pub mod tag;
pub mod util;
pub mod vault;
pub mod wikilink;

pub use bookmark::{Bookmark, BookmarkGroup, BookmarkStore};
pub use graph::{ColorGroup, ColorGroupMatch, Graph, GraphEdge, GraphNode, GraphQuery};
pub use link_rewrite::{
    LinkRewritePlan, PathRename, plan_wiki_link_rewrites, rewrite_wiki_link_targets,
};
pub use search::{SearchHit, SearchOptions, SearchResult};
pub use session::VaultSession;
pub use tag::{TagEntry, TagIndex};
pub use vault::{Vault, VaultFile, VaultFileKind};
pub use wikilink::{LinkIndex, WikiLink};

/// 库内元数据目录名（会话、书签、索引缓存都放这里）。
pub const INIMARK_DIR: &str = ".inimark";

/// 与 Web 版保持一致的笔记扩展名（小写、不含点）。
pub const NOTE_EXTENSIONS: &[&str] = &["md", "markdown", "mdown"];

/// 可打开但不参与双链 / 标签 / 发布了索引的纯文本扩展名。
pub const PLAIN_TEXT_EXTENSIONS: &[&str] = &["txt"];
