//! 主题编辑器字段元数据（对齐 Web `THEME_*_SCHEMA` 的 full 配置）。

/// 编辑器分区标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorSectionId {
    Body,
    Chrome,
    Controls,
    CodeBlock,
    CodeInline,
    Blockquote,
    Metadata,
    Table,
    Tag,
    Scrollbar,
}

impl EditorSectionId {
    /// 分区稳定 id（与 Web 一致）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Body => "body",
            Self::Chrome => "chrome",
            Self::Controls => "controls",
            Self::CodeBlock => "codeBlock",
            Self::CodeInline => "codeInline",
            Self::Blockquote => "blockquote",
            Self::Metadata => "metadata",
            Self::Table => "table",
            Self::Tag => "tag",
            Self::Scrollbar => "scrollbar",
        }
    }
}

/// 字段值类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorFieldKind {
    Color,
    Size,
}

/// 单个可编辑字段描述。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditorFieldDef {
    /// CSS 变量名，如 `--accent`。
    pub name: &'static str,
    /// 颜色或尺寸。
    pub kind: EditorFieldKind,
    /// 所属分区。
    pub section: EditorSectionId,
    /// 展示标签（暂用英文 key / 短名）。
    pub label: &'static str,
}

/// full 配置下的编辑器分区顺序。
pub const EDITOR_SECTIONS: &[EditorSectionId] = &[
    EditorSectionId::Body,
    EditorSectionId::Chrome,
    EditorSectionId::Controls,
    EditorSectionId::CodeBlock,
    EditorSectionId::CodeInline,
    EditorSectionId::Blockquote,
    EditorSectionId::Metadata,
    EditorSectionId::Table,
    EditorSectionId::Tag,
    EditorSectionId::Scrollbar,
];

/// full 配置下可编辑的颜色与关键尺寸字段（约对齐 Web full schema，略去 hidden）。
pub const EDITOR_FIELDS: &[EditorFieldDef] = &[
    // body
    field("--text-primary", EditorFieldKind::Color, EditorSectionId::Body, "textPrimary"),
    field("--bg-primary", EditorFieldKind::Color, EditorSectionId::Body, "bgPrimary"),
    field("--text-secondary", EditorFieldKind::Color, EditorSectionId::Body, "textSecondary"),
    field("--text-tertiary", EditorFieldKind::Color, EditorSectionId::Body, "textTertiary"),
    field("--text-strong", EditorFieldKind::Color, EditorSectionId::Body, "textStrong"),
    // chrome
    field("--bg-surface", EditorFieldKind::Color, EditorSectionId::Chrome, "bgSurface"),
    field("--bg-secondary", EditorFieldKind::Color, EditorSectionId::Chrome, "bgSecondary"),
    field("--bg-tertiary", EditorFieldKind::Color, EditorSectionId::Chrome, "bgTertiary"),
    field("--bg-input", EditorFieldKind::Color, EditorSectionId::Chrome, "bgInput"),
    field(
        "--library-volume-bg",
        EditorFieldKind::Color,
        EditorSectionId::Chrome,
        "libraryVolumeBg",
    ),
    field("--border", EditorFieldKind::Color, EditorSectionId::Chrome, "border"),
    field("--accent", EditorFieldKind::Color, EditorSectionId::Chrome, "accent"),
    field("--danger", EditorFieldKind::Color, EditorSectionId::Chrome, "danger"),
    field("--bg-menu", EditorFieldKind::Color, EditorSectionId::Chrome, "bgMenu"),
    field("--bg-hover", EditorFieldKind::Color, EditorSectionId::Chrome, "bgHover"),
    field("--accent-hover", EditorFieldKind::Color, EditorSectionId::Chrome, "accentHover"),
    field(
        "--tree-indent-hint-color",
        EditorFieldKind::Color,
        EditorSectionId::Chrome,
        "treeIndentHintColor",
    ),
    field(
        "--library-chapter-bg",
        EditorFieldKind::Color,
        EditorSectionId::Chrome,
        "libraryChapterBg",
    ),
    field(
        "--library-chapter-preview",
        EditorFieldKind::Color,
        EditorSectionId::Chrome,
        "libraryChapterPreview",
    ),
    field(
        "--library-chapter-meta",
        EditorFieldKind::Color,
        EditorSectionId::Chrome,
        "libraryChapterMeta",
    ),
    field(
        "--sidebar-chrome-opacity",
        EditorFieldKind::Size,
        EditorSectionId::Chrome,
        "sidebarChromeOpacity",
    ),
    field("--radius", EditorFieldKind::Size, EditorSectionId::Chrome, "radius"),
    field("--border-width", EditorFieldKind::Size, EditorSectionId::Chrome, "borderWidth"),
    // controls
    field(
        "--control-height",
        EditorFieldKind::Size,
        EditorSectionId::Controls,
        "controlHeight",
    ),
    field(
        "--control-padding-x",
        EditorFieldKind::Size,
        EditorSectionId::Controls,
        "controlPaddingX",
    ),
    field(
        "--control-font-size",
        EditorFieldKind::Size,
        EditorSectionId::Controls,
        "controlFontSize",
    ),
    field(
        "--menu-item-padding-y",
        EditorFieldKind::Size,
        EditorSectionId::Controls,
        "menuItemPaddingY",
    ),
    field(
        "--tree-item-padding-y",
        EditorFieldKind::Size,
        EditorSectionId::Controls,
        "treeItemPaddingY",
    ),
    field(
        "--tree-indent-hint-width",
        EditorFieldKind::Size,
        EditorSectionId::Controls,
        "treeIndentHintWidth",
    ),
    field(
        "--tree-indent-hint-size",
        EditorFieldKind::Size,
        EditorSectionId::Controls,
        "treeIndentHintSize",
    ),
    // codeBlock
    field("--bg-code", EditorFieldKind::Color, EditorSectionId::CodeBlock, "bgCode"),
    // codeInline
    field(
        "--bg-code-inline",
        EditorFieldKind::Color,
        EditorSectionId::CodeInline,
        "bgCodeInline",
    ),
    field("--text-code", EditorFieldKind::Color, EditorSectionId::CodeInline, "textCode"),
    field(
        "--code-inline-border",
        EditorFieldKind::Color,
        EditorSectionId::CodeInline,
        "codeInlineBorder",
    ),
    field(
        "--padding-code-inline-y",
        EditorFieldKind::Size,
        EditorSectionId::CodeInline,
        "paddingCodeInlineY",
    ),
    field(
        "--padding-code-inline-x",
        EditorFieldKind::Size,
        EditorSectionId::CodeInline,
        "paddingCodeInlineX",
    ),
    field(
        "--code-inline-border-width",
        EditorFieldKind::Size,
        EditorSectionId::CodeInline,
        "codeInlineBorderWidth",
    ),
    // blockquote
    field(
        "--blockquote-border",
        EditorFieldKind::Color,
        EditorSectionId::Blockquote,
        "blockquoteBorder",
    ),
    field(
        "--blockquote-bg",
        EditorFieldKind::Color,
        EditorSectionId::Blockquote,
        "blockquoteBg",
    ),
    field(
        "--blockquote-text",
        EditorFieldKind::Color,
        EditorSectionId::Blockquote,
        "blockquoteText",
    ),
    field(
        "--blockquote-border-width",
        EditorFieldKind::Size,
        EditorSectionId::Blockquote,
        "blockquoteBorderWidth",
    ),
    field(
        "--padding-blockquote-y",
        EditorFieldKind::Size,
        EditorSectionId::Blockquote,
        "paddingBlockquoteY",
    ),
    field(
        "--padding-blockquote-x",
        EditorFieldKind::Size,
        EditorSectionId::Blockquote,
        "paddingBlockquoteX",
    ),
    // metadata
    field("--metadata-bg", EditorFieldKind::Color, EditorSectionId::Metadata, "metadataBg"),
    field(
        "--metadata-border",
        EditorFieldKind::Color,
        EditorSectionId::Metadata,
        "metadataBorder",
    ),
    field(
        "--margin-metadata-bottom",
        EditorFieldKind::Size,
        EditorSectionId::Metadata,
        "marginMetadataBottom",
    ),
    // table
    field(
        "--table-header-bg",
        EditorFieldKind::Color,
        EditorSectionId::Table,
        "tableHeaderBg",
    ),
    field("--table-cell-bg", EditorFieldKind::Color, EditorSectionId::Table, "tableCellBg"),
    // tag
    field("--tag-bg", EditorFieldKind::Color, EditorSectionId::Tag, "tagBg"),
    field("--tag-text", EditorFieldKind::Color, EditorSectionId::Tag, "tagText"),
    field("--tag-border", EditorFieldKind::Color, EditorSectionId::Tag, "tagBorder"),
    field("--padding-tag-y", EditorFieldKind::Size, EditorSectionId::Tag, "paddingTagY"),
    field("--padding-tag-x", EditorFieldKind::Size, EditorSectionId::Tag, "paddingTagX"),
    // scrollbar
    field(
        "--scrollbar-thumb",
        EditorFieldKind::Color,
        EditorSectionId::Scrollbar,
        "scrollbarThumb",
    ),
    field(
        "--scrollbar-thumb-hover",
        EditorFieldKind::Color,
        EditorSectionId::Scrollbar,
        "scrollbarThumbHover",
    ),
    field(
        "--scrollbar-track",
        EditorFieldKind::Color,
        EditorSectionId::Scrollbar,
        "scrollbarTrack",
    ),
    field(
        "--scrollbar-size",
        EditorFieldKind::Size,
        EditorSectionId::Scrollbar,
        "scrollbarSize",
    ),
];

const fn field(
    name: &'static str,
    kind: EditorFieldKind,
    section: EditorSectionId,
    label: &'static str,
) -> EditorFieldDef {
    EditorFieldDef {
        name,
        kind,
        section,
        label,
    }
}

/// 返回某分区下的字段切片视图（按 `EDITOR_FIELDS` 顺序过滤）。
pub fn fields_for_section(section: EditorSectionId) -> impl Iterator<Item = &'static EditorFieldDef> {
    EDITOR_FIELDS.iter().filter(move |field| field.section == section)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_schema_covers_key_tokens() {
        assert!(EDITOR_FIELDS.len() >= 40);
        assert!(EDITOR_FIELDS.iter().any(|f| f.name == "--accent"));
        assert!(EDITOR_FIELDS.iter().any(|f| f.name == "--radius"));
        assert_eq!(EDITOR_SECTIONS.len(), 10);
    }
}
