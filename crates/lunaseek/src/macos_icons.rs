use std::collections::{HashSet, VecDeque};
use std::io;
use std::sync::{Arc, Condvar, Mutex};

use super::{refresh_current_query, AppRecord, IconMap, IconPixels, MainWindow, Snapshot};

const CAPACITY: usize = 64;

struct IconRequest {
    id: String,
    path: String,
}

#[derive(Default)]
struct Requests {
    pending: Option<Vec<IconRequest>>,
    stopped: bool,
}

pub(super) struct IconLoader {
    requests: Arc<(Mutex<Requests>, Condvar)>,
}

impl IconLoader {
    pub(super) fn new(
        weak: slint::Weak<MainWindow>,
        snapshot: Arc<Mutex<Snapshot>>,
        icons: IconMap,
    ) -> io::Result<Self> {
        let requests = Arc::new((Mutex::new(Requests::default()), Condvar::new()));
        let worker = requests.clone();
        std::thread::Builder::new()
            .name("lunaseek-app-icons".into())
            .spawn(move || {
                if let Err(error) = lunaseek_platform_macos::set_background_priority(0) {
                    eprintln!("LunaSeek: 无法降低应用图标线程优先级：{error}");
                    return;
                }
                let (lock, ready) = &*worker;
                let mut recent = VecDeque::new();
                let mut failed = HashSet::new();
                loop {
                    let records = {
                        let mut state = lock.lock().unwrap_or_else(|poison| {
                            eprintln!("LunaSeek: 图标请求锁已损坏，停止图标线程");
                            let mut state = poison.into_inner();
                            state.stopped = true;
                            state
                        });
                        while state.pending.is_none() && !state.stopped {
                            state = ready.wait(state).unwrap_or_else(|poison| {
                                eprintln!("LunaSeek: 图标等待锁已损坏，停止图标线程");
                                let mut state = poison.into_inner();
                                state.stopped = true;
                                state
                            });
                        }
                        if state.stopped {
                            return;
                        }
                        state.pending.take().expect("pending icon request")
                    };
                    failed.retain(|id| records.iter().any(|record| record.id == *id));
                    let mut changed = false;
                    for record in records {
                        {
                            let state = lock.lock().unwrap_or_else(|poison| {
                                eprintln!("LunaSeek: 图标请求锁已损坏，正在恢复");
                                poison.into_inner()
                            });
                            if state.stopped {
                                return;
                            }
                            if state.pending.is_some() {
                                break;
                            }
                        }
                        let id = record.id;
                        if let Some(oldest) = touch_recent(&mut recent, id.clone()) {
                            icons
                                .lock()
                                .unwrap_or_else(|poison| {
                                    eprintln!("LunaSeek: 应用图标锁已损坏，正在恢复缓存");
                                    poison.into_inner()
                                })
                                .remove(&oldest);
                            failed.remove(&oldest);
                        }
                        let cached = icons
                            .lock()
                            .unwrap_or_else(|poison| {
                                eprintln!("LunaSeek: 应用图标锁已损坏，正在恢复缓存");
                                poison.into_inner()
                            })
                            .contains_key(&id);
                        if cached || failed.contains(&id) {
                            continue;
                        }
                        match lunaseek_platform_macos::load_application_icon(&record.path) {
                            Ok(icon) => {
                                let current = snapshot.lock().unwrap_or_else(|poison| {
                                    eprintln!("LunaSeek: 应用索引锁已损坏，正在恢复快照");
                                    poison.into_inner()
                                });
                                if !current.records.iter().any(|record| record.id.0 == id) {
                                    continue;
                                }
                                icons
                                    .lock()
                                    .unwrap_or_else(|poison| {
                                        eprintln!("LunaSeek: 应用图标锁已损坏，正在恢复缓存");
                                        poison.into_inner()
                                    })
                                    .insert(
                                        id,
                                        Arc::new(IconPixels {
                                            width: icon.width,
                                            height: icon.height,
                                            pixels: icon.pixels,
                                        }),
                                    );
                                changed = true;
                            }
                            Err(error) => {
                                eprintln!("LunaSeek: 无法读取应用图标 {}：{error}", record.path);
                                failed.insert(id);
                            }
                        }
                    }
                    if changed {
                        let weak = weak.clone();
                        if let Err(error) =
                            slint::invoke_from_event_loop(move || refresh_current_query(&weak))
                        {
                            eprintln!("LunaSeek: 无法更新应用图标：{error}");
                            return;
                        }
                    }
                }
            })?;
        Ok(Self { requests })
    }

    pub(super) fn request(&self, records: &[AppRecord]) {
        let (lock, ready) = &*self.requests;
        let mut state = lock.lock().unwrap_or_else(|poison| {
            eprintln!("LunaSeek: 图标请求锁已损坏，正在恢复");
            poison.into_inner()
        });
        state.pending = Some(
            records
                .iter()
                .filter(|record| {
                    record.id.0.starts_with("macos:") || record.id.0.starts_with("custom:")
                })
                .take(64)
                .map(|record| IconRequest {
                    id: record.id.0.clone(),
                    path: record.launch_file.clone(),
                })
                .collect(),
        );
        ready.notify_one();
    }
}

fn touch_recent(recent: &mut VecDeque<String>, id: String) -> Option<String> {
    recent.retain(|cached| cached != &id);
    recent.push_back(id);
    if recent.len() > CAPACITY {
        recent.pop_front()
    } else {
        None
    }
}

impl Drop for IconLoader {
    fn drop(&mut self) {
        let (lock, ready) = &*self.requests;
        let mut state = lock.lock().unwrap_or_else(|poison| {
            eprintln!("LunaSeek: 图标请求锁已损坏，正在停止");
            poison.into_inner()
        });
        state.stopped = true;
        ready.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::super::AppId;
    use super::*;

    #[test]
    fn rapid_requests_keep_only_the_latest_batch() {
        let loader = IconLoader {
            requests: Arc::new((Mutex::new(Requests::default()), Condvar::new())),
        };
        for index in 0..10_000 {
            loader.request(&[AppRecord {
                id: AppId(format!("macos:/Applications/{index}.app")),
                title: String::new(),
                keys: lunaseek_core::keys_from_names("", ""),
                subtitle: String::new(),
                launch_file: format!("/Applications/{index}.app"),
                launch_args: String::new(),
                launch_dir: String::new(),
                can_elevate: false,
            }]);
        }
        let state = loader.requests.0.lock().unwrap();
        let batch = state.pending.as_ref().unwrap();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].path, "/Applications/9999.app");
    }

    #[test]
    fn recent_icons_are_bounded_and_revisiting_updates_recency() {
        let mut recent = VecDeque::new();
        for index in 0..CAPACITY {
            assert!(touch_recent(&mut recent, index.to_string()).is_none());
        }
        assert!(touch_recent(&mut recent, "0".into()).is_none());
        assert_eq!(
            touch_recent(&mut recent, "new".into()).as_deref(),
            Some("1")
        );
        assert_eq!(recent.len(), CAPACITY);
        for index in 0..10_000 {
            touch_recent(&mut recent, format!("icon-{index}"));
            assert_eq!(recent.len(), CAPACITY);
        }
    }
}
