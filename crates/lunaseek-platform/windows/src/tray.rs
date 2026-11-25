//! 通知区域图标与右键菜单。

use std::sync::Mutex;

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetCursorPos, LoadIconW, PostQuitMessage, RegisterClassW, SetForegroundWindow, TrackPopupMenu,
    IDI_APPLICATION, MENU_ITEM_FLAGS, MF_STRING, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON,
    WM_COMMAND, WM_DESTROY, WM_RBUTTONUP, WM_USER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_POPUP,
};

use super::tray_icon;

const TRAY_CALLBACK: u32 = WM_USER + 1;
const TRAY_ICON_ID: u32 = 1;
const MENU_EXIT_ID: u32 = 1;

static ON_EXIT: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);

pub(crate) unsafe fn install_tray(hwnd: HWND) -> bool {
    let icon = tray_icon::tray_icon().unwrap_or_else(|| {
        LoadIconW(None, IDI_APPLICATION).unwrap_or_else(|error| {
            eprintln!("LunaSeek: 无法加载托盘图标：{error}");
            Default::default()
        })
    });
    if icon.is_invalid() {
        eprintln!("LunaSeek: 无法加载托盘图标。");
        return false;
    }
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: TRAY_CALLBACK,
        hIcon: icon,
        szTip: {
            let mut tip = [0u16; 128];
            let label = "LunaSeek";
            for (index, unit) in label.encode_utf16().enumerate() {
                if index >= tip.len() - 1 {
                    break;
                }
                tip[index] = unit;
            }
            tip
        },
        ..Default::default()
    };
    if !Shell_NotifyIconW(NIM_ADD, &mut data).as_bool() {
        eprintln!("LunaSeek: 无法创建托盘图标。");
        return false;
    }
    true
}

pub(crate) unsafe fn remove_tray(hwnd: HWND) {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        ..Default::default()
    };
    let _ = Shell_NotifyIconW(NIM_DELETE, &mut data);
    tray_icon::destroy_tray_icon();
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        TRAY_CALLBACK if lparam.0 as u32 == WM_RBUTTONUP => {
            show_exit_menu(hwnd);
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xffff) as u32;
            if id == MENU_EXIT_ID {
                if let Some(on_exit) = ON_EXIT
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .as_ref()
                {
                    on_exit();
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            remove_tray(hwnd);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn show_exit_menu(hwnd: HWND) {
    let menu = match CreatePopupMenu() {
        Ok(menu) => menu,
        Err(_) => return,
    };
    if AppendMenuW(
        menu,
        MENU_ITEM_FLAGS(MF_STRING.0),
        MENU_EXIT_ID as usize,
        w!("退出"),
    )
    .is_err()
    {
        let _ = DestroyMenu(menu);
        return;
    }
    let mut point = windows::Win32::Foundation::POINT::default();
    if GetCursorPos(&mut point).is_err() {
        let _ = DestroyMenu(menu);
        return;
    }
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
        point.x,
        point.y,
        None,
        hwnd,
        None,
    );
    let _ = DestroyMenu(menu);
}

pub(crate) unsafe fn create_tray_host_window(on_exit: Box<dyn Fn() + Send>) -> Option<HWND> {
    *ON_EXIT.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(on_exit);
    let class_name = w!("LunaSeekTrayHost");
    let class = WNDCLASSW {
        lpfnWndProc: Some(tray_wnd_proc),
        lpszClassName: class_name,
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 {
        eprintln!("LunaSeek: 无法注册托盘窗口类。");
        return None;
    }
    let hwnd = match CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        class_name,
        w!("LunaSeek"),
        WS_POPUP,
        0,
        0,
        0,
        0,
        None,
        None,
        None,
        None,
    ) {
        Ok(hwnd) => hwnd,
        Err(error) => {
            eprintln!("LunaSeek: 无法创建托盘宿主窗口：{error}");
            return None;
        }
    };
    if hwnd.0.is_null() {
        eprintln!("LunaSeek: 无法创建托盘宿主窗口。");
        return None;
    }
    if !install_tray(hwnd) {
        let _ = DestroyWindow(hwnd);
        return None;
    }
    Some(hwnd)
}
