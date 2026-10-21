use std::path::{Path, PathBuf};

use lunaseek_core::{decode_custom_paths, encode_custom_paths, normalize_dropped_path, AppRecord};

#[cfg(not(windows))]
use lunaseek_core::{accept_path, host_os, CustomEntry};

pub fn load() -> Vec<AppRecord> {
    let Some(path) = store_path() else {
        eprintln!("LunaSeek: 无法定位本机共享配置目录");
        return Vec::new();
    };
    migrate_legacy_store(&path);
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let stored = decode_custom_paths(&text);
    let mut records = Vec::new();
    let mut kept = Vec::new();
    for path in &stored {
        if let Some(record) = inspect(Path::new(path)) {
            kept.push(record.subtitle.clone());
            records.push(record);
        }
    }
    if kept != stored {
        save_paths(&kept);
    }
    records
}

pub fn save(records: &[AppRecord]) {
    let paths = records
        .iter()
        .map(|record| record.subtitle.clone())
        .collect::<Vec<_>>();
    save_paths(&paths);
}

pub fn inspect(path: &Path) -> Option<AppRecord> {
    let path = normalize_dropped_path(path);
    #[cfg(windows)]
    {
        lunaseek_platform_windows::custom_app(&path)
    }
    #[cfg(not(windows))]
    {
        accept_path(host_os(), &path)
            .ok()
            .map(CustomEntry::into_record)
    }
}

fn save_paths(paths: &[String]) {
    let Some(path) = store_path() else {
        eprintln!("LunaSeek: 无法定位本机共享配置目录");
        return;
    };
    if let Some(parent) = path.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            eprintln!("LunaSeek: 无法创建自定义程序目录：{error}");
            return;
        }
    }
    if let Err(error) = std::fs::write(path, encode_custom_paths(paths)) {
        eprintln!("LunaSeek: 无法保存自定义程序：{error}");
    }
}

fn migrate_legacy_store(destination: &Path) {
    #[cfg(windows)]
    {
        if destination.exists() {
            return;
        }
        let Some(base) = std::env::var_os("LOCALAPPDATA") else {
            return;
        };
        let legacy = PathBuf::from(base)
            .join("LunaSeek")
            .join("custom-apps.json");
        if !legacy.is_file() {
            return;
        }
        if let Some(parent) = destination.parent() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                eprintln!("LunaSeek: 无法创建本机共享配置目录：{error}");
                return;
            }
        }
        if let Err(error) = std::fs::copy(&legacy, destination) {
            eprintln!("LunaSeek: 无法迁移自定义程序配置：{error}");
        }
    }
    #[cfg(not(windows))]
    {
        let _ = destination;
    }
}

fn store_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        return lunaseek_platform_windows::shared_config_dir()
            .map(|base| base.join("LunaSeek").join("custom-apps.json"));
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        return Some(
            home.join("Library")
                .join("Application Support")
                .join("LunaSeek")
                .join("custom-apps.json"),
        );
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share"));
        Some(base.join("lunaseek").join("custom-apps.json"))
    }
}
