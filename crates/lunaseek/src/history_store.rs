use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use lunaseek_core::{AppId, HistoryScore};

const WINDOW_MS: u64 = 30 * 24 * 60 * 60 * 1000;

pub fn recent_scores(now_ms: u64) -> HashMap<AppId, HistoryScore> {
    let Some(path) = store_path() else {
        return HashMap::new();
    };
    scores_at(&path, now_ms)
}

pub fn append(id: &str, now_ms: u64) {
    let Some(path) = store_path() else {
        return;
    };
    append_at(&path, id, now_ms);
}

fn store_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("LunaSeek").join("launches.txt"))
}

fn scores_at(path: &Path, now_ms: u64) -> HashMap<AppId, HistoryScore> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut kept = Vec::new();
    let mut scores = HashMap::new();
    for line in text.lines() {
        let Some((ms, id)) = line.split_once('\t') else {
            continue;
        };
        let Ok(ms) = ms.parse::<u64>() else {
            continue;
        };
        if id.is_empty() || now_ms.saturating_sub(ms) > WINDOW_MS {
            continue;
        }
        kept.push(format!("{ms}\t{id}"));
        let entry = scores.entry(AppId(id.to_string())).or_insert(HistoryScore {
            launches_30d: 0,
            last_launched_ms: 0,
        });
        entry.launches_30d = entry.launches_30d.saturating_add(1);
        entry.last_launched_ms = entry.last_launched_ms.max(ms);
    }
    let original = text.lines().filter(|line| !line.is_empty()).count();
    if kept.len() != original {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let body = if kept.is_empty() {
            String::new()
        } else {
            format!("{}\n", kept.join("\n"))
        };
        let _ = std::fs::write(path, body);
    }
    scores
}

fn append_at(path: &Path, id: &str, now_ms: u64) {
    if let Some(parent) = path.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            eprintln!("LunaSeek: 无法创建启动历史目录：{error}");
            return;
        }
    }
    let id = id.replace(['\n', '\r'], " ");
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        Ok(mut file) => {
            if let Err(error) = writeln!(file, "{now_ms}\t{id}") {
                eprintln!("LunaSeek: 无法写入启动历史：{error}");
            }
        }
        Err(error) => eprintln!("LunaSeek: 无法打开启动历史：{error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_launches_count_and_old_ones_drop() {
        let root = std::env::temp_dir().join(format!(
            "lunaseek-history-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("launches.txt");
        let now = WINDOW_MS + 5_000;
        append_at(&path, "old", 1);
        append_at(&path, "code", now - 1_000);
        append_at(&path, "code", now);
        let scores = scores_at(&path, now);
        assert_eq!(scores[&AppId("code".to_string())].launches_30d, 2);
        assert_eq!(scores[&AppId("code".to_string())].last_launched_ms, now);
        assert!(!scores.contains_key(&AppId("old".to_string())));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("old"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
