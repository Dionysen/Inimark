//! `inimark-theme-pack` v2 与旧 rgpui `ThemeSet` 的导入桥接。

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

use super::tokens::ThemeVariableMap;

/// Web / 产品共用的主题包格式标识。
pub const THEME_PACK_FORMAT: &str = "inimark-theme-pack";
/// 当前支持的主题包版本。
pub const THEME_PACK_VERSION: u32 = 2;

/// 单个 app 主题条目（变量表）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemePackThemeEntry {
    pub name: String,
    pub variables: BTreeMap<String, String>,
}

/// 主题包内 themes 段。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemePackThemes {
    #[serde(default)]
    pub app: Vec<ThemePackThemeEntry>,
    #[serde(default)]
    pub code: Vec<ThemePackThemeEntry>,
}

/// `inimark-theme-pack` v2。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemePack {
    pub format: String,
    pub version: u32,
    pub name: String,
    #[serde(rename = "exportedAt", default)]
    pub exported_at: String,
    pub themes: ThemePackThemes,
}

/// 落盘用的单主题清单（便于目录恢复与按名应用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredThemeManifest {
    pub format: String,
    pub version: u32,
    pub name: String,
    /// `light` / `dark`；缺省时按背景推断。
    #[serde(default)]
    pub mode: Option<String>,
    pub variables: BTreeMap<String, String>,
}

impl StoredThemeManifest {
    pub const FORMAT: &'static str = "inimark-theme";

    pub fn from_entry(entry: &ThemePackThemeEntry) -> Self {
        let vars = ThemeVariableMap::from_records(entry.variables.clone());
        let dark = vars.infer_dark();
        Self {
            format: Self::FORMAT.to_string(),
            version: THEME_PACK_VERSION,
            name: entry.name.clone(),
            mode: Some(if dark { "dark" } else { "light" }.to_string()),
            variables: entry.variables.clone(),
        }
    }

    pub fn variable_map(&self) -> ThemeVariableMap {
        let overrides = ThemeVariableMap::from_records(self.variables.clone());
        let dark = self
            .mode
            .as_deref()
            .map(|m| m.eq_ignore_ascii_case("dark"))
            .unwrap_or_else(|| overrides.infer_dark());
        ThemeVariableMap::with_defaults_for_mode(&overrides, dark)
    }

    pub fn is_dark(&self) -> bool {
        self.mode
            .as_deref()
            .map(|m| m.eq_ignore_ascii_case("dark"))
            .unwrap_or_else(|| self.variable_map().infer_dark())
    }
}

/// 解析主题包 JSON；同时接受单主题 `StoredThemeManifest`。
pub fn parse_theme_document(raw: &str) -> anyhow::Result<ParsedThemeDocument> {
    let value: serde_json::Value =
        serde_json::from_str(raw).context("theme JSON is not valid")?;
    if value.get("format").and_then(|v| v.as_str()) == Some(THEME_PACK_FORMAT) {
        let pack: ThemePack = serde_json::from_value(value)?;
        if pack.version != THEME_PACK_VERSION {
            bail!("unsupported theme pack version: {}", pack.version);
        }
        if pack.themes.app.is_empty() {
            bail!("theme pack contains no app themes");
        }
        return Ok(ParsedThemeDocument::Pack(pack));
    }
    if value.get("format").and_then(|v| v.as_str()) == Some(StoredThemeManifest::FORMAT) {
        let manifest: StoredThemeManifest = serde_json::from_value(value)?;
        return Ok(ParsedThemeDocument::Manifest(manifest));
    }
    // 旧 rgpui ThemeSet：尽力转成变量主题。
    if value.get("themes").and_then(|v| v.as_array()).is_some() {
        let theme_set: rgpui::ThemeSet = serde_json::from_value(value)?;
        return Ok(ParsedThemeDocument::Legacy(theme_set_to_pack(theme_set)?));
    }
    bail!("unrecognized theme document")
}

/// 解析结果。
pub enum ParsedThemeDocument {
    Pack(ThemePack),
    Manifest(StoredThemeManifest),
    Legacy(ThemePack),
}

impl ParsedThemeDocument {
    pub fn app_manifests(&self) -> Vec<StoredThemeManifest> {
        match self {
            Self::Pack(pack) | Self::Legacy(pack) => pack
                .themes
                .app
                .iter()
                .map(StoredThemeManifest::from_entry)
                .collect(),
            Self::Manifest(manifest) => vec![manifest.clone()],
        }
    }

    #[allow(dead_code)]
    pub fn pack_name(&self) -> &str {
        match self {
            Self::Pack(pack) | Self::Legacy(pack) => pack.name.as_str(),
            Self::Manifest(manifest) => manifest.name.as_str(),
        }
    }
}

/// 从当前变量表导出 v2 包（单主题）。
#[allow(dead_code)]
pub fn export_pack_from_variables(
    pack_name: &str,
    theme_name: &str,
    variables: &ThemeVariableMap,
) -> ThemePack {
    let mut map = BTreeMap::new();
    for (k, v) in variables.iter() {
        map.insert(k.to_string(), v.to_string());
    }
    export_pack_from_entries(
        pack_name,
        vec![ThemePackThemeEntry {
            name: theme_name.to_string(),
            variables: map,
        }],
    )
}

/// 从多条 app 主题条目导出 v2 包。
#[allow(dead_code)]
pub fn export_pack_from_entries(pack_name: &str, app: Vec<ThemePackThemeEntry>) -> ThemePack {
    ThemePack {
        format: THEME_PACK_FORMAT.to_string(),
        version: THEME_PACK_VERSION,
        name: pack_name.to_string(),
        exported_at: chrono_like_now(),
        themes: ThemePackThemes {
            app,
            code: Vec::new(),
        },
    }
}

fn chrono_like_now() -> String {
    // 避免为时间戳再拉 chrono 依赖：RFC3339 近似用系统时间秒。
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

fn theme_set_to_pack(theme_set: rgpui::ThemeSet) -> anyhow::Result<ThemePack> {
    if theme_set.themes.is_empty() {
        bail!("legacy theme set contains no themes");
    }
    let mut app = Vec::new();
    for config in &theme_set.themes {
        let mut variables = BTreeMap::new();
        let colors = &config.colors;
        push_opt(&mut variables, "--bg-primary", colors.background.as_deref());
        push_opt(&mut variables, "--text-primary", colors.foreground.as_deref());
        push_opt(&mut variables, "--border", colors.border.as_deref());
        push_opt(&mut variables, "--accent", colors.accent.as_deref());
        if !variables.contains_key("--accent") {
            push_opt(&mut variables, "--accent", colors.primary.as_deref());
        }
        push_opt(&mut variables, "--danger", colors.danger.as_deref());
        push_opt(&mut variables, "--bg-input", colors.input.as_deref());
        push_opt(&mut variables, "--bg-secondary", colors.muted.as_deref());
        push_opt(
            &mut variables,
            "--text-secondary",
            colors.muted_foreground.as_deref(),
        );
        if let Some(radius) = config.radius {
            variables.insert("--radius".into(), format!("{radius}px"));
        }
        app.push(ThemePackThemeEntry {
            name: config.name.to_string(),
            variables,
        });
    }
    Ok(ThemePack {
        format: THEME_PACK_FORMAT.to_string(),
        version: THEME_PACK_VERSION,
        name: if theme_set.name.is_empty() {
            app[0].name.clone()
        } else {
            theme_set.name.to_string()
        },
        exported_at: chrono_like_now(),
        themes: ThemePackThemes {
            app,
            code: Vec::new(),
        },
    })
}

fn push_opt(map: &mut BTreeMap<String, String>, key: &str, value: Option<&str>) {
    if let Some(value) = value {
        if !value.is_empty() {
            map.insert(key.to_string(), value.to_string());
        }
    }
}

/// 写 JSON 文件。
pub fn write_json(path: &Path, value: &impl Serialize) -> anyhow::Result<()> {
    let content = serde_json::to_string_pretty(value)?;
    crate::atomic_file::write_text(path, &content)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_v2_pack_round_trip_fields() {
        let raw = r##"{
          "format": "inimark-theme-pack",
          "version": 2,
          "name": "Demo",
          "exportedAt": "t",
          "themes": {
            "app": [{"name": "Demo Dark", "variables": {"--accent": "#112233", "--radius": "10px"}}],
            "code": []
          }
        }"##;
        let parsed = parse_theme_document(raw).expect("pack");
        let manifests = parsed.app_manifests();
        assert_eq!(manifests.len(), 1);
        assert_eq!(manifests[0].name, "Demo Dark");
        let vars = manifests[0].variable_map();
        assert_eq!(vars.get_raw("--accent"), Some("#112233"));
        assert_eq!(vars.get_raw("--radius"), Some("10px"));
        assert!(vars.get_raw("--bg-primary").is_some());

        let exported = export_pack_from_variables("Demo", "Demo Dark", &vars);
        assert_eq!(exported.format, THEME_PACK_FORMAT);
        assert_eq!(exported.version, THEME_PACK_VERSION);
        assert_eq!(exported.themes.app[0].variables.get("--accent").map(String::as_str), Some("#112233"));
    }

    #[test]
    fn legacy_theme_set_converts() {
        let raw = r##"{"name":"pack","themes":[
          {"name":"Pack Dark","mode":"dark","colors":{"background":"#111111","foreground":"#eeeeee","accent.background":"#74a7fe"}}
        ]}"##;
        let parsed = parse_theme_document(raw).expect("legacy");
        let manifests = parsed.app_manifests();
        assert_eq!(manifests[0].name, "Pack Dark");
        let vars = manifests[0].variable_map();
        assert_eq!(vars.get_raw("--bg-primary"), Some("#111111"));
        assert_eq!(vars.get_raw("--text-primary"), Some("#eeeeee"));
    }
}
