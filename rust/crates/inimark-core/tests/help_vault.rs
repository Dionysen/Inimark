//! 用仓库自带的帮助库（`docs/zh`，29 篇、篇篇带双链）做真实库回归。
//!
//! 与 `knowledge_layer.rs` 的构造用例互补：那边锁语义细节，这边锁「真实写作习惯
//! 能被吃下去」——中文目录名、`[[笔记#标题]]` 锚点、`![[图片]]` 嵌入、front matter
//! 与行内标签混用，都是手写测试容易漏掉的组合。

use std::path::PathBuf;

use inimark_core::graph::Graph;
use inimark_core::search::{SearchOptions, quick_open, search_vault};
use inimark_core::tag::TagIndex;
use inimark_core::vault::Vault;
use inimark_core::wikilink::LinkIndex;

/// 帮助库根目录（`<repo>/docs/zh`）。
fn help_vault_root() -> Option<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("docs")
        .join("zh");
    root.is_dir().then(|| root.canonicalize().unwrap_or(root))
}

#[test]
fn help_vault_indexes_links_tags_and_search() {
    let Some(root) = help_vault_root() else {
        // 单独拷贝 `rust/` 出去构建时没有帮助库，跳过而不是失败。
        eprintln!("跳过：找不到 help vault 目录");
        return;
    };
    let vault = Vault::open(&root).unwrap();
    assert!(
        vault.notes().count() >= 20,
        "帮助库应至少有 20 篇笔记，实际 {}",
        vault.notes().count()
    );

    let mut links = LinkIndex::default();
    let mut tags = TagIndex::default();
    for file in vault.notes() {
        links.register_file(&file.path);
    }
    for file in vault.notes() {
        let text = vault.read_text(&file.path).unwrap();
        links.set_file_links(&file.path, &text);
        tags.set_file_content(&file.path, &text);
    }

    // 中文目录名与笔记名都要能被相对路径表达（不带反斜杠、不带盘符）。
    for file in vault.notes() {
        assert!(!file.path.contains('\\'), "路径未归一化：{}", file.path);
        assert!(!file.path.starts_with('/'), "路径是绝对的：{}", file.path);
    }

    // 每篇都带双链，因此出链图必须有边；回链至少能指向一篇被引用的笔记。
    let graph = Graph::from_link_index(&links);
    assert!(graph.edge_count() > 0, "帮助库应当有双链边");
    let inbound = graph
        .nodes
        .iter()
        .max_by_key(|node| node.in_degree)
        .expect("至少有节点");
    assert!(inbound.in_degree > 1, "应有一篇被多篇引用：{inbound:?}");

    // 搜索：中文子串命中（帮助库正文是中文，这条能抳住大小写折叠以外的编码问题）。
    let hits = search_vault(&vault, "快捷键", &SearchOptions::default());
    assert!(!hits.is_empty(), "搜「快捷键」应有命中");

    // 快速打开：用文件名模糊搜，结果必须都落在库里。
    let candidates = quick_open(&vault, "安装", 10);
    assert!(!candidates.is_empty(), "快速打开「安装」应有候选");
    for path in candidates {
        assert!(root.join(&path).exists(), "候选不存在：{path}");
    }
}
