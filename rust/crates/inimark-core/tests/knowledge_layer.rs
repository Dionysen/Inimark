//! 知识层集成测试：用真实临时库把「扫描 → 建索引 → 图谱 → 搜索 → 会话/书签落盘」跑一遍。

use std::path::PathBuf;

use inimark_core::bookmark::{Bookmark, BookmarkStore};
use inimark_core::graph::{ColorGroup, ColorGroupMatch, Graph};
use inimark_core::search::{SearchOptions, search_vault};
use inimark_core::session::{NoteView, VaultSession};
use inimark_core::tag::TagIndex;
use inimark_core::vault::Vault;
use inimark_core::wikilink::LinkIndex;

struct TempVault {
    root: PathBuf,
}

impl TempVault {
    fn new(files: &[(&str, &str)]) -> Self {
        let root = std::env::temp_dir().join(format!(
            "inimark-it-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        for (relative, content) in files {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        Self { root }
    }

    fn open(&self) -> Vault {
        Vault::open(&self.root).unwrap()
    }
}

impl Drop for TempVault {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn end_to_end_index_graph_and_search() {
    let temp = TempVault::new(&[
        (
            "MOC-中文文档.md",
            "---\ntitle: 目录\ntags: [moc, hub]\n---\n\n- [[欢迎]]\n- [[Markdown语法]]\n- [[双链与嵌入]]\n",
        ),
        (
            "00-由此开始/欢迎.md",
            "---\ntitle: 欢迎\ntags:\n  - intro\n---\n\n欢迎使用 [[MOC-中文文档|目录]]。\n#roadmap\n",
        ),
        (
            "01-编辑/Markdown语法.md",
            "# Markdown\n\n参考 [[欢迎#第一次启动]] 与 ![[卡片]] 以及 [[不存在的笔记]]\n",
        ),
        ("片段/卡片.md", "# 卡片\n内容\n"),
    ]);
    let vault = temp.open();
    assert_eq!(vault.notes().count(), 4);

    // 链接索引：登记全部笔记后建出链 / 回链。
    let mut links = LinkIndex::default();
    for file in vault.notes() {
        links.register_file(&file.path);
    }
    for file in vault.notes() {
        let text = vault.read_text(&file.path).unwrap();
        links.set_file_links(&file.path, &text);
    }
    assert_eq!(
        links.backlinks_of("00-由此开始/欢迎.md"),
        vec![
            "01-编辑/Markdown语法.md".to_string(),
            "MOC-中文文档.md".to_string()
        ]
    );
    // 嵌入双链也能解析到库内文件；未建立的笔记进坏链列表。
    assert_eq!(
        links.unresolved_outlinks("01-编辑/Markdown语法.md"),
        vec!["不存在的笔记".to_string()]
    );

    // 标签索引：front matter 与行内标签合并。
    let mut tags = TagIndex::default();
    for file in vault.notes() {
        tags.set_file_content(&file.path, &vault.read_text(&file.path).unwrap());
    }
    assert_eq!(
        tags.files_with_tag("hub"),
        vec!["MOC-中文文档.md".to_string()]
    );
    assert_eq!(
        tags.tags_of("00-由此开始/欢迎.md"),
        vec!["intro".to_string(), "roadmap".to_string()]
    );

    // 图谱：整库边数 + 颜色分组命中。
    let mut graph = Graph::from_link_index(&links);
    assert_eq!(graph.node_count(), 4);
    assert!(graph.edge_count() >= 4);
    graph.apply_color_groups(
        &[ColorGroup::new("#f00", ColorGroupMatch::Tag("hub".into()))],
        Some(&tags),
    );
    let moc = graph
        .nodes
        .iter()
        .find(|node| node.path == "MOC-中文文档.md")
        .unwrap();
    assert_eq!(moc.color_group, Some(0));

    // 局部图谱只保留邻居。
    let local = graph.local_around(&links, "片段/卡片.md");
    assert_eq!(local.node_count(), 2);

    // 搜索：文件名命中与内容命中都能拿到。
    let hits = search_vault(&vault, "markdown", &SearchOptions::default());
    assert!(!hits.is_empty());
    assert!(hits.hits.iter().any(|hit| hit.line == 0));
}

#[test]
fn session_and_bookmarks_survive_reopen_and_rename() {
    let temp = TempVault::new(&[("a.md", "# a\n"), ("b.md", "# b\n")]);
    let vault = temp.open();

    let mut session = VaultSession::default();
    session.open("a.md");
    session.set_view(
        "a.md",
        NoteView {
            caret_block: 2,
            caret_offset: 8,
            scroll_top: 120.0,
            source_mode: false,
        },
    );
    session.toggle_dir("docs");
    session.save(&vault).unwrap();

    let mut reloaded = VaultSession::load(&vault).unwrap();
    assert_eq!(reloaded.view_of("a.md").caret_block, 2);
    assert!(reloaded.is_expanded("docs"));

    reloaded.rename("a.md", "c.md");
    reloaded.save(&vault).unwrap();
    assert_eq!(
        VaultSession::load(&vault).unwrap().active_file.as_deref(),
        Some("c.md")
    );

    let mut bookmarks = BookmarkStore::load(&vault).unwrap();
    let group = bookmarks.add_group("主线");
    bookmarks.add(Bookmark {
        path: "b.md".into(),
        label: None,
        group: Some(group.clone()),
        created_at: 1,
    });
    bookmarks.save(&vault).unwrap();

    let loaded = BookmarkStore::load(&vault).unwrap();
    assert_eq!(loaded.bookmarks.len(), 1);
    assert_eq!(loaded.in_group(Some(&group)).len(), 1);
    assert_eq!(loaded.bookmarks[0].display_name(), "b");
}
