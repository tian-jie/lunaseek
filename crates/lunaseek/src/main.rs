#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod config;
mod custom_store;
mod history_store;

use config::{Config, Theme};
use lunaseek_core::{AppId, AppRecord, Snapshot};
use lunaseek_ui::{CustomRow, CustomShelf, MainWindow, ResultRow};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

#[cfg(target_os = "macos")]
mod macos_icons;

/// 汉字回落字体。系统区域是英文时，DirectWrite 会把整个汉字脚本交给日文字体
/// （Yu Gothic / MS Gothic）。那两套字体有「无法打开个用」，没有「这」「应」，
/// 缺的字就会画成方框。简体界面改用微软雅黑。
fn prefer_simplified_chinese_fallback() {
    #[cfg(windows)]
    {
        use slint::fontique_011::fontique::{FallbackKey, Script};
        let mut collection = slint::fontique_011::shared_collection();
        let yahei = [
            "Microsoft YaHei UI",
            "Microsoft YaHei",
            "DengXian",
            "SimSun",
        ]
        .into_iter()
        .find_map(|name| collection.family_id(name));
        let Some(yahei) = yahei else {
            eprintln!("LunaSeek: 没有找到简体中文字体，界面缺字无法回落");
            return;
        };
        let script = Script::from_bytes(*b"Hani");
        if !collection.set_fallbacks(FallbackKey::new(script, None), std::iter::once(yahei)) {
            eprintln!("LunaSeek: 无法把汉字回落字体设为微软雅黑");
        }
    }
}

/// 本次运行的配置。改配置文件后下次启动才生效，所以只读一次。
static CONFIG: OnceLock<Config> = OnceLock::new();

fn config() -> &'static Config {
    CONFIG.get_or_init(Config::default)
}

/// 随登录启动时只常驻，不弹出搜索窗口。
fn started_at_login() -> bool {
    #[cfg(windows)]
    {
        std::env::args_os().any(|arg| arg == lunaseek_platform_windows::AUTOSTART_ARG)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let hidden = started_at_login();
    #[cfg(windows)]
    if !lunaseek_platform_windows::is_first_instance() {
        if !hidden {
            lunaseek_platform_windows::show_running_instance();
        }
        return Ok(());
    }
    let (loaded, config_problem) = config::load();
    let _ = CONFIG.set(loaded);

    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("skia-opengl".into())
        .select()?;
    prefer_simplified_chinese_fallback();

    let ui = MainWindow::new()?;
    let shelf = Rc::new(CustomShelf::new()?);
    #[cfg(windows)]
    {
        // 18px 模糊加 4px 下移，留白必须盖住阴影，否则会被窗口边裁掉。
        ui.set_shadow_pad(22.0);
        shelf.set_shadow_pad(22.0);
    }
    shelf.set_dark(use_dark());
    let snapshot = Arc::new(Mutex::new(Snapshot::default()));
    let icons: IconMap = Arc::new(Mutex::new(HashMap::new()));
    let indexing = Arc::new(AtomicBool::new(true));
    let history = Arc::new(Mutex::new(HashMap::new()));
    let shown_hits = Rc::new(RefCell::new(Vec::<AppRecord>::new()));
    let custom = Arc::new(Mutex::new(custom_store::load()));
    {
        let records = custom
            .lock()
            .unwrap_or_else(|poison| {
                eprintln!("LunaSeek: 自定义程序锁已损坏，正在恢复");
                poison.into_inner()
            })
            .clone();
        *snapshot.lock().unwrap_or_else(|poison| {
            eprintln!("LunaSeek: 应用索引锁已损坏，正在恢复快照");
            poison.into_inner()
        }) = Snapshot {
            records: records.clone(),
        };
        #[cfg(windows)]
        {
            *icons.lock().unwrap_or_else(|poison| {
                eprintln!("LunaSeek: 应用图标锁已损坏，正在恢复");
                poison.into_inner()
            }) = load_app_icons(&records);
        }
    }
    ui.set_dark(use_dark());
    bind_query(
        &ui,
        snapshot.clone(),
        icons.clone(),
        indexing.clone(),
        history.clone(),
        shown_hits.clone(),
        custom.clone(),
        shelf.clone(),
    )?;
    let catalog = start_catalog(
        ui.as_weak(),
        snapshot.clone(),
        icons.clone(),
        indexing,
        custom.clone(),
        history.clone(),
    )?;
    bind_window(
        &ui,
        &shelf,
        shown_hits,
        catalog.clone(),
        snapshot,
        icons,
        custom,
        history,
    );
    let hotkey_ui = ui.as_weak();
    let _hotkey = start_hotkey(config_problem, move |summon| {
        let weak = hotkey_ui.clone();
        let catalog = catalog.clone();
        if let Err(error) = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                match summon {
                    Summon::Toggle => toggle(&ui, &catalog),
                    Summon::Show if ui.window().is_visible() => focus_launcher(&ui),
                    Summon::Show => {
                        show_launcher(&ui, &catalog);
                    }
                }
            }
        }) {
            eprintln!("LunaSeek: 无法处理全局快捷键：{error}");
        }
    });
    if !hidden {
        ui.show()?;
        finish_startup(ui.as_weak(), 0);
    }
    // 隐藏最后一个窗口时，默认事件循环会直接退出。启动器要常驻，等热键再打开。
    slint::run_event_loop_until_quit()
}

#[derive(Clone, Copy)]
enum Summon {
    /// 全局热键：显示或隐藏。
    Toggle,
    /// 托盘菜单，或又启动了一次 LunaSeek：总是显示。
    #[cfg_attr(not(windows), allow(dead_code))]
    Show,
}

fn finish_startup(weak: slint::Weak<MainWindow>, attempt: u8) {
    slint::Timer::single_shot(Duration::from_millis(16), move || {
        let Some(shown) = weak.upgrade() else {
            return;
        };
        let ready = shown.window().with_winit_window(|_| true).unwrap_or(false);
        if !ready && attempt < 30 {
            finish_startup(shown.as_weak(), attempt + 1);
            return;
        }
        let acrylic = apply_native_effects(&shown);
        shown.set_acrylic(acrylic);
        position_window(&shown);
        focus_launcher(&shown);
        if let Ok(query) = std::env::var("LUNASEEK_QUERY") {
            shown.set_query(query.as_str().into());
            shown.invoke_query_changed(query.as_str().into());
        }
    });
}

struct IconPixels {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

type IconMap = Arc<Mutex<HashMap<String, Arc<IconPixels>>>>;

struct CachedImage {
    pixels: Arc<IconPixels>,
    image: Image,
}

#[derive(Default)]
struct QueryCache {
    search: lunaseek_core::SearchSession,
    images: HashMap<String, CachedImage>,
}

struct ScanWake {
    flag: AtomicBool,
    lock: Mutex<()>,
    cvar: Condvar,
}

impl ScanWake {
    fn new() -> Self {
        Self {
            flag: AtomicBool::new(false),
            lock: Mutex::new(()),
            cvar: Condvar::new(),
        }
    }

    fn request(&self) {
        let _guard = self.lock.lock().unwrap_or_else(|poison| {
            eprintln!("LunaSeek: 索引刷新锁已损坏，正在恢复");
            poison.into_inner()
        });
        self.flag.store(true, Ordering::Release);
        self.cvar.notify_one();
    }

    /// 等到有刷新请求，或超过 `timeout`。返回 true 表示期间有请求。
    fn wait_timeout(&self, timeout: Duration) -> bool {
        let mut guard = self.lock.lock().unwrap_or_else(|poison| {
            eprintln!("LunaSeek: 索引刷新锁已损坏，正在恢复");
            poison.into_inner()
        });
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if self.flag.swap(false, Ordering::AcqRel) {
                return true;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, status) = self
                .cvar
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|poison| {
                    eprintln!("LunaSeek: 索引刷新锁已损坏，正在恢复");
                    poison.into_inner()
                });
            guard = next;
            if status.timed_out() && !self.flag.swap(false, Ordering::AcqRel) {
                return false;
            }
        }
    }

    /// 空闲 `idle` 后返回；如果提前收到请求，再等连续 `quiet` 的静默期，避免安装过程中扫到半个快捷方式。
    fn wait_for_quiet(&self, idle: Duration, quiet: Duration) {
        if !self.wait_timeout(idle) {
            return;
        }
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_secs(2) && self.wait_timeout(quiet) {}
    }
}

#[derive(Clone)]
struct CatalogRefresh {
    #[cfg(windows)]
    request: Arc<ScanWake>,
    #[cfg(target_os = "macos")]
    handle: lunaseek_platform_macos::CatalogRefresh,
    #[cfg(test)]
    requests: Arc<std::sync::atomic::AtomicUsize>,
}

impl CatalogRefresh {
    fn request_scan(&self) {
        #[cfg(test)]
        self.requests.fetch_add(1, Ordering::Relaxed);
        #[cfg(windows)]
        self.request.request();
        #[cfg(target_os = "macos")]
        if let Err(error) = self.handle.request_scan() {
            eprintln!("LunaSeek: 无法请求应用索引刷新：{error}");
        }
    }
}

fn bind_query(
    ui: &MainWindow,
    snapshot: Arc<Mutex<Snapshot>>,
    icons: IconMap,
    indexing: Arc<AtomicBool>,
    history: Arc<Mutex<HashMap<AppId, lunaseek_core::HistoryScore>>>,
    shown_hits: Rc<RefCell<Vec<AppRecord>>>,
    custom: Arc<Mutex<Vec<AppRecord>>>,
    shelf: Rc<CustomShelf>,
) -> Result<(), slint::PlatformError> {
    let weak = ui.as_weak();
    let cache = RefCell::new(QueryCache::default());
    #[cfg(target_os = "macos")]
    let icon_loader = macos_icons::IconLoader::new(weak.clone(), snapshot.clone(), icons.clone())
        .map_err(|error| {
        slint::PlatformError::Other(format!("无法启动应用图标线程：{error}"))
    })?;
    ui.on_query_changed(move |text| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let history_scores = history
            .lock()
            .unwrap_or_else(|poison| {
                eprintln!("LunaSeek: 使用频率锁已损坏，正在恢复");
                poison.into_inner()
            })
            .clone();
        {
            let snapshot = snapshot.lock().unwrap_or_else(|poison| {
                eprintln!("LunaSeek: 应用索引锁已损坏，正在恢复快照");
                poison.into_inner()
            });
            let icons = icons.lock().unwrap_or_else(|poison| {
                eprintln!("LunaSeek: 应用图标锁已损坏，正在恢复缓存");
                poison.into_inner()
            });
            let custom_records = custom.lock().unwrap_or_else(|poison| {
                eprintln!("LunaSeek: 自定义程序锁已损坏，正在恢复");
                poison.into_inner()
            });
            apply_query(
                &ui,
                &snapshot,
                &icons,
                indexing.load(Ordering::Relaxed),
                &history_scores,
                &shown_hits,
                &custom_records,
                &text,
                shelf.as_ref(),
                &mut cache.borrow_mut(),
            );
        }
        #[cfg(target_os = "macos")]
        {
            let mut requested = shown_hits.borrow().clone();
            requested.extend(
                custom
                    .lock()
                    .unwrap_or_else(|poison| {
                        eprintln!("LunaSeek: 自定义程序锁已损坏，正在恢复");
                        poison.into_inner()
                    })
                    .iter()
                    .cloned(),
            );
            icon_loader.request(&requested);
        }
    });
    Ok(())
}

fn apply_query(
    ui: &MainWindow,
    snapshot: &Snapshot,
    icons: &HashMap<String, Arc<IconPixels>>,
    indexing: bool,
    history: &HashMap<AppId, lunaseek_core::HistoryScore>,
    shown_hits: &RefCell<Vec<AppRecord>>,
    custom: &[AppRecord],
    text: &str,
    shelf: &CustomShelf,
    cache: &mut QueryCache,
) {
    if indexing && !text.trim().is_empty() && snapshot.records.is_empty() {
        ui.set_notice("正在建立索引".into());
    } else {
        ui.set_notice(String::new().into());
    }
    ui.set_notice_pinned(false);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let hits = cache
        .search
        .search(snapshot, history, text, config().max_results, now);
    let matched: Vec<AppRecord> = hits
        .iter()
        .filter_map(|hit| snapshot.records.iter().find(|record| record.id == hit.id))
        .cloned()
        .collect();
    if !indexing && !text.trim().is_empty() && matched.is_empty() {
        ui.set_notice(if snapshot.records.is_empty() {
            "未找到已安装应用，请检查索引日志".into()
        } else {
            "未找到匹配的应用".into()
        });
    }
    cache.images.retain(|id, cached| {
        (matched.iter().any(|record| record.id.0 == *id)
            || custom.iter().any(|record| record.id.0 == *id))
            && icons
                .get(id)
                .is_some_and(|pixels| Arc::ptr_eq(pixels, &cached.pixels))
    });
    let rows: Vec<ResultRow> = matched
        .iter()
        .map(|record| {
            let (has_icon, icon) = row_icon(icons, &mut cache.images, &record.id.0);
            ResultRow {
                title: record.title.clone().into(),
                subtitle: record.subtitle.clone().into(),
                can_elevate: record.can_elevate,
                can_open_folder: {
                    #[cfg(target_os = "macos")]
                    {
                        !reveal_target(record).is_empty()
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        can_reveal_app(reveal_target(record))
                    }
                },
                has_icon,
                icon,
            }
        })
        .collect();
    *shown_hits.borrow_mut() = matched;
    ui.set_results(ModelRc::from(Rc::new(VecModel::from(rows))));
    fit_list(ui);
    if ui.get_custom_open() {
        shelf.set_shelf_height(shelf_outer_height(ui, f64::from(ui.get_list_viewport())));
    }
    let apps = ModelRc::from(Rc::new(VecModel::from(custom_rows(custom, icons, cache))));
    shelf.set_custom_apps(apps);
    ui.set_selected(0);
}

fn custom_rows(
    records: &[AppRecord],
    icons: &HashMap<String, Arc<IconPixels>>,
    cache: &mut QueryCache,
) -> Vec<CustomRow> {
    records
        .iter()
        .map(|record| {
            let (has_icon, icon) = row_icon(icons, &mut cache.images, &record.id.0);
            CustomRow {
                title: record.title.clone().into(),
                has_icon,
                icon,
            }
        })
        .collect()
}

/// 按结果条数和提示行重新算列表高度，不超出工作区。
fn fit_list(ui: &MainWindow) {
    let rows = ui.get_results().row_count();
    let (viewport, _) = lunaseek_core::list_viewport(rows, work_list_px(ui));
    ui.set_list_viewport(viewport as f32);
}

/// 告诉用户刚才的操作没有成功。保留到下一次输入或窗口关闭。
fn pin_notice(ui: &MainWindow, text: slint::SharedString) {
    ui.set_notice(text);
    ui.set_notice_pinned(true);
    fit_list(ui);
}

fn work_list_px(ui: &MainWindow) -> u32 {
    ui.window()
        .with_winit_window(|window| {
            let height = window_work_height(window)?;
            Some(lunaseek_core::max_list_px(
                height / window.scale_factor().max(0.1),
                f64::from(ui.get_shadow_pad()),
                !ui.get_notice().is_empty(),
            ))
        })
        .flatten()
        .unwrap_or(16 * 56)
}

/// 窗口所在显示器的可用高度，物理像素。Windows 上不含任务栏。
fn window_work_height(window: &slint::winit_030::winit::window::Window) -> Option<f64> {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(RawWindowHandle::Win32(win32)) = window.window_handle().map(|h| h.as_raw()) {
            if let Some(area) =
                lunaseek_platform_windows::work_area_of_window(win32.hwnd.get() as isize)
            {
                return Some(f64::from(area.height));
            }
        }
    }
    window
        .current_monitor()
        .or_else(|| window.primary_monitor())
        .map(|monitor| f64::from(monitor.size().height))
}

fn row_icon(
    icons: &HashMap<String, Arc<IconPixels>>,
    images: &mut HashMap<String, CachedImage>,
    id: &str,
) -> (bool, Image) {
    let Some(icon) = icons.get(id) else {
        return (false, Image::default());
    };
    if let Some(cached) = images.get(id) {
        if Arc::ptr_eq(icon, &cached.pixels) {
            return (true, cached.image.clone());
        }
    }
    let expected = (icon.width as usize)
        .checked_mul(icon.height as usize)
        .and_then(|pixels| pixels.checked_mul(4));
    if expected != Some(icon.pixels.len()) {
        eprintln!("LunaSeek: 应用图标像素尺寸无效：{id}");
        return (false, Image::default());
    }
    let buffer =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&icon.pixels, icon.width, icon.height);
    let image = Image::from_rgba8(buffer);
    images.insert(
        id.into(),
        CachedImage {
            pixels: icon.clone(),
            image: image.clone(),
        },
    );
    (true, image)
}

fn start_catalog(
    weak: slint::Weak<MainWindow>,
    snapshot: Arc<Mutex<Snapshot>>,
    icons: IconMap,
    indexing: Arc<AtomicBool>,
    custom: Arc<Mutex<Vec<AppRecord>>>,
    history: Arc<Mutex<HashMap<AppId, lunaseek_core::HistoryScore>>>,
) -> Result<CatalogRefresh, slint::PlatformError> {
    #[cfg(target_os = "macos")]
    let (handle, requests) = lunaseek_platform_macos::catalog_requests();
    #[cfg(windows)]
    let request = Arc::new(ScanWake::new());
    #[cfg(windows)]
    let thread_request = Arc::clone(&request);
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = icons;
    std::thread::Builder::new()
        .name("lunaseek-app-index".into())
        .spawn(move || {
            #[cfg(target_os = "macos")]
            let error_ui = weak.clone();
            #[cfg(target_os = "macos")]
            let error_indexing = indexing.clone();
            let publish = move |records: Vec<AppRecord>| {
                let fresh_custom = custom_store::load();
                {
                    let mut custom_records = custom.lock().unwrap_or_else(|poison| {
                        eprintln!("LunaSeek: 自定义程序锁已损坏，正在恢复");
                        poison.into_inner()
                    });
                    *custom_records = fresh_custom.clone();
                }
                let records = lunaseek_core::merge_installed(records, &fresh_custom);
                refresh_history(&history, &records);
                #[cfg(target_os = "macos")]
                let ids: std::collections::HashSet<_> =
                    records.iter().map(|record| record.id.0.clone()).collect();
                #[cfg(windows)]
                let icon_records = records.clone();
                if !publish_catalog(&weak, &snapshot, &indexing, records) {
                    return false;
                }
                #[cfg(target_os = "macos")]
                icons
                    .lock()
                    .unwrap_or_else(|poison| {
                        eprintln!("LunaSeek: 应用图标锁已损坏，正在恢复缓存");
                        poison.into_inner()
                    })
                    .retain(|id, _| ids.contains(id));
                #[cfg(windows)]
                {
                    store_icons(&icons, &icon_records);
                    let weak = weak.clone();
                    if let Err(error) =
                        slint::invoke_from_event_loop(move || refresh_current_query(&weak))
                    {
                        eprintln!("LunaSeek: 无法更新应用图标：{error}");
                        return false;
                    }
                }
                true
            };
            #[cfg(target_os = "macos")]
            if let Err(error) = lunaseek_platform_macos::watch_installed_apps(publish, requests) {
                eprintln!("LunaSeek: 应用索引线程失败：{error}");
                error_indexing.store(false, Ordering::Relaxed);
                if let Err(error) = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = error_ui.upgrade() {
                        ui.set_notice("应用索引线程失败，请检查控制台日志".into());
                    }
                }) {
                    eprintln!("LunaSeek: 无法显示索引错误：{error}");
                }
            }
            #[cfg(windows)]
            {
                let wake = Arc::clone(&thread_request);
                lunaseek_platform_windows::watch_start_menu(move || wake.request());
                loop {
                    // 界面还没起来时刷新可能投递失败。快照已经换过，搜索仍读新索引，线程不能因此退出。
                    let _ = publish(installed_apps());
                    thread_request
                        .wait_for_quiet(Duration::from_secs(60), Duration::from_millis(300));
                }
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            publish(installed_apps());
        })
        .map_err(|error| slint::PlatformError::Other(format!("无法启动应用索引线程：{error}")))?;
    Ok(CatalogRefresh {
        #[cfg(windows)]
        request,
        #[cfg(target_os = "macos")]
        handle,
        #[cfg(test)]
        requests: Default::default(),
    })
}

fn refresh_history(
    history: &Mutex<HashMap<AppId, lunaseek_core::HistoryScore>>,
    records: &[AppRecord],
) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    #[cfg(windows)]
    let marks = lunaseek_platform_windows::usage_marks();
    #[cfg(not(windows))]
    let marks = Vec::new();
    let mut scores = lunaseek_core::history_from_usage(records, &marks);
    for (id, local) in history_store::recent_scores(now) {
        let entry = scores.entry(id).or_insert(lunaseek_core::HistoryScore {
            launches_30d: 0,
            last_launched_ms: 0,
        });
        entry.launches_30d = entry.launches_30d.saturating_add(local.launches_30d);
        entry.last_launched_ms = entry.last_launched_ms.max(local.last_launched_ms);
    }
    *history.lock().unwrap_or_else(|poison| {
        eprintln!("LunaSeek: 使用频率锁已损坏，正在恢复");
        poison.into_inner()
    }) = scores;
}

#[cfg(windows)]
fn store_icons(icons: &IconMap, records: &[AppRecord]) {
    let live: std::collections::HashSet<String> =
        records.iter().map(|record| record.id.0.clone()).collect();
    let missing = {
        let mut cache = icons.lock().unwrap_or_else(|poison| {
            eprintln!("LunaSeek: 应用图标锁已损坏，正在恢复");
            poison.into_inner()
        });
        cache.retain(|id, _| live.contains(id));
        records
            .iter()
            .filter(|record| !cache.contains_key(&record.id.0))
            .cloned()
            .collect::<Vec<_>>()
    };
    if missing.is_empty() {
        return;
    }
    let loaded = load_app_icons(&missing);
    icons
        .lock()
        .unwrap_or_else(|poison| {
            eprintln!("LunaSeek: 应用图标锁已损坏，正在恢复");
            poison.into_inner()
        })
        .extend(loaded);
}

fn publish_catalog(
    weak: &slint::Weak<MainWindow>,
    snapshot: &Arc<Mutex<Snapshot>>,
    indexing: &Arc<AtomicBool>,
    records: Vec<AppRecord>,
) -> bool {
    *snapshot.lock().unwrap_or_else(|poison| {
        eprintln!("LunaSeek: 应用索引锁已损坏，正在恢复快照");
        poison.into_inner()
    }) = Snapshot { records };
    indexing.store(false, Ordering::Relaxed);
    let weak = weak.clone();
    if let Err(error) = slint::invoke_from_event_loop(move || refresh_current_query(&weak)) {
        eprintln!("LunaSeek: 无法更新搜索结果：{error}");
        return false;
    }
    true
}

fn refresh_current_query(weak: &slint::Weak<MainWindow>) {
    let Some(ui) = weak.upgrade() else {
        return;
    };
    let query = ui.get_query();
    let selected = ui.get_selected();
    let pinned = ui.get_notice_pinned().then(|| ui.get_notice());
    ui.invoke_query_changed(query.clone());
    if let Some(notice) = pinned {
        pin_notice(&ui, notice);
    }
    if query.is_empty() {
        return;
    }
    let len = ui.get_results().row_count() as i32;
    if len > 0 {
        ui.set_selected(selected.clamp(0, len - 1));
    }
}

#[cfg(windows)]
fn installed_apps() -> Vec<AppRecord> {
    lunaseek_platform_windows::scan_installed_apps()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn installed_apps() -> Vec<AppRecord> {
    Vec::new()
}

fn can_reveal_app(path: &str) -> bool {
    let path = std::path::Path::new(path);
    path.is_file() || (cfg!(target_os = "macos") && path.is_dir())
}

fn reveal_target(record: &AppRecord) -> &str {
    if record.id.0.starts_with("custom:") && std::path::Path::new(&record.subtitle).exists() {
        return &record.subtitle;
    }
    &record.launch_file
}

fn remember_custom(
    snapshot: &Mutex<Snapshot>,
    custom: &Mutex<Vec<AppRecord>>,
    record: AppRecord,
) -> bool {
    let mut list = custom.lock().unwrap_or_else(|poison| {
        eprintln!("LunaSeek: 自定义程序锁已损坏，正在恢复");
        poison.into_inner()
    });
    if list.iter().any(|existing| existing.id == record.id) {
        return false;
    }
    list.push(record);
    custom_store::save(&list);
    let records = list.clone();
    drop(list);
    rebuild_custom_snapshot(snapshot, &records);
    true
}

fn forget_custom(snapshot: &Mutex<Snapshot>, custom: &Mutex<Vec<AppRecord>>, index: usize) -> bool {
    let mut list = custom.lock().unwrap_or_else(|poison| {
        eprintln!("LunaSeek: 自定义程序锁已损坏，正在恢复");
        poison.into_inner()
    });
    if index >= list.len() {
        return false;
    }
    list.remove(index);
    custom_store::save(&list);
    let records = list.clone();
    drop(list);
    rebuild_custom_snapshot(snapshot, &records);
    true
}

#[cfg(windows)]
fn pick_program_file(shelf: &CustomShelf) -> Option<std::path::PathBuf> {
    let owner = shelf
        .window()
        .with_winit_window(|window| {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            let Ok(handle) = window.window_handle() else {
                return 0;
            };
            let RawWindowHandle::Win32(win32) = handle.as_raw() else {
                return 0;
            };
            win32.hwnd.get() as isize
        })
        .unwrap_or(0);
    lunaseek_platform_windows::pick_executable(owner)
}

#[cfg(target_os = "macos")]
fn pick_program_file(_shelf: &CustomShelf) -> Option<std::path::PathBuf> {
    lunaseek_platform_macos::pick_executable()
}

#[cfg(target_os = "linux")]
fn pick_program_file(_shelf: &CustomShelf) -> Option<std::path::PathBuf> {
    lunaseek_platform_linux::pick_executable()
}

fn accept_dropped(
    ui: &MainWindow,
    snapshot: &Mutex<Snapshot>,
    custom: &Mutex<Vec<AppRecord>>,
    icons: &IconMap,
    path: &std::path::Path,
) {
    let Some(record) = custom_store::inspect(path) else {
        ui.invoke_query_changed(ui.get_query());
        pin_notice(ui, "无法添加".into());
        return;
    };
    if !remember_custom(snapshot, custom, record.clone()) {
        ui.invoke_query_changed(ui.get_query());
        pin_notice(ui, "已经添加过".into());
        return;
    }
    #[cfg(windows)]
    {
        let loaded = load_app_icons(std::slice::from_ref(&record));
        icons
            .lock()
            .unwrap_or_else(|poison| {
                eprintln!("LunaSeek: 应用图标锁已损坏，正在恢复");
                poison.into_inner()
            })
            .extend(loaded);
    }
    #[cfg(not(windows))]
    let _ = icons;
    ui.set_notice(String::new().into());
    ui.invoke_query_changed(ui.get_query());
}

fn rebuild_custom_snapshot(snapshot: &Mutex<Snapshot>, custom: &[AppRecord]) {
    let mut current = snapshot.lock().unwrap_or_else(|poison| {
        eprintln!("LunaSeek: 应用索引锁已损坏，正在恢复快照");
        poison.into_inner()
    });
    current
        .records
        .retain(|record| !record.id.0.starts_with("custom:"));
    current.records.extend(custom.iter().cloned());
}

#[cfg(windows)]
fn load_app_icons(records: &[AppRecord]) -> HashMap<String, Arc<IconPixels>> {
    lunaseek_platform_windows::load_icons(records)
        .into_iter()
        .map(|icon| {
            (
                icon.id,
                Arc::new(IconPixels {
                    width: icon.width,
                    height: icon.height,
                    pixels: icon.pixels,
                }),
            )
        })
        .collect()
}

fn bind_window(
    ui: &MainWindow,
    shelf: &Rc<CustomShelf>,
    shown_hits: Rc<RefCell<Vec<AppRecord>>>,
    catalog: CatalogRefresh,
    snapshot: Arc<Mutex<Snapshot>>,
    icons: IconMap,
    custom: Arc<Mutex<Vec<AppRecord>>>,
    history: Arc<Mutex<HashMap<AppId, lunaseek_core::HistoryScore>>>,
) {
    let dismiss_ui = ui.as_weak();
    ui.on_dismiss(move || {
        if let Some(ui) = dismiss_ui.upgrade() {
            hide_launcher(&ui);
        }
    });
    let activate_ui = ui.as_weak();
    let activate_hits = shown_hits.clone();
    let activate_catalog = catalog.clone();
    let activate_history = history.clone();
    ui.on_activate(move |index, launch_mode| {
        let Some(ui) = activate_ui.upgrade() else {
            return;
        };
        let record = activate_hits.borrow().get(index as usize).cloned();
        let Some(record) = record else {
            return;
        };
        open_selected(
            &ui,
            &record,
            launch_mode,
            &activate_catalog,
            &activate_history,
        );
    });
    let folder_ui = ui.as_weak();
    let folder_catalog = catalog.clone();
    ui.on_open_folder(move |index| {
        let Some(ui) = folder_ui.upgrade() else {
            return;
        };
        let record = shown_hits.borrow().get(index as usize).cloned();
        let Some(record) = record else {
            return;
        };
        let target = reveal_target(&record);
        if !can_reveal_app(target) {
            pin_notice(&ui, "无法打开所在文件夹".into());
            return;
        }
        reveal_folder(&ui, target, &folder_catalog);
    });
    let generation = Rc::new(Cell::new(0u64));
    let main_focused = Rc::new(Cell::new(false));
    let shelf_focused = Rc::new(Cell::new(false));
    let file_hover = Rc::new(Cell::new(false));
    let toggle_ui = ui.as_weak();
    let toggle_shelf = shelf.clone();
    let toggle_generation = generation.clone();
    let toggle_shelf_focused = shelf_focused.clone();
    ui.on_custom_toggled(move |open| {
        let Some(ui) = toggle_ui.upgrade() else {
            return;
        };
        toggle_generation.set(toggle_generation.get().wrapping_add(1));
        if open {
            toggle_shelf_focused.set(true);
            show_shelf(&ui, &toggle_shelf);
        } else {
            toggle_shelf_focused.set(false);
            let _ = toggle_shelf.hide();
        }
    });
    let hide_shelf = shelf.clone();
    let hide_shelf_focused = shelf_focused.clone();
    ui.on_hide_shelf(move || {
        hide_shelf_focused.set(false);
        let _ = hide_shelf.hide();
    });
    let custom_activate_ui = ui.as_weak();
    let custom_activate = custom.clone();
    let custom_activate_catalog = catalog.clone();
    let custom_activate_history = history.clone();
    let activate_shelf = shelf.clone();
    activate_shelf.on_activate_custom(move |index| {
        let Some(ui) = custom_activate_ui.upgrade() else {
            return;
        };
        let record = custom_activate
            .lock()
            .unwrap_or_else(|poison| {
                eprintln!("LunaSeek: 自定义程序锁已损坏，正在恢复");
                poison.into_inner()
            })
            .get(index as usize)
            .cloned();
        let Some(record) = record else {
            return;
        };
        open_selected(
            &ui,
            &record,
            0,
            &custom_activate_catalog,
            &custom_activate_history,
        );
    });
    let remove_ui = ui.as_weak();
    let remove_custom = custom.clone();
    let remove_snapshot = snapshot.clone();
    let remove_shelf = shelf.clone();
    remove_shelf.on_remove_custom(move |index| {
        let Some(ui) = remove_ui.upgrade() else {
            return;
        };
        if !forget_custom(&remove_snapshot, &remove_custom, index as usize) {
            return;
        }
        let query = ui.get_query();
        ui.invoke_query_changed(query);
    });
    let browse_ui = ui.as_weak();
    let browse_shelf = shelf.clone();
    let browse_snapshot = snapshot.clone();
    let browse_custom = custom.clone();
    let browse_icons = icons.clone();
    shelf.on_browse(move || {
        let Some(ui) = browse_ui.upgrade() else {
            return;
        };
        let Some(path) = pick_program_file(&browse_shelf) else {
            return;
        };
        accept_dropped(&ui, &browse_snapshot, &browse_custom, &browse_icons, &path);
    });
    let dismiss_shelf_ui = ui.as_weak();
    let dismiss_shelf = shelf.clone();
    let dismiss_hide = shelf.clone();
    let dismiss_generation = generation.clone();
    let dismiss_shelf_focused = shelf_focused.clone();
    dismiss_shelf.on_dismiss(move || {
        dismiss_generation.set(dismiss_generation.get().wrapping_add(1));
        dismiss_shelf_focused.set(false);
        let _ = dismiss_hide.hide();
        if let Some(ui) = dismiss_shelf_ui.upgrade() {
            ui.set_custom_open(false);
            focus_launcher(&ui);
        }
    });
    let close_ui = ui.as_weak();
    ui.window().on_close_requested(move || {
        if let Some(ui) = close_ui.upgrade() {
            hide_launcher(&ui);
        }
        slint::CloseRequestResponse::KeepWindowShown
    });

    let accepted_focus = Rc::new(Cell::new(false));
    let watch_ui = ui.as_weak();
    let generation_for_event = generation.clone();
    let main_focused_for_event = main_focused.clone();
    let shelf_focused_for_event = shelf_focused.clone();
    let accepted_focus_for_event = accepted_focus.clone();
    let file_hover_for_event = file_hover.clone();
    ui.window().on_winit_window_event(move |_, event| {
        use slint::winit_030::winit::event::WindowEvent;
        let Some(ui) = watch_ui.upgrade() else {
            return slint::winit_030::EventResult::Propagate;
        };
        match event {
            WindowEvent::Focused(true) => {
                accepted_focus_for_event.set(true);
                main_focused_for_event.set(true);
                generation_for_event.set(generation_for_event.get().wrapping_add(1));
                ui.invoke_focus_query();
            }
            WindowEvent::Focused(false) if !accepted_focus_for_event.get() => {}
            WindowEvent::HoveredFile(_) => {
                file_hover_for_event.set(true);
                generation_for_event.set(generation_for_event.get().wrapping_add(1));
            }
            WindowEvent::HoveredFileCancelled => {
                file_hover_for_event.set(false);
            }
            WindowEvent::Focused(false) => {
                main_focused_for_event.set(false);
                schedule_launcher_hide(
                    &ui,
                    &generation_for_event,
                    &main_focused_for_event,
                    &shelf_focused_for_event,
                    &file_hover_for_event,
                );
            }
            WindowEvent::Resized(_) => {
                refresh_window_translucency(&ui);
            }
            _ => {}
        }
        slint::winit_030::EventResult::Propagate
    });

    let shelf_for_event = shelf.clone();
    let shelf_watch = ui.as_weak();
    let shelf_generation = generation.clone();
    let shelf_main_focused = main_focused.clone();
    let shelf_self_focused = shelf_focused.clone();
    let shelf_hover = file_hover.clone();
    let drop_snapshot = snapshot.clone();
    let drop_custom = custom.clone();
    let drop_icons = icons;
    shelf.window().on_winit_window_event(move |_, event| {
        use slint::winit_030::winit::event::WindowEvent;
        let Some(ui) = shelf_watch.upgrade() else {
            return slint::winit_030::EventResult::Propagate;
        };
        match event {
            WindowEvent::Focused(true) => {
                shelf_self_focused.set(true);
                shelf_generation.set(shelf_generation.get().wrapping_add(1));
            }
            WindowEvent::Focused(false) => {
                shelf_self_focused.set(false);
                schedule_launcher_hide(
                    &ui,
                    &shelf_generation,
                    &shelf_main_focused,
                    &shelf_self_focused,
                    &shelf_hover,
                );
            }
            WindowEvent::HoveredFile(_) => {
                shelf_hover.set(true);
                shelf_generation.set(shelf_generation.get().wrapping_add(1));
                shelf_for_event.set_drop_active(true);
            }
            WindowEvent::HoveredFileCancelled => {
                shelf_hover.set(false);
                shelf_for_event.set_drop_active(false);
            }
            WindowEvent::DroppedFile(path) => {
                shelf_hover.set(false);
                shelf_generation.set(shelf_generation.get().wrapping_add(1));
                shelf_for_event.set_drop_active(false);
                accept_dropped(&ui, &drop_snapshot, &drop_custom, &drop_icons, path);
            }
            WindowEvent::Resized(_) => {
                refresh_shelf_translucency(&shelf_for_event);
            }
            _ => {}
        }
        slint::winit_030::EventResult::Propagate
    });
    let shelf_close = shelf.clone();
    let shelf_close_ui = ui.as_weak();
    shelf.window().on_close_requested(move || {
        let _ = shelf_close.hide();
        if let Some(ui) = shelf_close_ui.upgrade() {
            ui.set_custom_open(false);
        }
        slint::CloseRequestResponse::KeepWindowShown
    });
}

fn shelf_outer_height(ui: &MainWindow, viewport: f64) -> f32 {
    let notice = if ui.get_notice().is_empty() {
        0.0
    } else {
        24.0
    };
    let pad = f64::from(ui.get_shadow_pad());
    ((72.0 + viewport + notice + pad * 2.0).max(220.0 + pad * 2.0)) as f32
}

fn show_shelf(ui: &MainWindow, shelf: &CustomShelf) {
    shelf.set_shelf_height(shelf_outer_height(ui, f64::from(ui.get_list_viewport())));
    shelf.set_dark(ui.get_dark());
    shelf.set_acrylic(ui.get_acrylic());
    if let Err(error) = shelf.show() {
        eprintln!("LunaSeek: 无法显示自定义程序窗口：{error}");
        ui.set_custom_open(false);
        return;
    }
    position_shelf(ui, shelf);
    refresh_shelf_translucency(shelf);
    shelf.invoke_focus_shelf();
}

fn position_shelf(ui: &MainWindow, shelf: &CustomShelf) {
    let shadow_pad = ui.get_shadow_pad();
    ui.window().with_winit_window(|main| {
        shelf.window().with_winit_window(|popup| {
            use slint::winit_030::winit::dpi::PhysicalPosition;
            let Ok(pos) = main.outer_position() else {
                return;
            };
            let main_size = main.outer_size();
            let popup_size = popup.outer_size();
            let gap = (8.0 * main.scale_factor()) as i32;
            let pad = (f64::from(shadow_pad) * main.scale_factor()).round() as i32;
            let mut x = pos.x + main_size.width as i32 + gap - pad * 2;
            if let Some(monitor) = main.current_monitor().or_else(|| main.primary_monitor()) {
                let right = monitor.position().x + monitor.size().width as i32;
                if x + popup_size.width as i32 > right {
                    x = pos.x - gap - popup_size.width as i32 + pad * 2;
                }
            }
            popup.set_outer_position(PhysicalPosition::new(x, pos.y));
        });
    });
}

fn schedule_launcher_hide(
    ui: &MainWindow,
    generation: &Rc<Cell<u64>>,
    main_focused: &Rc<Cell<bool>>,
    shelf_focused: &Rc<Cell<bool>>,
    hovering: &Rc<Cell<bool>>,
) {
    let ticket = generation.get().wrapping_add(1);
    generation.set(ticket);
    let weak = ui.as_weak();
    let generation = generation.clone();
    let main_focused = main_focused.clone();
    let shelf_focused = shelf_focused.clone();
    let hovering = hovering.clone();
    slint::Timer::single_shot(Duration::from_millis(120), move || {
        if generation.get() != ticket || hovering.get() {
            return;
        }
        if main_focused.get() || shelf_focused.get() {
            return;
        }
        if foreground_is_ime() {
            return;
        }
        let Some(ui) = weak.upgrade() else {
            return;
        };
        // 扩展窗口开着时要去资源管理器拖文件，失焦不能把两个窗口收掉。
        if !hide_launcher_when_unfocused(ui.get_custom_open()) {
            return;
        }
        hide_launcher(&ui);
    });
}

fn hide_launcher_when_unfocused(custom_open: bool) -> bool {
    !custom_open
}

fn open_selected(
    ui: &MainWindow,
    record: &AppRecord,
    launch_mode: i32,
    catalog: &CatalogRefresh,
    history: &Arc<Mutex<HashMap<AppId, lunaseek_core::HistoryScore>>>,
) {
    let elevated = launch_mode == 2;
    if elevated && !record.can_elevate {
        pin_notice(ui, "无法以管理员运行".into());
        return;
    }
    let file = record.launch_file.clone();
    let args = record.launch_args.clone();
    let dir = record.launch_dir.clone();
    let app_id = record.id.clone();
    let query = ui.get_query().to_string();
    let selected = ui.get_selected();
    let weak = ui.as_weak();
    let catalog = catalog.clone();
    let history = history.clone();
    std::thread::spawn(move || {
        let outcome = launch_app(&file, &args, &dir, launch_mode);
        if outcome == LaunchReport::Started {
            note_launch(&history, &app_id);
        }
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            match outcome {
                LaunchReport::Started | LaunchReport::Cancelled => {}
                LaunchReport::Failed => {
                    if !show_launcher(&ui, &catalog) {
                        return;
                    }
                    ui.set_query(query.clone().into());
                    ui.invoke_query_changed(query.into());
                    ui.set_selected(selected);
                    pin_notice(&ui, "无法打开这个应用".into());
                    ui.invoke_focus_query();
                }
            }
        });
    });
    hide_launcher(ui);
}

fn note_launch(history: &Mutex<HashMap<AppId, lunaseek_core::HistoryScore>>, id: &AppId) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let mut scores = history.lock().unwrap_or_else(|poison| {
        eprintln!("LunaSeek: 使用频率锁已损坏，正在恢复");
        poison.into_inner()
    });
    history_store::append(&id.0, now);
    let entry = scores
        .entry(id.clone())
        .or_insert(lunaseek_core::HistoryScore {
            launches_30d: 0,
            last_launched_ms: 0,
        });
    entry.launches_30d = entry.launches_30d.saturating_add(1);
    entry.last_launched_ms = now;
}

#[derive(PartialEq, Eq)]
enum LaunchReport {
    Started,
    Cancelled,
    Failed,
}

#[cfg(windows)]
fn launch_app(file: &str, args: &str, dir: &str, launch_mode: i32) -> LaunchReport {
    use lunaseek_platform_windows::{LaunchMode, LaunchOutcome};
    let mode = LaunchMode::from_ui(launch_mode);
    match lunaseek_platform_windows::launch(file, args, dir, mode) {
        LaunchOutcome::Started => LaunchReport::Started,
        LaunchOutcome::Cancelled => LaunchReport::Cancelled,
        LaunchOutcome::Failed => LaunchReport::Failed,
    }
}

#[cfg(target_os = "macos")]
fn launch_app(file: &str, args: &str, _dir: &str, launch_mode: i32) -> LaunchReport {
    let elevated = launch_mode == 2;
    if elevated {
        eprintln!("LunaSeek: macOS 应用不支持管理员模式");
        return LaunchReport::Failed;
    }
    let path = std::path::Path::new(file);
    let bundle = path.is_dir()
        || path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"));
    if bundle {
        if !args.is_empty() {
            eprintln!("LunaSeek: macOS 应用包不支持额外启动参数");
            return LaunchReport::Failed;
        }
        match lunaseek_platform_macos::launch_application(file) {
            Ok(()) => LaunchReport::Started,
            Err(error) => {
                eprintln!("LunaSeek: 无法启动应用 {file}：{error}");
                LaunchReport::Failed
            }
        }
    } else {
        spawn_detached(file, args)
    }
}

#[cfg(target_os = "linux")]
fn launch_app(file: &str, args: &str, _dir: &str, launch_mode: i32) -> LaunchReport {
    let elevated = launch_mode == 2;
    if elevated {
        eprintln!("LunaSeek: Linux 应用不支持管理员模式");
        return LaunchReport::Failed;
    }
    let argv = lunaseek_core::split_command_args(args);
    if lunaseek_platform_linux::launch(file, &argv) {
        LaunchReport::Started
    } else {
        LaunchReport::Failed
    }
}

#[cfg(target_os = "macos")]
fn spawn_detached(file: &str, args: &str) -> LaunchReport {
    let argv = lunaseek_core::split_command_args(args);
    match std::process::Command::new(file)
        .args(&argv)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            LaunchReport::Started
        }
        Err(error) => {
            eprintln!("LunaSeek: 无法启动 {file}：{error}");
            LaunchReport::Failed
        }
    }
}

fn reveal_folder(ui: &MainWindow, path: &str, catalog: &CatalogRefresh) {
    let path = path.to_string();
    let weak = ui.as_weak();
    let catalog = catalog.clone();
    std::thread::spawn(move || {
        let opened = reveal_path(&path);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if !opened {
                if !show_launcher(&ui, &catalog) {
                    return;
                }
                pin_notice(&ui, "无法打开所在文件夹".into());
                ui.invoke_focus_query();
            }
        });
    });
    hide_launcher(ui);
}

#[cfg(windows)]
fn reveal_path(path: &str) -> bool {
    matches!(
        lunaseek_platform_windows::reveal_in_folder(path),
        lunaseek_platform_windows::LaunchOutcome::Started
    )
}

#[cfg(target_os = "macos")]
fn reveal_path(path: &str) -> bool {
    match lunaseek_platform_macos::reveal_in_finder(path) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("LunaSeek: 无法在 Finder 中显示应用 {path}：{error}");
            false
        }
    }
}

#[cfg(target_os = "linux")]
fn reveal_path(path: &str) -> bool {
    lunaseek_platform_linux::reveal_in_folder(path)
}

fn hide_launcher(ui: &MainWindow) {
    ui.set_custom_open(false);
    ui.invoke_hide_shelf();
    ui.set_notice(String::new().into());
    ui.set_notice_pinned(false);
    ui.set_query(String::new().into());
    ui.set_results(ModelRc::from(Rc::new(VecModel::from(
        Vec::<ResultRow>::new(),
    ))));
    ui.set_selected(0);
    ui.set_list_viewport(0.0);
    let _ = ui.hide();
}

fn toggle(ui: &MainWindow, catalog: &CatalogRefresh) {
    if ui.window().is_visible() {
        hide_launcher(ui);
        return;
    }
    show_launcher(ui, catalog);
}

fn show_launcher(ui: &MainWindow, catalog: &CatalogRefresh) -> bool {
    ui.set_list_viewport(0.0);
    if let Err(error) = ui.show() {
        eprintln!("LunaSeek: 无法显示搜索窗口：{error}");
        return false;
    }
    catalog.request_scan();
    ui.set_dark(use_dark());
    if ui.window().with_winit_window(|_| ()).is_none() {
        // 随登录启动后第一次唤起，系统窗口要到下一轮事件循环才建好。
        finish_startup(ui.as_weak(), 0);
        return true;
    }
    position_window(ui);
    refresh_window_translucency(ui);
    focus_launcher(ui);
    true
}

fn focus_launcher(ui: &MainWindow) {
    ui.window().with_winit_window(|window| {
        #[cfg(not(target_os = "macos"))]
        hide_system_buttons(window);
        window.focus_window();
        #[cfg(target_os = "macos")]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            match window.window_handle().map(|handle| handle.as_raw()) {
                Ok(RawWindowHandle::AppKit(appkit)) => {
                    if !lunaseek_platform_macos::focus_input(appkit.ns_view.as_ptr()) {
                        eprintln!("LunaSeek: 无法将键盘焦点交给搜索窗口");
                    }
                }
                handle => eprintln!("LunaSeek: 无法获取 macOS 窗口句柄：{handle:?}"),
            }
        }
    });
    ui.invoke_focus_query();
}

fn position_window(ui: &MainWindow) {
    #[cfg(windows)]
    if let Some(area) = lunaseek_platform_windows::work_area_at_cursor() {
        let width = f64::from(680.0 + 2.0 * ui.get_shadow_pad());
        ui.window().with_winit_window(|window| {
            use slint::winit_030::winit::dpi::PhysicalPosition;
            let place = || {
                let outer = (width * window.scale_factor()).round() as i32;
                let x = area.left + (area.width - outer) / 2;
                let y =
                    area.top + (f64::from(area.height) * lunaseek_core::LAUNCHER_TOP_RATIO) as i32;
                window.set_outer_position(PhysicalPosition::new(x, y));
            };
            let before = window.scale_factor();
            place();
            // 换到缩放不同的显示器后，窗口宽度变了，要重新居中。
            if window.scale_factor() != before {
                place();
            }
        });
        return;
    }
    ui.window().with_winit_window(|window| {
        use slint::winit_030::winit::dpi::PhysicalPosition;
        let Some(monitor) = window
            .current_monitor()
            .or_else(|| window.primary_monitor())
        else {
            return;
        };
        let origin = monitor.position();
        let size = monitor.size();
        let outer = window.outer_size();
        let x = origin.x + (size.width as i32 - outer.width as i32) / 2;
        let y = origin.y + (size.height as f64 * lunaseek_core::LAUNCHER_TOP_RATIO) as i32;
        window.set_outer_position(PhysicalPosition::new(x, y));
    });
}

#[cfg(not(target_os = "macos"))]
fn hide_system_buttons(window: &slint::winit_030::winit::window::Window) {
    window.set_decorations(false);
    window.set_enabled_buttons(slint::winit_030::winit::window::WindowButtons::empty());
}

#[cfg(windows)]
fn blur_inset(window: &slint::winit_030::winit::window::Window, pad: f32) -> i32 {
    (f64::from(pad) * window.scale_factor()).round() as i32
}

#[cfg(windows)]
fn refresh_shelf_translucency(shelf: &CustomShelf) {
    let pad = shelf.get_shadow_pad();
    let acrylic = shelf
        .window()
        .with_winit_window(|window| {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            hide_system_buttons(window);
            window.set_transparent(true);
            let Ok(handle) = window.window_handle() else {
                return false;
            };
            let RawWindowHandle::Win32(win32) = handle.as_raw() else {
                return false;
            };
            let inset = blur_inset(window, pad);
            lunaseek_platform_windows::apply_acrylic(win32.hwnd.get() as isize, inset)
        })
        .unwrap_or(false);
    shelf.set_acrylic(acrylic);
}

#[cfg(not(windows))]
fn refresh_shelf_translucency(shelf: &CustomShelf) {
    let _ = shelf;
}

#[cfg(windows)]
fn refresh_window_translucency(ui: &MainWindow) {
    ui.window()
        .with_winit_window(|window| window.set_transparent(true));
    ui.set_acrylic(apply_native_effects(ui));
}

#[cfg(target_os = "macos")]
pub(crate) fn refresh_window_translucency(ui: &MainWindow) {
    ui.set_acrylic(apply_native_effects(ui));
    // AppKit can remove frame siblings after the synchronous resize callback.
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::ZERO, move || {
        if let Some(ui) = weak.upgrade() {
            if ui.window().is_visible() {
                ui.set_acrylic(apply_native_effects(&ui));
            }
        }
    });
}

#[cfg(not(any(windows, target_os = "macos")))]
fn refresh_window_translucency(_ui: &MainWindow) {}

#[cfg(windows)]
fn apply_native_effects(ui: &MainWindow) -> bool {
    let pad = ui.get_shadow_pad();
    ui.window()
        .with_winit_window(|window| {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            let Ok(handle) = window.window_handle() else {
                return false;
            };
            let RawWindowHandle::Win32(win32) = handle.as_raw() else {
                return false;
            };
            hide_system_buttons(window);
            lunaseek_platform_windows::apply_acrylic(
                win32.hwnd.get() as isize,
                blur_inset(window, pad),
            )
        })
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn apply_native_effects(ui: &MainWindow) -> bool {
    ui.window()
        .with_winit_window(|window| {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            let Ok(handle) = window.window_handle() else {
                return false;
            };
            let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
                return false;
            };
            let applied = lunaseek_platform_macos::apply_vibrancy(appkit.ns_view.as_ptr());
            if !applied {
                eprintln!("LunaSeek: 无法设置 macOS 透明材质和圆角");
            }
            applied
        })
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn apply_native_effects(ui: &MainWindow) -> bool {
    let _ = ui;
    lunaseek_platform_linux::apply_compositor_blur()
}

fn use_dark() -> bool {
    match config().theme {
        Theme::System => system_dark(),
        Theme::Light => false,
        Theme::Dark => true,
    }
}

#[cfg(windows)]
fn system_dark() -> bool {
    lunaseek_platform_windows::system_uses_dark()
}

#[cfg(not(windows))]
fn system_dark() -> bool {
    false
}

#[cfg(windows)]
fn foreground_is_ime() -> bool {
    lunaseek_platform_windows::foreground_looks_like_ime()
}

#[cfg(not(windows))]
fn foreground_is_ime() -> bool {
    false
}

#[cfg(windows)]
fn start_hotkey(problem: Option<String>, summon: impl Fn(Summon) + Clone + Send + Sync + 'static) {
    use lunaseek_platform_windows::{Hotkey, TrayActions};
    let mut problem = problem;
    let mut label = config().hotkey.clone();
    let hotkey = Hotkey::parse(&label).unwrap_or_else(|| {
        problem = Some(format!(
            "config.toml 里的热键「{label}」无效，改用 {}。",
            config::DEFAULT_HOTKEY
        ));
        label = config::DEFAULT_HOTKEY.into();
        Hotkey::parse(config::DEFAULT_HOTKEY).expect("默认热键有效")
    });
    let mut autostart = config().autostart.unwrap_or(false);
    if let Some(enabled) = config().autostart {
        if let Err(error) = register_autostart(enabled) {
            autostart = false;
            problem = problem.or(Some(error));
        }
    }
    let toggle = summon.clone();
    lunaseek_platform_windows::listen(
        hotkey,
        label,
        autostart,
        problem,
        move || toggle(Summon::Toggle),
        TrayActions {
            show: Box::new(move || summon(Summon::Show)),
            set_autostart: Box::new(|enabled| {
                register_autostart(enabled)?;
                if config::store_autostart(enabled) {
                    Ok(())
                } else {
                    Err("无法写入 config.toml，下次启动会恢复原来的设置。".into())
                }
            }),
            exit: Box::new(|| {
                if let Err(error) = slint::invoke_from_event_loop(|| {
                    let _ = slint::quit_event_loop();
                }) {
                    eprintln!("LunaSeek: 无法退出：{error}");
                }
            }),
        },
    );
}

/// 调试版不登记，免得 `cargo run` 把 target 目录里的程序留在开机启动里。
#[cfg(windows)]
fn register_autostart(enabled: bool) -> Result<(), String> {
    if cfg!(debug_assertions) {
        return Ok(());
    }
    lunaseek_platform_windows::set_autostart(enabled)
}

#[cfg(target_os = "macos")]
fn start_hotkey(
    _problem: Option<String>,
    summon: impl Fn(Summon) + Send + Sync + 'static,
) -> Option<lunaseek_platform_macos::GlobalHotKeyManager> {
    match lunaseek_platform_macos::listen_ctrl_option_space(move || summon(Summon::Toggle)) {
        Ok(manager) => Some(manager),
        Err(error) => {
            eprintln!(
                "LunaSeek: Ctrl+Option+Space 注册失败：{error}。请检查系统键盘快捷键或其他应用是否占用。"
            );
            None
        }
    }
}

#[cfg(target_os = "linux")]
fn start_hotkey(_problem: Option<String>, _summon: impl Fn(Summon) + Send + 'static) {}

#[cfg(all(test, target_os = "macos"))]
#[allow(dead_code)]
pub(crate) fn verify_live_index_updates(ui: &MainWindow) -> std::thread::JoinHandle<()> {
    let (handle, _requests) = lunaseek_platform_macos::catalog_requests();
    let catalog = CatalogRefresh {
        handle,
        requests: Default::default(),
    };
    for (visible, requests) in [(false, 0), (true, 1), (false, 1), (true, 2)] {
        toggle(ui, &catalog);
        assert_eq!(ui.window().is_visible(), visible);
        assert_eq!(catalog.requests.load(Ordering::Relaxed), requests);
    }
    let snapshot = Arc::new(Mutex::new(Snapshot::default()));
    let indexing = Arc::new(AtomicBool::new(true));
    bind_query(
        ui,
        snapshot.clone(),
        Arc::new(Mutex::new(HashMap::new())),
        indexing.clone(),
        Arc::new(Mutex::new(HashMap::new())),
        Rc::new(RefCell::new(Vec::new())),
        Arc::new(Mutex::new(Vec::new())),
        Rc::new(CustomShelf::new().unwrap()),
    )
    .unwrap();
    ui.set_query("CatalogFixture".into());
    ui.invoke_query_changed(ui.get_query());
    assert_eq!(ui.get_results().row_count(), 0);
    assert_eq!(ui.get_notice(), "正在建立索引");
    slint::Timer::single_shot(Duration::from_secs(45), || {
        panic!("live index UI updates did not finish");
    });
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let record = |name: &str| AppRecord {
            id: AppId(name.into()),
            title: name.into(),
            subtitle: name.into(),
            keys: lunaseek_core::keys_from_names(name, name),
            launch_file: String::new(),
            launch_args: String::new(),
            launch_dir: String::new(),
            can_elevate: false,
        };
        let first = record("CatalogFixture One");
        let second = record("CatalogFixture Two");
        let stages = [
            (vec![first.clone()], vec![first.title.clone()]),
            (
                vec![first.clone(), second.clone()],
                vec![first.title, second.title.clone()],
            ),
            (vec![second.clone()], vec![second.title]),
            (vec![], vec![]),
        ];
        for (records, mut expected) in stages {
            assert!(publish_catalog(&weak, &snapshot, &indexing, records));
            let weak = weak.clone();
            let (sender, receiver) = std::sync::mpsc::sync_channel(0);
            slint::invoke_from_event_loop(move || {
                let ui = weak.upgrade().unwrap();
                assert_eq!(ui.get_query(), "CatalogFixture");
                let results = ui.get_results();
                let mut titles: Vec<_> = results.iter().map(|row| row.title.to_string()).collect();
                titles.sort();
                expected.sort();
                assert_eq!(
                    titles, expected,
                    "visible results must follow index additions and deletions"
                );
                assert_eq!(
                    ui.get_selected(),
                    0,
                    "selection must stay within the new results"
                );
                if results.row_count() == 2 {
                    ui.set_selected(1);
                }
                if !expected.is_empty() {
                    assert!(ui.get_notice().is_empty(), "indexing notice must disappear");
                }
                sender.send(()).unwrap();
            })
            .unwrap();
            receiver
                .recv_timeout(Duration::from_secs(30))
                .expect("UI did not acknowledge the index update within 30 seconds");
        }
        let name = "CatalogFixture Terminal";
        assert!(publish_catalog(
            &weak,
            &snapshot,
            &indexing,
            vec![AppRecord {
                id: AppId("macos:/System/Applications/Utilities/Terminal.app".into()),
                title: name.into(),
                keys: lunaseek_core::keys_from_names(name, "Terminal"),
                subtitle: String::new(),
                launch_file: "/System/Applications/Utilities/Terminal.app".into(),
                launch_args: String::new(),
                launch_dir: String::new(),
                can_elevate: false,
            }]
        ));
        slint::invoke_from_event_loop(move || verify_loaded_icon(weak, 0)).unwrap();
    })
}

#[cfg(all(test, target_os = "macos"))]
#[allow(dead_code)]
fn verify_loaded_icon(weak: slint::Weak<MainWindow>, attempt: u16) {
    let ui = weak.upgrade().unwrap();
    let row = ui
        .get_results()
        .row_data(0)
        .expect("Terminal must match the active query");
    if !row.has_icon && attempt < 600 {
        slint::Timer::single_shot(Duration::from_millis(50), move || {
            verify_loaded_icon(weak, attempt + 1)
        });
        return;
    }
    assert!(
        row.has_icon,
        "a real app icon must load asynchronously into visible results"
    );
    ui.set_query("".into());
    ui.invoke_query_changed("".into());
    ui.invoke_focus_query();
    let mut previous = None;
    for ch in "Terminal".chars() {
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::KeyPressed {
                text: ch.to_string().into(),
            });
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::KeyReleased {
                text: ch.to_string().into(),
            });
        let row = ui.get_results().row_data(0).unwrap();
        assert!(row.has_icon, "cached icons must not disappear while typing");
        if let Some(image) = previous {
            assert_eq!(
                row.icon, image,
                "typing must reuse the same Slint image, not upload it again"
            );
        }
        previous = Some(row.icon);
    }
    assert_eq!(ui.get_query(), "Terminal");
    slint::quit_event_loop().unwrap();
}

#[cfg(test)]
mod focus_hide_tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    use slint::ComponentHandle;

    use super::{
        hide_launcher_when_unfocused, show_launcher, CatalogRefresh, MainWindow, ScanWake,
    };

    #[test]
    fn open_custom_window_stays_up_when_another_app_is_clicked() {
        assert!(!hide_launcher_when_unfocused(true));
        assert!(hide_launcher_when_unfocused(false));
    }

    #[test]
    fn summon_collapses_a_leftover_result_list() {
        let ui = MainWindow::new().unwrap();
        ui.set_list_viewport(280.0);
        #[cfg(target_os = "macos")]
        let catalog = {
            let (handle, _requests) = lunaseek_platform_macos::catalog_requests();
            CatalogRefresh {
                handle,
                requests: Arc::new(AtomicUsize::new(0)),
            }
        };
        #[cfg(windows)]
        let catalog = CatalogRefresh {
            request: Arc::new(ScanWake::new()),
            requests: Arc::new(AtomicUsize::new(0)),
        };
        #[cfg(not(any(windows, target_os = "macos")))]
        let catalog = CatalogRefresh {
            requests: Arc::new(AtomicUsize::new(0)),
        };
        assert!(show_launcher(&ui, &catalog));
        assert_eq!(ui.get_list_viewport(), 0.0);
        let _ = ui.hide();
    }
}
