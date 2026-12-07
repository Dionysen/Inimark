//! YAML front matter 的轻量解析。
//!
//! 只处理 Web 版实际用到的子集：顶部的 `---` 区块、`key: value` 标量，以及
//! `tags:` / `tag:` 的 flow 列表 `[a, b]` 与 `-` 列表。引入完整 YAML 引擎会为了
//! 几个字段付出解析器体积与行为差异的代价，不值得。

/// 拆出 front matter 与正文。
///
/// 返回 `(front_matter_body, content_start_offset)`；没有 front matter 时
/// 返回 `(None, 0)`。只认文件最开头的 `---` 块。
pub fn split_frontmatter(source: &str) -> (Option<&str>, usize) {
    let Some(first_line_end) = source.find('\n') else {
        return (None, 0);
    };
    if source[..first_line_end].trim_end_matches('\r') != "---" {
        return (None, 0);
    }

    let body_start = first_line_end + 1;
    let mut cursor = body_start;
    while let Some(offset) = source[cursor..].find('\n') {
        let line_end = cursor + offset;
        let line = source[cursor..line_end].trim_end_matches('\r');
        if line == "---" || line == "..." {
            let body = &source[body_start..cursor];
            let content_start = (line_end + 1).min(source.len());
            return (Some(body), content_start);
        }
        cursor = line_end + 1;
    }

    (None, 0)
}

/// 取顶层标量键值（`key: value`），自动去掉包裹引号。
pub fn scalar_field(front_matter: &str, key: &str) -> Option<String> {
    for line in front_matter.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.starts_with([' ', '\t', '#']) {
            continue;
        }
        let Some((name, value)) = trimmed.split_once(':') else {
            continue;
        };
        if name.trim() != key {
            continue;
        }
        let value = strip_quotes(value.trim());
        if value.is_empty() {
            return None;
        }
        return Some(value.to_string());
    }
    None
}

/// 解析 `tags:` / `tag:` 字段，支持 flow 列表与 `-` 列表。
pub fn tag_fields(front_matter: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut collecting_indent: Option<usize> = None;

    for line in front_matter.lines() {
        let trimmed = line.trim_end_matches('\r');
        let indent = trimmed.len() - trimmed.trim_start().len();

        if let Some(block_indent) = collecting_indent {
            let body = trimmed.trim_start();
            if body.is_empty() {
                continue;
            }
            if indent <= block_indent {
                collecting_indent = None;
            } else if let Some(item) = body.strip_prefix('-') {
                let value = strip_quotes(item.trim());
                if !value.is_empty() {
                    out.push(value.to_string());
                }
                continue;
            } else {
                collecting_indent = None;
            }
        }

        let Some((name, value)) = trimmed.trim_start().split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name != "tags" && name != "tag" {
            continue;
        }
        let value = value.trim();
        if value.is_empty() {
            collecting_indent = Some(indent);
            continue;
        }
        if let Some(inner) = value
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            for item in inner.split(',') {
                let item = strip_quotes(item.trim());
                if !item.is_empty() {
                    out.push(item.to_string());
                }
            }
        } else {
            // `tags: a b` 这类空格分隔写法，与 Obsidian 的行为保持一致。
            for item in value.split_whitespace() {
                let item = strip_quotes(item);
                if !item.is_empty() {
                    out.push(item.to_string());
                }
            }
        }
    }

    out
}

fn strip_quotes(value: &str) -> &str {
    let bytes = value.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return &value[1..value.len() - 1];
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_frontmatter_and_reports_content_offset() {
        let source = "---\ntitle: 欢迎\n---\n正文\n";
        let (fm, offset) = split_frontmatter(source);
        assert_eq!(fm, Some("title: 欢迎\n"));
        assert_eq!(&source[offset..], "正文\n");
    }

    #[test]
    fn missing_frontmatter_is_not_consumed() {
        let source = "# 标题\n---\n";
        assert_eq!(split_frontmatter(source), (None, 0));
    }

    #[test]
    fn reads_scalar_and_quoted_values() {
        let fm = "title: \"带 空格\"\nlang: zh\n";
        assert_eq!(scalar_field(fm, "title").unwrap(), "带 空格");
        assert_eq!(scalar_field(fm, "lang").unwrap(), "zh");
        assert!(scalar_field(fm, "missing").is_none());
    }

    #[test]
    fn collects_flow_and_block_tags() {
        let fm = "tags: [a, \"b/c\"]\ntag:\n  - d\n  - e\ntitle: x\n";
        assert_eq!(tag_fields(fm), vec!["a", "b/c", "d", "e"]);
    }

    #[test]
    fn crlf_frontmatter_is_handled() {
        let source = "---\r\ntags: [x]\r\n---\r\nbody";
        let (fm, offset) = split_frontmatter(source);
        assert_eq!(tag_fields(fm.unwrap()), vec!["x"]);
        assert_eq!(&source[offset..], "body");
    }
}
