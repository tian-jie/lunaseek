//! Windows 窗口材质、系统主题、已安装程序索引和全局热键。

#![cfg(windows)]

mod catalog;
mod icons;

pub use catalog::scan_installed_apps;
pub use icons::{load_icons, IconRgba};

use std::ffi::c_void;
use std::thread::JoinHandle;

use windows::core::{s, w, BOOL, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DwmEnableBlurBehindWindow, DwmSetWindowAttribute, DWM_BB_BLURREGION, DWM_BB_ENABLE,
    DWM_BLURBEHIND, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_NOREPEAT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetMessageW, MSG, SW_SHOWNORMAL, WM_HOTKEY,
};

const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[repr(C)]
struct WindowCompositionAttributeData {
    attribute: u32,
    data: *mut c_void,
    size: usize,
}

type SetWindowCompositionAttributeFn =
    unsafe extern "system" fn(hwnd: HWND, data: *mut WindowCompositionAttributeData) -> BOOL;

/// 打开 Acrylic。不把标题栏伸进客户区，否则系统会把最小化、最大化和关闭画进来。
pub fn apply_acrylic(hwnd_bits: isize) -> bool {
    let hwnd = HWND(hwnd_bits as *mut c_void);
    unsafe {
        let backdrop = DWMSBT_TRANSIENTWINDOW.0 as i32;
        let backdrop_ok = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        )
        .is_ok();
        let corner = DWMWCP_ROUND.0 as i32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );
        enable_per_pixel_alpha(hwnd);
        if backdrop_ok {
            return true;
        }
        apply_legacy_acrylic(hwnd)
    }
}

/// 窗口变高后重新打开逐像素透明。空的模糊区域表示整窗都走 alpha，而不是铺一块实心模糊。
pub fn refresh_translucency(hwnd_bits: isize) {
    let hwnd = HWND(hwnd_bits as *mut c_void);
    unsafe {
        enable_per_pixel_alpha(hwnd);
    }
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

unsafe fn apply_legacy_acrylic(hwnd: HWND) -> bool {
    let Ok(module) = GetModuleHandleW(w!("user32.dll")) else {
        return false;
    };
    let Some(symbol) = GetProcAddress(module, s!("SetWindowCompositionAttribute")) else {
        return false;
    };
    let set_attribute: SetWindowCompositionAttributeFn = std::mem::transmute(symbol);
    let mut policy = AccentPolicy {
        accent_state: ACCENT_ENABLE_ACRYLICBLURBEHIND,
        accent_flags: 2,
        gradient_color: 0xCC_1C_1C_1C,
        animation_id: 0,
    };
    let mut data = WindowCompositionAttributeData {
        attribute: WCA_ACCENT_POLICY,
        data: &mut policy as *mut AccentPolicy as *mut c_void,
        size: std::mem::size_of::<AccentPolicy>(),
    };
    set_attribute(hwnd, &mut data).as_bool()
}

pub fn system_uses_dark() -> bool {
    unsafe {
        let mut value: u32 = 1;
        let mut size = std::mem::size_of::<u32>() as u32;
        let ok = RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut c_void),
            Some(&mut size),
        );
        ok.is_ok() && value == 0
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

/// 在独立线程注册 `Alt+Space`。注册失败时打印冲突并返回，不退出进程。
pub fn listen_alt_space(mut on_press: impl FnMut() + Send + 'static) -> JoinHandle<()> {
    std::thread::spawn(move || unsafe {
        let modifiers = HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_NOREPEAT.0);
        if RegisterHotKey(None, 1, modifiers, u32::from(VK_SPACE.0)).is_err() {
            eprintln!("LunaSeek: Alt+Space 注册失败，可能已被其他程序占用。");
            return;
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_HOTKEY {
                on_press();
            }
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchOutcome {
    Started,
    Cancelled,
    Failed,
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

pub fn launch(file: &str, args: &str, elevated: bool) -> LaunchOutcome {
    // ShellExecuteW expands variables in the file path, but passes arguments
    // through unchanged. Shortcut arguments such as "%windir%\System32\virtmgmt.msc"
    // must be expanded here, matching how Explorer launches a .lnk.
    let file = wide(&expand_environment(file));
    let args = wide(&expand_environment(args));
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
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    classify_shell_result(code.0 as isize, elevated)
}

pub fn reveal_in_folder(path: &str) -> LaunchOutcome {
    launch("explorer.exe", &format!("/select,\"{path}\""), false)
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn expand_environment(value: &str) -> String {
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
    use super::{classify_shell_result, expand_environment, LaunchOutcome};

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
    fn leaves_arguments_without_variables_unchanged() {
        let args = r#"/select,"C:\Windows""#;
        assert_eq!(expand_environment(args), args);
    }
}
