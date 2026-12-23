//! 单实例。同一个登录会话里只留一个进程，不论它以哪个用户运行。

use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, PostMessageW,
};

use crate::tray;

/// 占住本会话的互斥体，进程结束时由系统释放。返回 false 表示已经有一个 LunaSeek 在运行。
pub fn is_first_instance() -> bool {
    unsafe {
        match CreateMutexW(None, false, w!(r"Local\LunaSeek.SingleInstance")) {
            Ok(_held_until_exit) => GetLastError() != ERROR_ALREADY_EXISTS,
            // 已有实例由另一个用户启动时，默认权限不让当前用户打开它的互斥体。
            Err(error) if error.code() == ERROR_ACCESS_DENIED.to_hresult() => false,
            Err(error) => {
                eprintln!("LunaSeek: 无法检查是否已在运行：{error}");
                true
            }
        }
    }
}

/// 让已有实例显示搜索窗口。对方可能刚启动、还没建好消息窗口，所以会等一会儿。
pub fn show_running_instance() -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        unsafe {
            if let Ok(hwnd) = FindWindowW(tray::HOST_CLASS, None) {
                let mut process = 0u32;
                GetWindowThreadProcessId(hwnd, Some(&mut process));
                // 前台权限在刚被用户启动的这个进程手里，交给对方后它才能把窗口放到最前。
                let _ = AllowSetForegroundWindow(process);
                return PostMessageW(Some(hwnd), tray::show_message(), WPARAM(0), LPARAM(0))
                    .is_ok();
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    eprintln!("LunaSeek: 已有实例没有响应");
    false
}
