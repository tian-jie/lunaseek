use std::path::{Path, PathBuf};

use lunaseek_core::{decode_custom_paths, encode_custom_paths, normalize_dropped_path, AppRecord};

#[cfg(not(windows))]
use lunaseek_core::{accept_path, host_os, CustomEntry};

pub fn load() -> Vec<AppRecord> {
    let text = std::fs::read_to_string(store_path()).unwrap_or_default();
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
    let path = store_path();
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

fn store_path() -> PathBuf {
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        return base.join("LunaSeek").join("custom-apps.json");
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        return home
            .join("Library")
            .join("Application Support")
            .join("LunaSeek")
            .join("custom-apps.json");
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share"));
        base.join("lunaseek").join("custom-apps.json")
    }
}
