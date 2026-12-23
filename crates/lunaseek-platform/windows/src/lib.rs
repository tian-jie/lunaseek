//! Windows 窗口材质、系统主题、已安装程序索引和全局热键。

#![cfg(windows)]

mod autostart;
mod catalog;
mod hotkey;
mod icons;
mod instance;
mod launch_as_user;
mod tray;
mod tray_icon;
mod usage;
mod watch;

pub use autostart::{set_autostart, AUTOSTART_ARG};
pub use catalog::{custom_app, login_user_data_dir, scan_installed_apps, watch_start_menu};
pub use hotkey::Hotkey;
pub use icons::{load_icons, IconRgba};
pub use instance::{is_first_instance, show_running_instance};
pub use tray::TrayActions;
pub use usage::usage_marks;

use std::ffi::c_void;
use std::path::PathBuf;
use std::thread::JoinHandle;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmEnableBlurBehindWindow, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_NONE,
    DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWM_BB_BLURREGION, DWM_BB_ENABLE,
    DWM_BLURBEHIND,
};
use windows::Win32::Graphics::Gdi::{
    CreateRectRgn, CreateRoundRectRgn, DeleteObject, GetMonitorInfoW, MonitorFromPoint,
    MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_USERS, RRF_RT_REG_DWORD,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOLDERID_ProgramData, FileOpenDialog, IFileOpenDialog, SHGetKnownFolderPath, ShellExecuteW,
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_STRICTFILETYPES,
    KF_FLAG_DEFAULT, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetClientRect, GetCursorPos, GetForegroundWindow, GetMessageW, MSG,
    SW_SHOWNORMAL, WM_HOTKEY,
};

/// 本机所有用户共用的配置目录。走系统已知文件夹，不写死盘符。
pub fn shared_config_dir() -> Option<PathBuf> {
    unsafe { known_program_data() }.or_else(|| std::env::var_os("PROGRAMDATA").map(PathBuf::from))
}

unsafe fn known_program_data() -> Option<PathBuf> {
    let pwstr = SHGetKnownFolderPath(&FOLDERID_ProgramData, KF_FLAG_DEFAULT, None).ok()?;
    let path = pwstr.to_string().ok().filter(|path| !path.is_empty());
    CoTaskMemFree(Some(pwstr.as_ptr().cast()));
    path.map(PathBuf::from)
}

/// 打开系统文件框，只列出可执行程序和快捷方式。取消时返回 `None`。
pub fn pick_executable(owner: isize) -> Option<PathBuf> {
    unsafe { open_executable_dialog(owner) }
}

unsafe fn open_executable_dialog(owner: isize) -> Option<PathBuf> {
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    let dialog: IFileOpenDialog =
        match CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) {
            Ok(dialog) => dialog,
            Err(error) => {
                eprintln!("LunaSeek: 无法打开文件选择框：{error}");
                return None;
            }
        };
    let spec = [COMDLG_FILTERSPEC {
        pszName: w!("程序 (*.exe; *.lnk)"),
        pszSpec: w!("*.exe;*.lnk"),
    }];
    if let Err(error) = dialog.SetFileTypes(&spec) {
        eprintln!("LunaSeek: 无法设置文件类型：{error}");
        return None;
    }
    let _ = dialog.SetFileTypeIndex(1);
    let _ = dialog.SetTitle(w!("添加程序"));
    if let Ok(options) = dialog.GetOptions() {
        let _ = dialog.SetOptions(
            options
                | FOS_FORCEFILESYSTEM
                | FOS_FILEMUSTEXIST
                | FOS_PATHMUSTEXIST
                | FOS_STRICTFILETYPES,
        );
    }
    let hwnd = HWND(owner as *mut c_void);
    let owner = if hwnd.0.is_null() { None } else { Some(hwnd) };
    if dialog.Show(owner).is_err() {
        return None;
    }
    let item = dialog.GetResult().ok()?;
    let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let path = name.to_string().ok();
    CoTaskMemFree(Some(name.as_ptr().cast()));
    path.filter(|path| !path.is_empty()).map(PathBuf::from)
}

/// 打开圆角模糊。`inset_px` 是阴影留白，模糊只铺在里面的圆角卡片上。
pub fn apply_acrylic(hwnd_bits: isize, inset_px: i32) -> bool {
    let hwnd = HWND(hwnd_bits as *mut c_void);
    unsafe {
        clear_rectangular_frame(hwnd);
        enable_rounded_blur(hwnd, inset_px)
    }
}

/// 模糊区域跟卡片对齐。留白里只画阴影，不把四个角涂成实心底。
pub fn round_blur_rect(
    width: i32,
    height: i32,
    inset: i32,
    diameter: i32,
) -> Option<(i32, i32, i32, i32, i32)> {
    if width <= 0 || height <= 0 {
        return None;
    }
    let inset = inset.max(0);
    let left = inset;
    let top = inset;
    let right = width - inset;
    let bottom = height - inset;
    if right <= left || bottom <= top {
        return None;
    }
    let span = (right - left).min(bottom - top);
    let diameter = diameter.clamp(0, span);
    Some((left, top, right, bottom, diameter))
}

/// 关掉矩形系统底和伸进客户区的边框，否则透明角会显示成实心灰。
unsafe fn clear_rectangular_frame(hwnd: HWND) {
    let corner = DWMWCP_DONOTROUND.0 as i32;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &corner as *const i32 as *const c_void,
        std::mem::size_of::<i32>() as u32,
    );
    let border = DWMWA_COLOR_NONE;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_BORDER_COLOR,
        &border as *const u32 as *const c_void,
        std::mem::size_of::<u32>() as u32,
    );
    let backdrop = DWMSBT_NONE.0 as i32;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_SYSTEMBACKDROP_TYPE,
        &backdrop as *const i32 as *const c_void,
        std::mem::size_of::<i32>() as u32,
    );
    let margins = MARGINS {
        cxLeftWidth: 0,
        cxRightWidth: 0,
        cyTopHeight: 0,
        cyBottomHeight: 0,
    };
    let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
}

/// 界面圆角是 25 逻辑像素，窗口区域用同样的直径，避免外框比内容更方。
pub fn corner_diameter_px(dpi: u32) -> i32 {
    let dpi = dpi.max(96);
    50 * dpi as i32 / 96
}

/// 模糊只发生在和界面一样的圆角里。圆角外面的像素保持透明，桌面从四个角透出来。
unsafe fn enable_rounded_blur(hwnd: HWND, inset_px: i32) -> bool {
    let mut rect = RECT::default();
    if GetClientRect(hwnd, &mut rect).is_err() {
        return false;
    }
    let width = rect.right;
    let height = rect.bottom;
    let Some((left, top, right, bottom, diameter)) = round_blur_rect(
        width,
        height,
        inset_px,
        corner_diameter_px(GetDpiForWindow(hwnd)),
    ) else {
        enable_per_pixel_alpha(hwnd);
        return false;
    };
    let region = CreateRoundRectRgn(left, top, right, bottom, diameter, diameter);
    if region.is_invalid() {
        enable_per_pixel_alpha(hwnd);
        return false;
    }
    let blur = DWM_BLURBEHIND {
        dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
        fEnable: true.into(),
        hRgnBlur: region,
        fTransitionOnMaximized: false.into(),
    };
    let ok = DwmEnableBlurBehindWindow(hwnd, &blur).is_ok();
    let _ = DeleteObject(region.into());
    if !ok {
        enable_per_pixel_alpha(hwnd);
    }
    ok
}

unsafe fn enable_per_pixel_alpha(hwnd: HWND) {
    let region = CreateRectRgn(0, 0, -1, -1);
    if region.is_invalid() {
        return;
    }
    let blur = DWM_BLURBEHIND {
        dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
        fEnable: true.into(),
        hRgnBlur: region,
        fTransitionOnMaximized: false.into(),
    };
    let _ = DwmEnableBlurBehindWindow(hwnd, &blur);
    let _ = DeleteObject(region.into());
}

/// 登录用户的主题。以其他管理员运行时不看管理员自己的设置。
pub fn system_uses_dark() -> bool {
    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    catalog::interactive_login_sid()
        .and_then(|sid| apps_use_light_theme(HKEY_USERS, &format!(r"{sid}\{KEY}")))
        .or_else(|| apps_use_light_theme(HKEY_CURRENT_USER, KEY))
        .is_some_and(|light| !light)
}

fn apps_use_light_theme(root: HKEY, key: &str) -> Option<bool> {
    unsafe {
        let mut value: u32 = 1;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = RegGetValueW(
            root,
            PCWSTR(wide(key).as_ptr()),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut c_void),
            Some(&mut size),
        );
        status.is_ok().then_some(value != 0)
    }
}

/// 前台窗口类名看起来像输入法界面时，搜索框失焦也不应关闭。
pub fn foreground_looks_like_ime() -> bool {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return false;
        }
        let mut class = [0u16; 256];
        let len = GetClassNameW(hwnd, &mut class);
        if len <= 0 {
            return false;
        }
        let name = String::from_utf16_lossy(&class[..len as usize]).to_ascii_lowercase();
        [
            "ime",
            "msctfime",
            "inputsite",
            "textinput",
            "cicero",
            "desktopwindowcontentbridge",
        ]
        .iter()
        .any(|needle| name.contains(needle))
    }
}

/// 在独立线程注册全局热键与通知区域图标。热键被占用时托盘仍在，并弹出通知。
pub fn listen(
    hotkey: Hotkey,
    hotkey_label: String,
    autostart: bool,
    problem: Option<String>,
    on_press: impl Fn() + Send + 'static,
    actions: TrayActions,
) -> JoinHandle<()> {
    std::thread::spawn(move || unsafe {
        let Some(hwnd) = tray::create_tray_host_window(actions, autostart) else {
            return;
        };
        let mut problems: Vec<String> = problem.into_iter().collect();
        if RegisterHotKey(Some(hwnd), 1, hotkey.modifiers, hotkey.key).is_err() {
            problems.push(format!(
                "{hotkey_label} 已被其他程序占用。可以在 config.toml 里换一个热键，再重新启动 LunaSeek。"
            ));
        }
        if !problems.is_empty() {
            tray::notify(hwnd, &problems.join("\n"));
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_HOTKEY {
                on_press();
            } else {
                let _ = windows::Win32::UI::WindowsAndMessaging::TranslateMessage(&msg);
                let _ = windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&msg);
            }
        }
    })
}

/// 显示器去掉任务栏后的区域，物理像素。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkArea {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

pub fn work_area_at_cursor() -> Option<WorkArea> {
    unsafe {
        let mut point = POINT::default();
        GetCursorPos(&mut point).ok()?;
        work_area(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST))
    }
}

pub fn work_area_of_window(hwnd_bits: isize) -> Option<WorkArea> {
    let hwnd = HWND(hwnd_bits as *mut c_void);
    unsafe { work_area(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)) }
}

unsafe fn work_area(monitor: HMONITOR) -> Option<WorkArea> {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
        return None;
    }
    let area = info.rcWork;
    Some(WorkArea {
        left: area.left,
        top: area.top,
        width: area.right - area.left,
        height: area.bottom - area.top,
    })
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchOutcome {
    Started,
    Cancelled,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchMode {
    /// 交互会话登录用户（Enter / 点击行）。
    LoginUser,
    /// 当前进程令牌（Ctrl+Enter）。
    ProcessUser,
    /// UAC 提权（盾牌按钮）。
    RunAs,
}

pub fn launch_mode_from_ui(mode: i32) -> LaunchMode {
    match mode {
        1 => LaunchMode::ProcessUser,
        2 => LaunchMode::RunAs,
        _ => LaunchMode::LoginUser,
    }
}

impl LaunchMode {
    pub fn from_ui(mode: i32) -> Self {
        launch_mode_from_ui(mode)
    }
}

pub fn classify_shell_result(code: isize, elevated: bool) -> LaunchOutcome {
    if code > 32 {
        LaunchOutcome::Started
    } else if elevated && code == 5 {
        LaunchOutcome::Cancelled
    } else {
        LaunchOutcome::Failed
    }
}

/// `dir` 是快捷方式记录的起始位置，为空时用目标所在目录。
pub fn launch(file: &str, args: &str, dir: &str, mode: LaunchMode) -> LaunchOutcome {
    match mode {
        LaunchMode::LoginUser => launch_as_user::launch_as_login_user(file, args, dir),
        LaunchMode::ProcessUser => shell_execute_open(file, args, dir),
        LaunchMode::RunAs => shell_execute(file, args, dir, true),
    }
}

pub(crate) fn shell_execute_open(file: &str, args: &str, dir: &str) -> LaunchOutcome {
    shell_execute(file, args, dir, false)
}

fn shell_execute(file: &str, args: &str, dir: &str, elevated: bool) -> LaunchOutcome {
    // ShellExecuteW expands variables in the file path, but passes arguments
    // through unchanged. Shortcut arguments such as "%windir%\System32\virtmgmt.msc"
    // must be expanded here, matching how Explorer launches a .lnk.
    // 索引路径来自 canonicalize，带 `\\?\`。CreateProcessWithTokenW 不接受这个前缀。
    let file_expanded = dos_path(&expand_environment(file));
    let file = wide(&file_expanded);
    let args = wide(&expand_environment(args));
    let cwd = wide(&working_directory_for_launch(&file_expanded, dir));
    let verb = wide(if elevated { "runas" } else { "open" });
    let code = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            if args.len() > 1 {
                PCWSTR(args.as_ptr())
            } else {
                PCWSTR::null()
            },
            PCWSTR(cwd.as_ptr()),
            SW_SHOWNORMAL,
        )
    };
    classify_shell_result(code.0 as isize, elevated)
}

/// 子进程工作目录：快捷方式「起始位置」，否则目标所在目录。
pub(crate) fn working_directory_for_launch(file: &str, dir: &str) -> String {
    use std::path::Path;

    if !dir.is_empty() && Path::new(dir).is_dir() {
        return dos_path(dir);
    }
    let mut file = dos_path(file);
    let is_shortcut = Path::new(&file)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"));
    if is_shortcut {
        if let Some(resolved) = catalog::resolve_shortcut_for_session(Path::new(&file)) {
            if !resolved.dir.is_empty() {
                return dos_path(&resolved.dir);
            }
            file = dos_path(&expand_environment(&resolved.file));
        }
    }
    Path::new(&file)
        .parent()
        .map(|dir| dir.to_string_lossy().into_owned())
        .filter(|dir| !dir.is_empty())
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|dir| dir.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| ".".to_string())
}
/// `canonicalize` 写出的 `\\?\` 前缀。`CreateProcessWithTokenW` 不接受它。
pub(crate) fn dos_path(path: &str) -> String {
    let Some(rest) = path.strip_prefix(r"\\?\") else {
        return path.to_string();
    };
    if let Some(unc) = rest.strip_prefix(r"UNC\") {
        return format!(r"\\{unc}");
    }
    rest.to_string()
}

pub fn reveal_in_folder(path: &str) -> LaunchOutcome {
    launch(
        "explorer.exe",
        &format!("/select,\"{path}\""),
        "",
        LaunchMode::LoginUser,
    )
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn expand_environment(value: &str) -> String {
    if value.is_empty() || !value.contains('%') {
        return value.to_string();
    }
    let source = wide(value);
    let mut capacity = source.len().saturating_mul(2).max(1);
    unsafe {
        loop {
            let mut buffer = vec![0u16; capacity];
            let written = ExpandEnvironmentStringsW(PCWSTR(source.as_ptr()), Some(&mut buffer));
            if written == 0 {
                return value.to_string();
            }
            let needed = written as usize;
            if needed <= capacity {
                let end = buffer
                    .iter()
                    .position(|unit| *unit == 0)
                    .unwrap_or(needed.saturating_sub(1));
                return String::from_utf16_lossy(&buffer[..end]);
            }
            capacity = needed;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        classify_shell_result, corner_diameter_px, dos_path, expand_environment,
        launch_mode_from_ui, round_blur_rect, shared_config_dir, working_directory_for_launch,
        LaunchMode, LaunchOutcome,
    };

    #[test]
    fn launch_working_directory_uses_executable_parent() {
        assert_eq!(
            working_directory_for_launch(r"C:\Apps\MyTool\bin\app.exe", ""),
            r"C:\Apps\MyTool\bin"
        );
    }

    #[test]
    fn launch_working_directory_strips_extended_prefix() {
        assert_eq!(
            working_directory_for_launch(r"\\?\C:\Apps\MyTool\bin\app.exe", ""),
            r"C:\Apps\MyTool\bin"
        );
    }

    #[test]
    fn recorded_start_directory_wins_unless_it_is_gone() {
        let dir = std::env::temp_dir();
        let dir = dir.to_string_lossy();
        assert_eq!(working_directory_for_launch(r"C:\Apps\app.exe", &dir), dir);
        assert_eq!(
            working_directory_for_launch(r"C:\Apps\app.exe", r"C:\no such directory"),
            r"C:\Apps"
        );
    }

    #[test]
    fn dos_path_strips_extended_local_and_unc_prefixes() {
        assert_eq!(
            dos_path(r"\\?\C:\Users\ktian01\AppData\Local\Programs\Microsoft VS Code\Code.exe"),
            r"C:\Users\ktian01\AppData\Local\Programs\Microsoft VS Code\Code.exe"
        );
        assert_eq!(
            dos_path(r"\\?\UNC\server\share\app.exe"),
            r"\\server\share\app.exe"
        );
        assert_eq!(
            dos_path(r"C:\Windows\System32\notepad.exe"),
            r"C:\Windows\System32\notepad.exe"
        );
    }

    #[test]
    fn shell_success_is_above_32() {
        assert_eq!(classify_shell_result(33, false), LaunchOutcome::Started);
    }

    #[test]
    fn elevated_access_denied_is_uac_cancel() {
        assert_eq!(classify_shell_result(5, true), LaunchOutcome::Cancelled);
    }

    #[test]
    fn missing_file_fails() {
        assert_eq!(classify_shell_result(2, false), LaunchOutcome::Failed);
    }

    #[test]
    fn expands_windir_inside_quoted_shortcut_arguments() {
        let expanded = expand_environment(r#""%windir%\System32\virtmgmt.msc""#);
        let folded = expanded.to_ascii_lowercase();
        assert!(folded.starts_with('"'));
        assert!(folded.ends_with(r#"\system32\virtmgmt.msc""#));
        assert!(!folded.contains("%windir%"));
    }

    #[test]
    fn shared_config_dir_uses_the_system_program_data_folder() {
        let dir = shared_config_dir().expect("ProgramData");
        assert!(dir.is_absolute());
        assert!(dir.is_dir());
        let from_env = std::env::var_os("PROGRAMDATA").map(std::path::PathBuf::from);
        if let Some(from_env) = from_env {
            assert_eq!(dir, from_env);
        }
        let local = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
        assert_ne!(Some(dir), local);
    }

    #[test]
    fn corner_diameter_matches_the_25px_content_radius() {
        assert_eq!(corner_diameter_px(96), 50);
        assert_eq!(corner_diameter_px(144), 75);
        assert_eq!(corner_diameter_px(192), 100);
        assert_eq!(corner_diameter_px(0), 50);
    }

    #[test]
    fn blur_region_stays_on_the_card_inside_the_shadow_pad() {
        assert_eq!(
            round_blur_rect(724, 116, 22, 50),
            Some((22, 22, 702, 94, 50))
        );
        assert_eq!(round_blur_rect(680, 72, 0, 50), Some((0, 0, 680, 72, 50)));
        assert_eq!(round_blur_rect(40, 40, 22, 50), None);
    }

    #[test]
    fn leaves_arguments_without_variables_unchanged() {
        let args = r#"/select,"C:\Windows""#;
        assert_eq!(expand_environment(args), args);
    }

    #[test]
    fn ui_launch_mode_mapping() {
        assert_eq!(launch_mode_from_ui(0), LaunchMode::LoginUser);
        assert_eq!(launch_mode_from_ui(1), LaunchMode::ProcessUser);
        assert_eq!(launch_mode_from_ui(2), LaunchMode::RunAs);
        assert_eq!(launch_mode_from_ui(99), LaunchMode::LoginUser);
    }
}
