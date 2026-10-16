use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lunaseek_core::{search, AppId, AppRecord, Snapshot};
use lunaseek_ui::{MainWindow, ResultRow};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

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
    );
    bind_window(&ui, shown_hits);
    start_catalog(ui.as_weak(), snapshot, icons, indexing);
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
        shown.invoke_focus_query();
        shown.window().with_winit_window(|window| {
            window.focus_window();
        });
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

type IconMap = Arc<Mutex<HashMap<String, IconPixels>>>;

fn bind_query(
    ui: &MainWindow,
    snapshot: Arc<Mutex<Snapshot>>,
    icons: IconMap,
    indexing: Arc<AtomicBool>,
    history: HashMap<AppId, lunaseek_core::HistoryScore>,
    shown_hits: Rc<RefCell<Vec<AppRecord>>>,
) {
    let weak = ui.as_weak();
    ui.on_query_changed(move |text| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let snapshot = snapshot.lock().unwrap_or_else(|poison| poison.into_inner());
        let icons = icons.lock().unwrap_or_else(|poison| poison.into_inner());
        apply_query(
            &ui,
            &snapshot,
            &icons,
            indexing.load(Ordering::Relaxed),
            &history,
            &shown_hits,
            &text,
        );
    });
}

fn apply_query(
    ui: &MainWindow,
    snapshot: &Snapshot,
    icons: &HashMap<String, IconPixels>,
    indexing: bool,
    history: &HashMap<AppId, lunaseek_core::HistoryScore>,
    shown_hits: &RefCell<Vec<AppRecord>>,
    text: &str,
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
    let hits = search(snapshot, history, text, 8, now);
    let matched: Vec<AppRecord> = hits
        .iter()
        .filter_map(|hit| snapshot.records.iter().find(|record| record.id == hit.id))
        .cloned()
        .collect();
    let rows: Vec<ResultRow> = matched
        .iter()
        .map(|record| {
            let (has_icon, icon) = row_icon(icons, &record.id.0);
            ResultRow {
                title: record.title.clone().into(),
                subtitle: record.subtitle.clone().into(),
                can_elevate: record.can_elevate,
                can_open_folder: std::path::Path::new(&record.launch_file).is_file(),
                has_icon,
                icon,
            }
        })
        .collect();
    *shown_hits.borrow_mut() = matched;
    ui.set_results(ModelRc::from(Rc::new(VecModel::from(rows))));
    ui.set_selected(0);
}

fn row_icon(icons: &HashMap<String, IconPixels>, id: &str) -> (bool, Image) {
    let Some(icon) = icons.get(id) else {
        return (false, Image::default());
    };
    let expected = (icon.width as usize)
        .checked_mul(icon.height as usize)
        .and_then(|pixels| pixels.checked_mul(4));
    if expected != Some(icon.pixels.len()) {
        return (false, Image::default());
    }
    let buffer =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&icon.pixels, icon.width, icon.height);
    (true, Image::from_rgba8(buffer))
}

fn start_catalog(
    weak: slint::Weak<MainWindow>,
    snapshot: Arc<Mutex<Snapshot>>,
    icons: IconMap,
    indexing: Arc<AtomicBool>,
) {
    std::thread::spawn(move || {
        let records = installed_apps();
        if let Ok(mut slot) = snapshot.lock() {
            *slot = Snapshot { records: records.clone() };
        }
        indexing.store(false, Ordering::Relaxed);
        let weak_for_records = weak.clone();
        let _ = slint::invoke_from_event_loop(move || refresh_current_query(&weak_for_records));
        let loaded = load_app_icons(&records);
        if let Ok(mut slot) = icons.lock() {
            *slot = loaded;
        }
        let _ = slint::invoke_from_event_loop(move || refresh_current_query(&weak));
    });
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

#[cfg(not(windows))]
fn installed_apps() -> Vec<AppRecord> {
    Vec::new()
}

#[cfg(windows)]
fn load_app_icons(records: &[AppRecord]) -> HashMap<String, IconPixels> {
    lunaseek_platform_windows::load_icons(records)
        .into_iter()
        .map(|icon| {
            (
                icon.id,
                IconPixels {
                    width: icon.width,
                    height: icon.height,
                    pixels: icon.pixels,
                },
            )
        })
        .collect()
}

#[cfg(not(windows))]
fn load_app_icons(_records: &[AppRecord]) -> HashMap<String, IconPixels> {
    HashMap::new()
}

fn bind_window(ui: &MainWindow, shown_hits: Rc<RefCell<Vec<AppRecord>>>) {
    let dismiss_ui = ui.as_weak();
    ui.on_dismiss(move || {
        if let Some(ui) = dismiss_ui.upgrade() {
            hide_launcher(&ui);
        }
    });
    let activate_ui = ui.as_weak();
    let activate_hits = shown_hits.clone();
    ui.on_activate(move |index, elevated| {
        let Some(ui) = activate_ui.upgrade() else {
            return;
        };
        let record = activate_hits.borrow().get(index as usize).cloned();
        let Some(record) = record else {
            return;
        };
        open_selected(&ui, &record, elevated);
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
        if !std::path::Path::new(&record.launch_file).is_file() {
            ui.set_notice("无法打开所在文件夹".into());
            return;
        }
        reveal_folder(&ui, &record.launch_file);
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

    let hotkey_ui = ui.as_weak();
    start_hotkey(move || {
        let weak = hotkey_ui.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                toggle(&ui);
            }
        });
    });
}

fn open_selected(ui: &MainWindow, record: &AppRecord, elevated: bool) {
    if elevated && !record.can_elevate {
        ui.set_notice("无法以管理员运行".into());
        return;
    }
    let file = record.launch_file.clone();
    let args = record.launch_args.clone();
    let query = ui.get_query().to_string();
    let selected = ui.get_selected();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let outcome = launch_app(&file, &args, elevated);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            match outcome {
                LaunchReport::Started | LaunchReport::Cancelled => {}
                LaunchReport::Failed => {
                    let _ = ui.show();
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

#[cfg(not(windows))]
fn launch_app(_file: &str, _args: &str, _elevated: bool) -> LaunchReport {
    LaunchReport::Failed
}

fn reveal_folder(ui: &MainWindow, path: &str) {
    let path = path.to_string();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let opened = reveal_path(&path);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if !opened {
                let _ = ui.show();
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

#[cfg(not(windows))]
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

fn toggle(ui: &MainWindow) {
    if ui.window().is_visible() {
        hide_launcher(ui);
        return;
    }
    let _ = ui.show();
    position_window(ui);
    refresh_window_translucency(ui);
    ui.invoke_focus_query();
    ui.window().with_winit_window(|window| {
        hide_system_buttons(window);
        window.focus_window();
    });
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

#[cfg(not(windows))]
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
            lunaseek_platform_macos::apply_vibrancy(appkit.ns_view.as_ptr())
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
fn start_hotkey(on_press: impl FnMut() + Send + 'static) {
    lunaseek_platform_windows::listen_alt_space(on_press);
}

#[cfg(target_os = "macos")]
fn start_hotkey(_on_press: impl FnMut() + Send + 'static) {}

#[cfg(target_os = "linux")]
fn start_hotkey(_on_press: impl FnMut() + Send + 'static) {}
