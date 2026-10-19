#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lunaseek_core::{AppId, AppRecord, Snapshot};
use lunaseek_ui::{MainWindow, ResultRow};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

#[cfg(target_os = "macos")]
mod macos_icons;

fn main() -> Result<(), slint::PlatformError> {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("skia-opengl".into())
        .select()?;

    let ui = MainWindow::new()?;
    let snapshot = Arc::new(Mutex::new(Snapshot::default()));
    let icons: IconMap = Arc::new(Mutex::new(HashMap::new()));
    let indexing = Arc::new(AtomicBool::new(true));
    let history = HashMap::new();
    let shown_hits = Rc::new(RefCell::new(Vec::<AppRecord>::new()));
    ui.set_dark(system_dark());
    bind_query(
        &ui,
        snapshot.clone(),
        icons.clone(),
        indexing.clone(),
        history,
        shown_hits.clone(),
    )?;
    let catalog = start_catalog(ui.as_weak(), snapshot, icons, indexing)?;
    bind_window(&ui, shown_hits, catalog.clone());
    let hotkey_ui = ui.as_weak();
    let _hotkey = start_hotkey(move || {
        let weak = hotkey_ui.clone();
        let catalog = catalog.clone();
        if let Err(error) = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                toggle(&ui, &catalog);
            }
        }) {
            eprintln!("LunaSeek: 无法处理全局快捷键：{error}");
        }
    });
    ui.show()?;
    finish_startup(ui.as_weak(), 0);
    // 隐藏最后一个窗口时，默认事件循环会直接退出。启动器要常驻，等热键再打开。
    slint::run_event_loop_until_quit()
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

#[derive(Clone)]
struct CatalogRefresh {
    #[cfg(target_os = "macos")]
    handle: lunaseek_platform_macos::CatalogRefresh,
    #[cfg(test)]
    requests: Arc<std::sync::atomic::AtomicUsize>,
}

impl CatalogRefresh {
    fn request_scan(&self) {
        #[cfg(test)]
        self.requests.fetch_add(1, Ordering::Relaxed);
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
    history: HashMap<AppId, lunaseek_core::HistoryScore>,
    shown_hits: Rc<RefCell<Vec<AppRecord>>>,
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
        {
            let snapshot = snapshot.lock().unwrap_or_else(|poison| {
                eprintln!("LunaSeek: 应用索引锁已损坏，正在恢复快照");
                poison.into_inner()
            });
            let icons = icons.lock().unwrap_or_else(|poison| {
                eprintln!("LunaSeek: 应用图标锁已损坏，正在恢复缓存");
                poison.into_inner()
            });
            apply_query(
                &ui,
                &snapshot,
                &icons,
                indexing.load(Ordering::Relaxed),
                &history,
                &shown_hits,
                &text,
                &mut cache.borrow_mut(),
            );
        }
        #[cfg(target_os = "macos")]
        icon_loader.request(&shown_hits.borrow());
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
    text: &str,
    cache: &mut QueryCache,
) {
    if indexing && !text.trim().is_empty() && snapshot.records.is_empty() {
        ui.set_notice("正在建立索引".into());
    } else {
        ui.set_notice(String::new().into());
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let hits = cache.search.search(snapshot, history, text, 8, now);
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
        matched.iter().any(|record| record.id.0 == *id)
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
                        !record.launch_file.is_empty()
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        can_reveal_app(&record.launch_file)
                    }
                },
                has_icon,
                icon,
            }
        })
        .collect();
    *shown_hits.borrow_mut() = matched;
    ui.set_results(ModelRc::from(Rc::new(VecModel::from(rows))));
    ui.set_selected(0);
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
) -> Result<CatalogRefresh, slint::PlatformError> {
    #[cfg(target_os = "macos")]
    let (handle, requests) = lunaseek_platform_macos::catalog_requests();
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
                    let loaded = load_app_icons(&icon_records);
                    *icons.lock().unwrap_or_else(|poison| {
                        eprintln!("LunaSeek: 应用图标锁已损坏，正在恢复");
                        poison.into_inner()
                    }) = loaded;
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
            #[cfg(not(target_os = "macos"))]
            publish(installed_apps());
        })
        .map_err(|error| slint::PlatformError::Other(format!("无法启动应用索引线程：{error}")))?;
    Ok(CatalogRefresh {
        #[cfg(target_os = "macos")]
        handle,
        #[cfg(test)]
        requests: Default::default(),
    })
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
    if query.is_empty() {
        return;
    }
    let selected = ui.get_selected();
    ui.invoke_query_changed(query);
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

fn bind_window(ui: &MainWindow, shown_hits: Rc<RefCell<Vec<AppRecord>>>, catalog: CatalogRefresh) {
    let dismiss_ui = ui.as_weak();
    ui.on_dismiss(move || {
        if let Some(ui) = dismiss_ui.upgrade() {
            hide_launcher(&ui);
        }
    });
    let activate_ui = ui.as_weak();
    let activate_hits = shown_hits.clone();
    let activate_catalog = catalog.clone();
    ui.on_activate(move |index, elevated| {
        let Some(ui) = activate_ui.upgrade() else {
            return;
        };
        let record = activate_hits.borrow().get(index as usize).cloned();
        let Some(record) = record else {
            return;
        };
        open_selected(&ui, &record, elevated, &activate_catalog);
    });
    let folder_ui = ui.as_weak();
    ui.on_open_folder(move |index| {
        let Some(ui) = folder_ui.upgrade() else {
            return;
        };
        let record = shown_hits.borrow().get(index as usize).cloned();
        let Some(record) = record else {
            return;
        };
        if !can_reveal_app(&record.launch_file) {
            ui.set_notice("无法打开所在文件夹".into());
            return;
        }
        reveal_folder(&ui, &record.launch_file, &catalog);
    });
    let close_ui = ui.as_weak();
    ui.window().on_close_requested(move || {
        if let Some(ui) = close_ui.upgrade() {
            hide_launcher(&ui);
        }
        slint::CloseRequestResponse::KeepWindowShown
    });

    let generation = Rc::new(Cell::new(0u64));
    let accepted_focus = Rc::new(Cell::new(false));
    let watch_ui = ui.as_weak();
    let generation_for_event = generation.clone();
    let accepted_focus_for_event = accepted_focus.clone();
    ui.window().on_winit_window_event(move |_, event| {
        use slint::winit_030::winit::event::WindowEvent;
        let Some(ui) = watch_ui.upgrade() else {
            return slint::winit_030::EventResult::Propagate;
        };
        match event {
            WindowEvent::Focused(true) => {
                accepted_focus_for_event.set(true);
                generation_for_event.set(generation_for_event.get().wrapping_add(1));
                ui.invoke_focus_query();
            }
            WindowEvent::Focused(false) if !accepted_focus_for_event.get() => {}
            WindowEvent::Resized(_) => {
                refresh_window_translucency(&ui);
            }
            WindowEvent::Focused(false) => {
                let ticket = generation_for_event.get().wrapping_add(1);
                generation_for_event.set(ticket);
                let weak = ui.as_weak();
                let generation = generation_for_event.clone();
                slint::Timer::single_shot(Duration::from_millis(120), move || {
                    if generation.get() != ticket {
                        return;
                    }
                    if foreground_is_ime() {
                        return;
                    }
                    if let Some(ui) = weak.upgrade() {
                        hide_launcher(&ui);
                    }
                });
            }
            _ => {}
        }
        slint::winit_030::EventResult::Propagate
    });
}

fn open_selected(ui: &MainWindow, record: &AppRecord, elevated: bool, catalog: &CatalogRefresh) {
    if elevated && !record.can_elevate {
        ui.set_notice("无法以管理员运行".into());
        return;
    }
    let file = record.launch_file.clone();
    let args = record.launch_args.clone();
    let query = ui.get_query().to_string();
    let selected = ui.get_selected();
    let weak = ui.as_weak();
    let catalog = catalog.clone();
    std::thread::spawn(move || {
        let outcome = launch_app(&file, &args, elevated);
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
                    ui.set_notice("无法打开这个应用".into());
                    ui.invoke_focus_query();
                }
            }
        });
    });
    hide_launcher(ui);
}

enum LaunchReport {
    Started,
    Cancelled,
    Failed,
}

#[cfg(windows)]
fn launch_app(file: &str, args: &str, elevated: bool) -> LaunchReport {
    use lunaseek_platform_windows::LaunchOutcome;
    match lunaseek_platform_windows::launch(file, args, elevated) {
        LaunchOutcome::Started => LaunchReport::Started,
        LaunchOutcome::Cancelled => LaunchReport::Cancelled,
        LaunchOutcome::Failed => LaunchReport::Failed,
    }
}

#[cfg(target_os = "macos")]
fn launch_app(file: &str, args: &str, elevated: bool) -> LaunchReport {
    if elevated || !args.is_empty() {
        eprintln!("LunaSeek: macOS 应用不支持管理员模式或额外启动参数");
        return LaunchReport::Failed;
    }
    match lunaseek_platform_macos::launch_application(file) {
        Ok(()) => LaunchReport::Started,
        Err(error) => {
            eprintln!("LunaSeek: 无法启动应用 {file}：{error}");
            LaunchReport::Failed
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn launch_app(_file: &str, _args: &str, _elevated: bool) -> LaunchReport {
    LaunchReport::Failed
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
                ui.set_notice("无法打开所在文件夹".into());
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

#[cfg(not(any(windows, target_os = "macos")))]
fn reveal_path(_path: &str) -> bool {
    false
}

fn hide_launcher(ui: &MainWindow) {
    ui.set_notice(String::new().into());
    ui.set_query(String::new().into());
    ui.set_results(ModelRc::from(Rc::new(VecModel::from(
        Vec::<ResultRow>::new(),
    ))));
    ui.set_selected(0);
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
    if let Err(error) = ui.show() {
        eprintln!("LunaSeek: 无法显示搜索窗口：{error}");
        return false;
    }
    catalog.request_scan();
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
        let y = origin.y + (size.height as f64 * 0.22) as i32;
        window.set_outer_position(PhysicalPosition::new(x, y));
    });
}

#[cfg(not(target_os = "macos"))]
fn hide_system_buttons(window: &slint::winit_030::winit::window::Window) {
    window.set_decorations(false);
    window.set_enabled_buttons(slint::winit_030::winit::window::WindowButtons::empty());
}

#[cfg(windows)]
fn refresh_window_translucency(ui: &MainWindow) {
    ui.window().with_winit_window(|window| {
        hide_system_buttons(window);
        window.set_transparent(true);
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return;
        };
        lunaseek_platform_windows::refresh_translucency(win32.hwnd.get() as isize);
    });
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
            lunaseek_platform_windows::apply_acrylic(win32.hwnd.get() as isize)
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
fn start_hotkey(on_press: impl Fn() + Send + Sync + 'static) {
    lunaseek_platform_windows::listen_alt_space(on_press);
}

#[cfg(target_os = "macos")]
fn start_hotkey(
    on_press: impl Fn() + Send + Sync + 'static,
) -> Option<lunaseek_platform_macos::GlobalHotKeyManager> {
    match lunaseek_platform_macos::listen_ctrl_option_space(on_press) {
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
fn start_hotkey(_on_press: impl FnMut() + Send + 'static) {}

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
        HashMap::new(),
        Rc::new(RefCell::new(Vec::new())),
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
