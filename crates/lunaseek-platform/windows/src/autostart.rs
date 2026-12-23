//! 随登录启动。写登录用户自己的 Run 注册表项，不需要管理员权限。

use std::path::Path;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegSetKeyValueW, HKEY, HKEY_CURRENT_USER, HKEY_USERS, REG_SZ,
};

use crate::catalog::{hidden_from_login_user, interactive_login_sid};
use crate::{dos_path, wide};

/// 由系统在登录时启动。此时只常驻，不弹出搜索窗口。
pub const AUTOSTART_ARG: &str = "--autostart";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: PCWSTR = w!("LunaSeek");

/// 打开时每次都重写路径，程序换了位置也能跟上。失败时返回要告诉用户的话。
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    // LunaSeek 可能以另一个管理员运行。写进程自己的 HKCU，登录用户下次登录时不会启动。
    let (root, key) = match interactive_login_sid() {
        Some(sid) => (HKEY_USERS, format!(r"{sid}\{RUN_KEY}")),
        None => (HKEY_CURRENT_USER, RUN_KEY.to_string()),
    };
    let command = if enabled {
        match std::env::current_exe() {
            // 登录时由登录用户启动，他打不开别人用户目录里的程序，系统也不会报错。
            Ok(exe) if hidden_from_login_user(Path::new(&dos_path(&exe.to_string_lossy()))) => {
                write_run_value(root, &key, None)?;
                return Err("LunaSeek 装在管理员的用户目录里，登录用户打不开，所以没有设置开机启动。请用登录用户重新安装，或把 config.toml 里的 autostart 改成 false。".into());
            }
            Ok(exe) => Some(autostart_command(&exe.to_string_lossy())),
            Err(error) => return Err(format!("无法设置开机启动：{error}")),
        }
    } else {
        None
    };
    write_run_value(root, &key, command.as_deref())
}

fn autostart_command(exe: &str) -> String {
    format!("\"{}\" {AUTOSTART_ARG}", dos_path(exe))
}

fn write_run_value(root: HKEY, key: &str, command: Option<&str>) -> Result<(), String> {
    let key = wide(key);
    let status = unsafe {
        match command {
            Some(command) => {
                let data = wide(command);
                RegSetKeyValueW(
                    root,
                    PCWSTR(key.as_ptr()),
                    VALUE_NAME,
                    REG_SZ.0,
                    Some(data.as_ptr().cast()),
                    (data.len() * 2) as u32,
                )
            }
            None => RegDeleteKeyValueW(root, PCWSTR(key.as_ptr()), VALUE_NAME),
        }
    };
    if status == ERROR_SUCCESS || (command.is_none() && status == ERROR_FILE_NOT_FOUND) {
        Ok(())
    } else {
        Err(format!("无法设置开机启动：错误码 {}", status.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::{RegDeleteTreeW, RegGetValueW, RRF_RT_REG_SZ};

    #[test]
    fn command_is_quoted_and_marks_a_login_start() {
        assert_eq!(
            autostart_command(r"\\?\C:\My Apps\lunaseek.exe"),
            r#""C:\My Apps\lunaseek.exe" --autostart"#
        );
    }

    #[test]
    fn run_value_is_written_replaced_and_removed() {
        let key = format!(r"Software\LunaSeekTest\{}", std::process::id());
        let read = || unsafe {
            let mut buffer = [0u16; 128];
            let mut bytes = 256u32;
            let status = RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(wide(&key).as_ptr()),
                VALUE_NAME,
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut bytes),
            );
            (status == ERROR_SUCCESS)
                .then(|| String::from_utf16_lossy(&buffer[..bytes as usize / 2 - 1]))
        };
        assert!(
            write_run_value(HKEY_CURRENT_USER, &key, None).is_ok(),
            "本来就没有也算关闭"
        );
        assert!(write_run_value(HKEY_CURRENT_USER, &key, Some("old")).is_ok());
        assert!(write_run_value(HKEY_CURRENT_USER, &key, Some("new path")).is_ok());
        assert_eq!(read().as_deref(), Some("new path"));
        assert!(write_run_value(HKEY_CURRENT_USER, &key, None).is_ok());
        assert_eq!(read(), None);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, w!(r"Software\LunaSeekTest"));
        }
    }
}
