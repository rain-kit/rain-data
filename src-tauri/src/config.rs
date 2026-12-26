use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::i18n::{LANGUAGES, Msg};
use crate::util::write_file_atomic;

pub const APP_NAME: &str = "Rain Data";
pub const DATA_DIR_NAME: &str = "rain-data";
/// 设置后用它作为数据目录（便携模式、测试用）。
pub const DATA_DIR_ENV: &str = "RAIN_DATA_DATA_DIR";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemConfig {
    /// 日志级别 debug/info/warn/error
    pub log_level: String,
}

impl Default for SystemConfig {
    fn default() -> Self {
        SystemConfig {
            log_level: "info".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UiConfig {
    /// 主题 system/light/dark
    pub theme: String,
    /// 界面语言 system/zh-CN/zh-TW/en
    pub language: String,
}

impl Default for UiConfig {
    fn default() -> Self {
        UiConfig {
            theme: "system".into(),
            language: "system".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EditorConfig {
    /// SQL 编辑器和结果表格的字体。空字符串用默认等宽字体；
    /// 单个族名由前端加引号，并在后面接上默认字体以补上缺少的字符。
    pub font_family: String,
    pub font_size: u32,
    /// 启动时恢复上次打开的标签和查询内容
    pub restore_tabs: bool,
    /// 实时语法检查 off/syntax/full：full 同时检查表和列是否存在
    pub lint: String,
}

impl Default for EditorConfig {
    fn default() -> Self {
        EditorConfig {
            font_family: String::new(),
            font_size: 13,
            restore_tabs: true,
            lint: "full".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DataConfig {
    /// 打开表时每页的行数
    pub page_size: u32,
    /// 查询结果每个结果集最多读取的行数，超出后停止读取
    pub max_rows: u32,
    /// 表格里 NULL 显示的文字
    pub null_text: String,
}

impl Default for DataConfig {
    fn default() -> Self {
        DataConfig {
            page_size: 500,
            max_rows: 500_000,
            null_text: "(NULL)".into(),
        }
    }
}

/// 改过的快捷键：命令 ID → 按键（CodeMirror 写法，如 `Mod-Shift-Enter`），空列表表示不绑定。
/// 命令和默认按键在前端 `src/lib/keys.ts`，这里只检查长度。
pub type Keymap = BTreeMap<String, Vec<String>>;

/// 设置页“代理”分类：连接选了“使用默认代理”时经过它。
/// 密码不写在这里，加密保存在 secrets.json。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProxySettings {
    /// none/socks5/http，none 表示没有默认代理；切回 none 时保留下面的内容，方便再次启用
    pub kind: String,
    pub host: String,
    pub port: u16,
    /// 为空表示不认证
    pub user: String,
}

impl Default for ProxySettings {
    fn default() -> Self {
        ProxySettings {
            kind: "none".into(),
            host: String::new(),
            port: 1080,
            user: String::new(),
        }
    }
}

impl ProxySettings {
    pub fn enabled(&self) -> bool {
        self.kind != "none"
    }

    pub fn validate(&self) -> Result<(), Msg> {
        if !PROXY_KINDS.contains(&self.kind.as_str()) {
            return Err(msg!(
                "err.config.proxyKindInvalid",
                "代理类型无效: {value}",
                value = self.kind
            ));
        }
        if !self.enabled() {
            return Ok(());
        }
        if self.host.is_empty() || self.host.chars().any(char::is_whitespace) {
            return Err(msg!("err.config.proxyHostRequired", "请填写代理地址"));
        }
        if self.port == 0 {
            return Err(msg!(
                "err.config.proxyPortInvalid",
                "端口应在 1 到 65535 之间"
            ));
        }
        if self.user.len() > MAX_PROXY_CREDENTIAL {
            return Err(msg!(
                "err.config.proxyUserTooLong",
                "代理用户名不能超过 {max} 个字节",
                max = MAX_PROXY_CREDENTIAL
            ));
        }
        Ok(())
    }
}

/// config.yaml 的内容。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AppConfig {
    pub system: SystemConfig,
    pub ui: UiConfig,
    pub editor: EditorConfig,
    pub data: DataConfig,
    pub keymap: Keymap,
    pub proxy: ProxySettings,
}

pub const LOG_LEVELS: [&str; 4] = ["debug", "info", "warn", "error"];
pub const PROXY_KINDS: [&str; 3] = ["none", "socks5", "http"];
/// SOCKS5 的用户名和密码最长 255 字节（RFC 1929）。
pub const MAX_PROXY_CREDENTIAL: usize = 255;
pub const THEMES: [&str; 3] = ["system", "light", "dark"];
pub const LINT_MODES: [&str; 3] = ["off", "syntax", "full"];
pub const FONT_SIZES: RangeInclusive<u32> = 8..=32;
pub const PAGE_SIZES: RangeInclusive<u32> = 10..=100_000;
pub const MAX_ROWS: RangeInclusive<u32> = 100..=1_000_000;
pub const NULL_TEXT_MAX: usize = 20;
const KEYMAP_MAX_COMMANDS: usize = 200;
const KEYMAP_MAX_KEYS: usize = 8;
const KEYMAP_MAX_LEN: usize = 64;

fn keymap_valid(keymap: &Keymap) -> bool {
    keymap.len() <= KEYMAP_MAX_COMMANDS
        && keymap.iter().all(|(id, keys)| {
            !id.is_empty()
                && id.len() <= KEYMAP_MAX_LEN
                && keys.len() <= KEYMAP_MAX_KEYS
                && keys
                    .iter()
                    .all(|k| !k.trim().is_empty() && k.len() <= KEYMAP_MAX_LEN)
        })
}

fn check_range(name: &'static str, value: u32, range: RangeInclusive<u32>) -> Result<(), Msg> {
    if range.contains(&value) {
        return Ok(());
    }
    let (min, max) = (*range.start(), *range.end());
    Err(msg!(
        "err.config.outOfRange",
        "{name} 应在 {min} 到 {max} 之间：{value}",
        name,
        min,
        max,
        value
    ))
}

impl AppConfig {
    pub fn validate(&self) -> Result<(), Msg> {
        if !LOG_LEVELS.contains(&self.system.log_level.as_str()) {
            return Err(msg!(
                "err.config.logLevelInvalid",
                "日志级别无效: {value}",
                value = self.system.log_level
            ));
        }
        if !THEMES.contains(&self.ui.theme.as_str()) {
            return Err(msg!(
                "err.config.themeInvalid",
                "主题无效: {value}",
                value = self.ui.theme
            ));
        }
        if !LANGUAGES.contains(&self.ui.language.as_str()) {
            return Err(msg!(
                "err.config.languageInvalid",
                "语言无效: {value}",
                value = self.ui.language
            ));
        }
        if self.data.null_text.chars().count() > NULL_TEXT_MAX {
            return Err(msg!(
                "err.config.nullTextTooLong",
                "NULL 显示文字不能超过 {max} 个字符",
                max = NULL_TEXT_MAX
            ));
        }
        if !LINT_MODES.contains(&self.editor.lint.as_str()) {
            return Err(msg!(
                "err.config.lintInvalid",
                "语法检查设置无效: {value}",
                value = self.editor.lint
            ));
        }
        check_range("editor.fontSize", self.editor.font_size, FONT_SIZES)?;
        check_range("data.pageSize", self.data.page_size, PAGE_SIZES)?;
        check_range("data.maxRows", self.data.max_rows, MAX_ROWS)?;
        if !keymap_valid(&self.keymap) {
            return Err(msg!("err.config.keymapInvalid", "快捷键设置无效"));
        }
        self.proxy.validate()
    }

    /// 把无效的值恢复为默认值，用于读取手动改坏的配置文件。
    fn sanitize(&mut self) {
        let def = AppConfig::default();
        if !LOG_LEVELS.contains(&self.system.log_level.as_str()) {
            self.system.log_level = def.system.log_level;
        }
        if !THEMES.contains(&self.ui.theme.as_str()) {
            self.ui.theme = def.ui.theme;
        }
        if !LANGUAGES.contains(&self.ui.language.as_str()) {
            self.ui.language = def.ui.language;
        }
        if self.data.null_text.chars().count() > NULL_TEXT_MAX {
            self.data.null_text = def.data.null_text;
        }
        if !LINT_MODES.contains(&self.editor.lint.as_str()) {
            self.editor.lint = def.editor.lint;
        }
        let fix = |v: &mut u32, range: RangeInclusive<u32>, default: u32| {
            if !range.contains(v) {
                *v = default;
            }
        };
        fix(&mut self.editor.font_size, FONT_SIZES, def.editor.font_size);
        fix(&mut self.data.page_size, PAGE_SIZES, def.data.page_size);
        fix(&mut self.data.max_rows, MAX_ROWS, def.data.max_rows);
        if !keymap_valid(&self.keymap) {
            self.keymap = def.keymap;
        }
        if self.proxy.validate().is_err() {
            // 保留填过的内容，只是不启用；类型本身无效时连同其他内容恢复默认。
            if PROXY_KINDS.contains(&self.proxy.kind.as_str()) {
                self.proxy.kind = def.proxy.kind;
            } else {
                self.proxy = def.proxy;
            }
        }
    }

    /// 环境变量可以覆盖配置：把 yaml 路径里的 . 换成 _ 并大写，例如 SYSTEM_LOGLEVEL=debug。
    fn apply_env(&mut self) {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        if let Some(v) = var("SYSTEM_LOGLEVEL") {
            self.system.log_level = v.to_ascii_lowercase();
        }
        if let Some(v) = var("UI_THEME") {
            self.ui.theme = v.to_ascii_lowercase();
        }
        if let Some(v) = var("UI_LANGUAGE") {
            self.ui.language = v;
        }
    }
}

pub fn config_file(data_dir: &Path) -> PathBuf {
    data_dir.join("config.yaml")
}

/// 读取数据目录下的 config.yaml，不存在时写入默认配置。
pub fn load(data_dir: &Path) -> Result<AppConfig, String> {
    let path = config_file(data_dir);
    let mut cfg = match std::fs::read_to_string(&path) {
        Ok(text) if text.trim().is_empty() => AppConfig::default(),
        Ok(text) => {
            yaml_serde::from_str(&text).map_err(|e| format!("解析 {} 失败: {e}", path.display()))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let cfg = AppConfig::default();
            save(data_dir, &cfg).map_err(|e| format!("写入默认配置失败: {e}"))?;
            cfg
        }
        Err(e) => return Err(format!("读取 {} 失败: {e}", path.display())),
    };
    cfg.apply_env();
    cfg.sanitize();
    Ok(cfg)
}

pub fn save(data_dir: &Path, cfg: &AppConfig) -> std::io::Result<()> {
    let text = yaml_serde::to_string(cfg).map_err(std::io::Error::other)?;
    write_file_atomic(&config_file(data_dir), text.as_bytes())
}

/// 数据目录：环境变量 RAIN_DATA_DATA_DIR 优先，
/// 否则为 Windows 的 %AppData%\rain-data、macOS 的 ~/Library/Application Support/rain-data、Linux 的 ~/.config/rain-data。
pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(DATA_DIR_ENV).filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(DATA_DIR_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join(format!("rdata-cfg-{}", crate::util::new_id()))
    }

    #[test]
    fn missing_fields_use_defaults() {
        let yaml =
            "system:\n    logLevel: debug\nui:\n    theme: dark\neditor:\n    fontSize: 16\n";
        let cfg: AppConfig = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(cfg.system.log_level, "debug");
        assert_eq!(cfg.ui.theme, "dark");
        assert_eq!(cfg.ui.language, "system");
        assert_eq!(cfg.editor.font_size, 16);
        assert_eq!(cfg.data.page_size, 500);
        assert_eq!(cfg.data.max_rows, 500_000);
        assert_eq!(cfg.data.null_text, "(NULL)");
    }

    #[test]
    fn load_writes_default() {
        let dir = temp_dir();
        let cfg = load(&dir).unwrap();
        assert_eq!(cfg, AppConfig::default());
        assert!(config_file(&dir).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn load_resets_invalid_values() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let yaml = "ui:\n    theme: neon\neditor:\n    fontSize: 99\ndata:\n    pageSize: 5\n    maxRows: 5000\n";
        std::fs::write(config_file(&dir), yaml).unwrap();
        let cfg = load(&dir).unwrap();
        assert_eq!(cfg.ui.theme, "system");
        assert_eq!(cfg.editor.font_size, 13);
        assert_eq!(cfg.data.page_size, 500);
        assert_eq!(cfg.data.max_rows, 5000, "有效值保持不变");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn validate_rejects_out_of_range() {
        let mut cfg = AppConfig::default();
        assert!(cfg.validate().is_ok());
        cfg.data.page_size = 0;
        let err = cfg.validate().unwrap_err();
        assert_eq!(err.i18n, "err.config.outOfRange");
        assert_eq!(err.text(), "data.pageSize 应在 10 到 100000 之间：0");
    }

    #[test]
    fn keymap_round_trip_and_validate() {
        let yaml = "keymap:\n    run:\n    - Mod-r\n    - F9\n    quickOpen: []\n";
        let mut cfg: AppConfig = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(cfg.keymap["run"], vec!["Mod-r", "F9"]);
        assert!(cfg.keymap["quickOpen"].is_empty(), "空列表表示不绑定");
        assert!(cfg.validate().is_ok());
        let back: AppConfig = yaml_serde::from_str(&yaml_serde::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(back, cfg);

        cfg.keymap.insert("format".into(), vec![" ".into()]);
        assert_eq!(cfg.validate().unwrap_err().i18n, "err.config.keymapInvalid");
        cfg.sanitize();
        assert!(cfg.keymap.is_empty(), "无效时整个恢复为默认");
    }

    /// 样本是换用 yaml_serde 之前（serde_yaml 0.9）写出的配置文件。
    #[test]
    fn old_file_keeps_format() {
        let yaml = "\
system:
  logLevel: warn
ui:
  theme: system
  language: zh-CN
editor:
  fontFamily: JetBrains Mono, '微软雅黑'
  fontSize: 13
  restoreTabs: false
  lint: full
data:
  pageSize: 500
  maxRows: 500000
  nullText: 'null'
keymap:
  comment:
  - Mod-/
  - Mod-[
  - '-'
  - '`'
  quickOpen: []
  run:
  - Mod-Enter
  - F9
proxy:
  kind: socks5
  host: 127.0.0.1
  port: 7890
  user: 'a: b #c'
";
        let cfg: AppConfig = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(cfg.editor.font_family, "JetBrains Mono, '微软雅黑'");
        assert_eq!(cfg.data.null_text, "null");
        assert_eq!(cfg.keymap["comment"], vec!["Mod-/", "Mod-[", "-", "`"]);
        assert_eq!(cfg.proxy.user, "a: b #c");
        assert_eq!(yaml_serde::to_string(&cfg).unwrap(), yaml);
    }

    #[test]
    fn proxy_defaults_and_validation() {
        let cfg: AppConfig = yaml_serde::from_str("ui:\n    theme: dark\n").unwrap();
        assert!(!cfg.proxy.enabled(), "旧配置没有代理时没有默认代理");

        let mut cfg = AppConfig::default();
        cfg.proxy.kind = "socks5".into();
        assert_eq!(
            cfg.validate().unwrap_err().i18n,
            "err.config.proxyHostRequired"
        );
        cfg.proxy.host = "127.0.0.1".into();
        assert!(cfg.validate().is_ok());
        cfg.proxy.port = 0;
        assert_eq!(
            cfg.validate().unwrap_err().i18n,
            "err.config.proxyPortInvalid"
        );
        cfg.proxy.port = 7890;
        cfg.proxy.user = "u".repeat(MAX_PROXY_CREDENTIAL + 1);
        assert_eq!(
            cfg.validate().unwrap_err().i18n,
            "err.config.proxyUserTooLong"
        );
        cfg.proxy.user.clear();
        cfg.proxy.kind = "ftp".into();
        assert_eq!(
            cfg.validate().unwrap_err().i18n,
            "err.config.proxyKindInvalid"
        );
        cfg.proxy.kind = "none".into();
        cfg.proxy.host.clear();
        assert!(cfg.validate().is_ok(), "没有默认代理时不检查地址");
    }

    #[test]
    fn load_disables_invalid_proxy() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            config_file(&dir),
            "proxy:\n    kind: http\n    host: ''\n    port: 8080\n    user: u\n",
        )
        .unwrap();
        let cfg = load(&dir).unwrap();
        assert_eq!(cfg.proxy.kind, "none", "地址为空时不启用");
        assert_eq!(
            (cfg.proxy.port, cfg.proxy.user.as_str()),
            (8080, "u"),
            "填过的内容保留"
        );

        std::fs::write(config_file(&dir), "proxy:\n    kind: ftp\n    host: h\n").unwrap();
        assert_eq!(load(&dir).unwrap().proxy, ProxySettings::default());
        let _ = std::fs::remove_dir_all(dir);
    }
}
