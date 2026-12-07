//! 库内文件/文件夹的落盘操作：废纸篓删除、改链写回、收集重命名 pair。
//!
//! GUI 编排（对话框、拖拽）仍在 `workspace`；这里保持可单测的 IO 辅助。

use std::collections::BTreeMap;
use std::path::Path;

use inimark_core::util::normalize_slashes;
use inimark_core::{
    LinkIndex, LinkRewritePlan, PathRename, plan_wiki_link_rewrites, rewrite_wiki_link_targets,
};

use crate::atomic_file;

/// 删除结果：进了废纸篓，或回落为永久删除。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DeleteDisposition {
    Trashed,
    PermanentlyRemoved,
}

/// 尽量移入系统废纸篓；失败则永久删除。
pub(super) fn delete_path(path: &Path) -> std::io::Result<DeleteDisposition> {
    match trash::delete(path) {
        Ok(()) => Ok(DeleteDisposition::Trashed),
        Err(trash_err) => {
            let fallback = if path.is_dir() {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            };
            match fallback {
                Ok(()) => Ok(DeleteDisposition::PermanentlyRemoved),
                Err(err) => Err(std::io::Error::new(
                    err.kind(),
                    format!("trash failed ({trash_err}); permanent delete also failed: {err}"),
                )),
            }
        }
    }
}

/// 目标目录是否为 `source` 自身或其子路径（禁止拖入自树）。
pub(super) fn is_invalid_move_target(source: &Path, dest_dir: &Path) -> bool {
    let Ok(source) = source.canonicalize() else {
        return false;
    };
    let Ok(dest_dir) = dest_dir.canonicalize() else {
        return false;
    };
    dest_dir == source || dest_dir.starts_with(&source)
}

/// 文件夹重命名/移动时，收集库内相对路径的 from→to（含自身与全部后代文件）。
pub(super) fn collect_rename_pairs(
    vault_root: &Path,
    from_abs: &Path,
    to_abs: &Path,
) -> std::io::Result<Vec<PathRename>> {
    let from_rel = relative_to_root(vault_root, from_abs)?;
    let to_rel = relative_to_root(vault_root, to_abs)?;
    if from_abs.is_file() {
        return Ok(vec![PathRename::new(from_rel, to_rel)]);
    }

    let mut pairs = Vec::new();
    let mut stack = vec![from_abs.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let child_from = relative_to_root(vault_root, &path)?;
            let suffix = path
                .strip_prefix(from_abs)
                .map_err(std::io::Error::other)?;
            let child_to = Path::new(&to_rel).join(suffix);
            let child_to = normalize_slashes(&child_to.to_string_lossy());
            pairs.push(PathRename::new(child_from, child_to));
        }
    }
    // 目录自身不进改链 pair（只改文件正文）；索引侧由调用方处理目录树刷新。
    let _ = (from_rel, to_rel);
    Ok(pairs)
}

fn relative_to_root(root: &Path, path: &Path) -> std::io::Result<String> {
    let rel = path
        .strip_prefix(root)
        .map_err(std::io::Error::other)?;
    Ok(normalize_slashes(&rel.to_string_lossy()))
}

/// 按计划把改链写回磁盘（原子写）；返回实际更新的文件数与链接数。
pub(super) fn apply_link_rewrite_plan(
    vault_root: &Path,
    plan: &LinkRewritePlan,
) -> std::io::Result<(usize, usize, BTreeMap<String, String>)> {
    let mut files_updated = 0usize;
    let mut links_updated = 0usize;
    let mut rewritten = BTreeMap::new();

    for (relative, replacements) in &plan.replacements_by_file {
        let abs = vault_root.join(relative);
        let source = std::fs::read_to_string(&abs)?;
        let (next, count) = rewrite_wiki_link_targets(&source, replacements);
        if count == 0 || next == source {
            continue;
        }
        atomic_file::write_text(&abs, &next)?;
        files_updated += 1;
        links_updated += count;
        rewritten.insert(relative.clone(), next);
    }

    Ok((files_updated, links_updated, rewritten))
}

/// 基于当前索引生成改链计划。
pub(super) fn plan_rewrites(index: &LinkIndex, pairs: &[PathRename]) -> LinkRewritePlan {
    plan_wiki_link_rewrites(index, pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_move_detects_descendant() {
        let root =
            std::env::temp_dir().join(format!("inimark-move-check-{}", uuid::Uuid::new_v4()));
        let parent = root.join("parent");
        let child = parent.join("child");
        std::fs::create_dir_all(&child).unwrap();
        assert!(is_invalid_move_target(&parent, &child));
        assert!(!is_invalid_move_target(&child, &root));
        let _ = std::fs::remove_dir_all(root);
    }
}
