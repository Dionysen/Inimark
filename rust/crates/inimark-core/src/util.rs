//! 跨平台路径与文本小工具。
//!
//! 索引一律使用 `/` 分隔的库相对路径；Windows 上的反斜杠会在入口处统一转换，
//! 避免同一文件在索引里出现两份。

use std::path::{Path, PathBuf};

/// 两种路径分隔符。
const SEPARATORS: [char; 2] = ['/', '\\'];

/// 把任意分隔符的路径转成 `/` 分隔形式。
pub fn normalize_slashes(path: &str) -> String {
    path.replace(SEPARATORS, "/")
}

/// 去掉笔记扩展名并转成 `/` 分隔，得到双链使用的“笔记名”。
pub fn path_to_note_name(relative_path: &str) -> String {
    let normalized = normalize_slashes(relative_path);
    match normalized.rfind('.') {
        Some(idx) if !normalized[idx..].contains('/') => normalized[..idx].to_string(),
        _ => normalized,
    }
}

/// 取路径最后一段（含扩展名）。
///
/// 直接在原字符串上找分隔符，不先归一化，以便返回借用片段。
pub fn file_name_of(relative_path: &str) -> &str {
    match relative_path.rfind(SEPARATORS) {
        Some(idx) => &relative_path[idx + 1..],
        None => relative_path,
    }
}

/// 取不含扩展名的文件名。
pub fn file_stem_of(relative_path: &str) -> &str {
    let name = file_name_of(relative_path);
    match name.rfind('.') {
        Some(idx) if idx > 0 => &name[..idx],
        _ => name,
    }
}

/// 小写扩展名（不含点），没有扩展名时返回空串。
pub fn extension_of(path: &str) -> String {
    let name = file_name_of(path);
    match name.rfind('.') {
        Some(idx) if idx + 1 < name.len() => name[idx + 1..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// 是否为 Markdown 笔记扩展名。
pub fn is_markdown_path(path: &str) -> bool {
    let ext = extension_of(path);
    crate::NOTE_EXTENSIONS.contains(&ext.as_str())
}

/// 是否为可编辑的纯文本。
pub fn is_plain_text_path(path: &str) -> bool {
    let ext = extension_of(path);
    crate::PLAIN_TEXT_EXTENSIONS.contains(&ext.as_str())
}

/// 是否为可在编辑器里打开的笔记（Markdown 或纯文本）。
pub fn is_editable_path(path: &str) -> bool {
    is_markdown_path(path) || is_plain_text_path(path)
}

/// 判断是否为常见图片类型，用于 `![[photo.png]]` 的分流。
pub fn is_image_path(path: &str) -> bool {
    matches!(
        extension_of(path).as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "svg"
            | "bmp"
            | "avif"
            | "ico"
            | "heic"
            | "heif"
            | "tif"
            | "tiff"
            | "apng"
            | "jfif"
            | "jxl"
    )
}

/// 跨平台拼库内绝对路径。
pub fn join_relative(root: &Path, relative: &str) -> PathBuf {
    let mut out = root.to_path_buf();
    for segment in normalize_slashes(relative).split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        out.push(segment);
    }
    out
}

/// 把绝对路径相对 `root` 转成 `/` 分隔的库内路径；不在库内时返回 `None`。
pub fn to_relative(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = relative
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_name_strips_extension_and_normalizes_slashes() {
        assert_eq!(path_to_note_name("zh\\01-编辑\\欢迎.md"), "zh/01-编辑/欢迎");
        assert_eq!(path_to_note_name("a/b.md"), "a/b");
    }

    #[test]
    fn extension_and_kind_detection() {
        assert!(is_markdown_path("a/B.MARKDOWN"));
        assert!(is_plain_text_path("a/b.TXT"));
        assert!(!is_editable_path("a/b.png"));
        assert!(is_image_path("assets/photo.JPEG"));
    }

    #[test]
    fn relative_paths_round_trip() {
        let root = Path::new("C:/vault");
        let full = join_relative(root, "docs/a.md");
        assert_eq!(to_relative(root, &full).unwrap(), "docs/a.md");
        assert!(to_relative(Path::new("C:/other"), &full).is_none());
    }

    #[test]
    fn file_name_handles_both_separators() {
        assert_eq!(file_name_of("a\\b\\c.md"), "c.md");
        assert_eq!(file_stem_of("a/b/c.md"), "c");
    }
}
