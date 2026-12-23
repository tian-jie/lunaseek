//! `config.toml`：热键、主题、最大结果数、是否开机启动。目前只有 Windows 会读写它。
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::PathBuf;

use lunaseek_core::MAX_SEARCH_RESULTS;
use toml_edit::{DocumentMut, Item};

pub const DEFAULT_HOTKEY: &str = "Alt+Space";

const DEFAULT_TEXT: &str = r#"# LunaSeek 配置。改完后重新启动 LunaSeek 生效。

# 唤起窗口的热键。修饰键：Alt、Ctrl、Shift、Win；主键：字母、数字、F1–F24、Space。
hotkey = "Alt+Space"

# 主题：system 跟随系统，light 浅色，dark 深色。
theme = "system"

# 一次查询最多显示多少条，1–16。
max_results = 16

# 是否随登录启动。也可以在托盘菜单里开关。
autostart = true
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    System,
    Light,
    Dark,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub hotkey: String,
    pub theme: Theme,
    pub max_results: usize,
    /// 配置读不懂时为 `None`：不猜用户的意思，也不改动现有的开机启动项。
    pub autostart: Option<bool>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey: DEFAULT_HOTKEY.into(),
            theme: Theme::System,
            max_results: MAX_SEARCH_RESULTS,
            autostart: Some(true),
        }
    }
}

/// 读配置，文件不存在时写一份带说明的默认配置。第二项是要告诉用户的问题。
pub fn load() -> (Config, Option<String>) {
    let Some(path) = path() else {
        return (Config::default(), None);
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => parse(&text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if let Err(error) = write(&path, DEFAULT_TEXT) {
                eprintln!("LunaSeek: 无法写入 {}：{error}", path.display());
            }
            (Config::default(), None)
        }
        Err(error) => (
            Config {
                autostart: None,
                ..Config::default()
            },
            Some(format!("无法读取 config.toml：{error}")),
        ),
    }
}

/// 只改开机启动这一项，保留用户写的注释和其他内容。
pub fn store_autostart(enabled: bool) -> bool {
    let Some(path) = path() else {
        return false;
    };
    let text = std::fs::read_to_string(&path).unwrap_or_else(|_| DEFAULT_TEXT.into());
    let Some(updated) = with_autostart(&text, enabled) else {
        eprintln!("LunaSeek: config.toml 格式有误，没有保存开机启动设置");
        return false;
    };
    write(&path, &updated)
        .map_err(|error| eprintln!("LunaSeek: 无法写入 {}：{error}", path.display()))
        .is_ok()
}

fn write(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)
}

fn path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        lunaseek_platform_windows::login_user_data_dir()
            .map(|base| base.join("LunaSeek").join("config.toml"))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// 某一项写错时只有那一项用默认值。
fn parse(text: &str) -> (Config, Option<String>) {
    let mut config = Config::default();
    // 记事本可能存成带 BOM 的 UTF-8。
    let Ok(document) = text.trim_start_matches('\u{feff}').parse::<DocumentMut>() else {
        config.autostart = None;
        return (
            config,
            Some("config.toml 格式有误，这次使用默认设置。".into()),
        );
    };
    let mut wrong = Vec::new();
    if let Some(item) = document.get("hotkey") {
        match item.as_str() {
            Some(value) => config.hotkey = value.into(),
            None => wrong.push("hotkey"),
        }
    }
    if let Some(item) = document.get("theme") {
        match item.as_str() {
            Some("system") => config.theme = Theme::System,
            Some("light") => config.theme = Theme::Light,
            Some("dark") => config.theme = Theme::Dark,
            _ => wrong.push("theme"),
        }
    }
    if let Some(item) = document.get("max_results") {
        match item.as_integer().map(usize::try_from) {
            Some(Ok(value)) if (1..=MAX_SEARCH_RESULTS).contains(&value) => {
                config.max_results = value;
            }
            _ => wrong.push("max_results"),
        }
    }
    if let Some(item) = document.get("autostart") {
        config.autostart = item.as_bool();
        if config.autostart.is_none() {
            wrong.push("autostart");
        }
    }
    let problem = (!wrong.is_empty())
        .then(|| format!("config.toml 里这些项无效，已忽略：{}。", wrong.join("、")));
    (config, problem)
}

fn with_autostart(text: &str, enabled: bool) -> Option<String> {
    let mut document = text
        .trim_start_matches('\u{feff}')
        .parse::<DocumentMut>()
        .ok()?;
    match document.get_mut("autostart").and_then(Item::as_value_mut) {
        Some(value) => {
            let decor = value.decor().clone();
            *value = enabled.into();
            *value.decor_mut() = decor;
        }
        None => document["autostart"] = toml_edit::value(enabled),
    }
    Some(document.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_file_matches_the_built_in_defaults() {
        assert_eq!(parse(DEFAULT_TEXT), (Config::default(), None));
        assert_eq!(parse(""), (Config::default(), None));
    }

    #[test]
    fn reads_every_setting() {
        let (config, problem) = parse(
            "\u{feff}hotkey = \"Ctrl+Shift+K\"\ntheme = \"dark\"\nmax_results = 3\nautostart = false\n",
        );
        assert_eq!(problem, None);
        assert_eq!(
            config,
            Config {
                hotkey: "Ctrl+Shift+K".into(),
                theme: Theme::Dark,
                max_results: 3,
                autostart: Some(false),
            }
        );
    }

    #[test]
    fn a_wrong_value_only_resets_that_setting() {
        for text in ["max_results = 0", "max_results = 17", "max_results = -1"] {
            let (config, problem) = parse(&format!("{text}\ntheme = \"light\"\n"));
            assert_eq!(config.max_results, MAX_SEARCH_RESULTS);
            assert_eq!(config.theme, Theme::Light);
            assert!(problem.unwrap().contains("max_results"));
        }
    }

    #[test]
    fn unreadable_settings_leave_autostart_alone() {
        for text in ["autostart = \"no\"", "autostart = fals", "= broken"] {
            let (config, problem) = parse(text);
            assert_eq!(config.autostart, None, "{text}");
            assert!(problem.is_some(), "{text}");
        }
    }

    #[test]
    fn toggling_autostart_keeps_comments_and_other_settings() {
        let text = "# 我的备注\ntheme = \"dark\"\nautostart = true # 开机\n";
        assert_eq!(
            with_autostart(text, false).unwrap(),
            "# 我的备注\ntheme = \"dark\"\nautostart = false # 开机\n"
        );
        let added = with_autostart("theme = \"dark\"\n", false).unwrap();
        assert_eq!(parse(&added).0.autostart, Some(false));
        assert_eq!(with_autostart("= broken", true), None);
    }
}
