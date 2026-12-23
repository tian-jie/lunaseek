//! 通知区域图标与右键菜单。宿主窗口同时接收全局热键和第二个实例发来的“显示”消息。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, ChangeWindowMessageFilterEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyMenu, GetCursorPos, LoadIconW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SetForegroundWindow, TrackPopupMenu, HMENU, IDI_APPLICATION, MF_CHECKED, MF_STRING,
    MSGFLT_ALLOW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_COMMAND, WM_DESTROY,
    WM_RBUTTONUP, WM_USER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

use super::tray_icon;

pub(crate) const HOST_CLASS: PCWSTR = w!("LunaSeekTrayHost");
const TRAY_CALLBACK: u32 = WM_USER + 1;
const TRAY_ICON_ID: u32 = 1;
const MENU_EXIT_ID: u32 = 1;
const MENU_SHOW_ID: u32 = 2;
const MENU_AUTOSTART_ID: u32 = 3;

/// 托盘菜单的动作。都在托盘线程上调用。
pub struct TrayActions {
    pub show: Box<dyn Fn() + Send>,
    /// 参数是想要的状态。失败时弹出返回的文字，菜单上的勾保持不变。
    pub set_autostart: Box<dyn Fn(bool) -> Result<(), String> + Send>,
    pub exit: Box<dyn Fn() + Send>,
}

struct TrayState {
    actions: TrayActions,
    autostart: Cell<bool>,
}

thread_local! {
    static STATE: RefCell<Option<Rc<TrayState>>> = const { RefCell::new(None) };
}

/// 第二个实例用来唤起已有实例的消息。
pub(crate) fn show_message() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("LunaSeek.Show")) })
}

/// 资源管理器重启，或登录时任务栏晚于 LunaSeek 就绪，都会广播这条消息。
fn taskbar_created_message() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

unsafe fn install_tray(hwnd: HWND) {
    let icon = tray_icon::tray_icon().unwrap_or_else(|| {
        LoadIconW(None, IDI_APPLICATION).unwrap_or_else(|error| {
            eprintln!("LunaSeek: 无法加载托盘图标：{error}");
            Default::default()
        })
    });
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = TRAY_CALLBACK;
    data.hIcon = icon;
    copy_text(&mut data.szTip, "LunaSeek");
    if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
        eprintln!("LunaSeek: 无法创建托盘图标，等任务栏就绪后再试。");
    }
}

/// 在托盘图标旁弹出一条系统通知。
pub(crate) unsafe fn notify(hwnd: HWND, text: &str) {
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_INFO;
    data.dwInfoFlags = NIIF_WARNING;
    copy_text(&mut data.szInfoTitle, "LunaSeek");
    copy_text(&mut data.szInfo, text);
    if !Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() {
        eprintln!("LunaSeek: {text}");
    }
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        ..Default::default()
    }
}

/// 超长时截断，末尾总留一个 0。
fn copy_text(target: &mut [u16], text: &str) {
    let room = target.len() - 1;
    for (slot, unit) in target.iter_mut().zip(text.encode_utf16().take(room)) {
        *slot = unit;
    }
}

unsafe fn remove_tray(hwnd: HWND) {
    let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd));
    tray_icon::destroy_tray_icon();
}

fn state() -> Option<Rc<TrayState>> {
    STATE.with(|state| state.borrow().clone())
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        TRAY_CALLBACK if lparam.0 as u32 == WM_RBUTTONUP => show_menu(hwnd),
        WM_COMMAND => run_command(hwnd, (wparam.0 & 0xffff) as u32),
        WM_DESTROY => {
            remove_tray(hwnd);
            PostQuitMessage(0);
        }
        _ if msg == show_message() => run_command(hwnd, MENU_SHOW_ID),
        _ if msg == taskbar_created_message() => install_tray(hwnd),
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    LRESULT(0)
}

unsafe fn run_command(hwnd: HWND, id: u32) {
    let Some(state) = state() else {
        return;
    };
    match id {
        MENU_SHOW_ID => (state.actions.show)(),
        MENU_AUTOSTART_ID => {
            let wanted = !state.autostart.get();
            match (state.actions.set_autostart)(wanted) {
                Ok(()) => state.autostart.set(wanted),
                Err(problem) => notify(hwnd, &problem),
            }
        }
        MENU_EXIT_ID => (state.actions.exit)(),
        _ => {}
    }
}

unsafe fn fill_menu(menu: HMENU, autostart: bool) -> windows::core::Result<()> {
    let checked = if autostart {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    AppendMenuW(menu, MF_STRING, MENU_SHOW_ID as usize, w!("显示"))?;
    AppendMenuW(menu, checked, MENU_AUTOSTART_ID as usize, w!("开机启动"))?;
    AppendMenuW(menu, MF_STRING, MENU_EXIT_ID as usize, w!("退出"))
}

unsafe fn show_menu(hwnd: HWND) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    let autostart = state().is_some_and(|state| state.autostart.get());
    let mut point = windows::Win32::Foundation::POINT::default();
    if fill_menu(menu, autostart).is_ok() && GetCursorPos(&mut point).is_ok() {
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
    }
    let _ = DestroyMenu(menu);
}

pub(crate) unsafe fn create_tray_host_window(
    actions: TrayActions,
    autostart: bool,
) -> Option<HWND> {
    STATE.with(|state| {
        *state.borrow_mut() = Some(Rc::new(TrayState {
            actions,
            autostart: Cell::new(autostart),
        }));
    });
    let class = WNDCLASSW {
        lpfnWndProc: Some(tray_wnd_proc),
        lpszClassName: HOST_CLASS,
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 {
        eprintln!("LunaSeek: 无法注册托盘窗口类。");
        return None;
    }
    let hwnd = match CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        HOST_CLASS,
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
    // LunaSeek 被提权时，系统默认拦下普通权限进程发来的消息。
    for message in [show_message(), taskbar_created_message()] {
        let _ = ChangeWindowMessageFilterEx(hwnd, message, MSGFLT_ALLOW, None);
    }
    install_tray(hwnd);
    Some(hwnd)
}
