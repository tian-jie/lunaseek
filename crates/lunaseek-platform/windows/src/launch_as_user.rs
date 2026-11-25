//! 以交互登录用户身份启动子进程（非继承提升管理员令牌）。

use std::ffi::c_void;
use std::path::Path;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL, LUID};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{
    AdjustTokenPrivileges, DuplicateTokenEx, GetTokenInformation, LookupPrivilegeValueW,
    SecurityImpersonation, TokenElevation, TokenLinkedToken, TokenPrimary, TokenUser, PSID,
    SE_DEBUG_NAME, SE_IMPERSONATE_NAME, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_DEFAULT,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
    TOKEN_ELEVATION, TOKEN_LINKED_TOKEN, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CreateProcessWithTokenW, GetCurrentProcess, OpenProcess, OpenProcessToken,
    CREATE_PROCESS_LOGON_FLAGS, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
    PROCESS_QUERY_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::catalog::{interactive_login_sid, resolve_shortcut_launch};
use crate::{expand_environment, wide, LaunchOutcome};

/// 非提升进程或未拿到会话用户时，直接 `open`；否则选链接令牌或 explorer 令牌。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginLaunchStrategy {
    ShellOpen,
    LinkedToken,
    ExplorerToken,
}

pub fn choose_login_launch_strategy(
    process_elevated: bool,
    process_sid: Option<&str>,
    session_sid: Option<&str>,
) -> LoginLaunchStrategy {
    if !process_elevated {
        return LoginLaunchStrategy::ShellOpen;
    }
    match (process_sid, session_sid) {
        (Some(process), Some(session)) if process == session => LoginLaunchStrategy::LinkedToken,
        (_, Some(_)) => LoginLaunchStrategy::ExplorerToken,
        _ => LoginLaunchStrategy::ExplorerToken,
    }
}

/// 无法取得登录用户令牌时应失败，不能退回管理员身份。
#[cfg_attr(not(test), allow(dead_code))]
pub fn login_token_missing_is_failure(strategy: LoginLaunchStrategy) -> bool {
    matches!(
        strategy,
        LoginLaunchStrategy::LinkedToken | LoginLaunchStrategy::ExplorerToken
    )
}

pub fn launch_as_login_user(file: &str, args: &str) -> LaunchOutcome {
    let elevated = process_is_elevated();
    let process_sid = current_process_user_sid();
    let session_sid = interactive_login_sid();
    let strategy =
        choose_login_launch_strategy(elevated, process_sid.as_deref(), session_sid.as_deref());
    match strategy {
        LoginLaunchStrategy::ShellOpen => crate::shell_execute_open(file, args),
        LoginLaunchStrategy::LinkedToken => {
            let launch_target = file;
            let (file, args) = resolve_for_token_launch(file, args);
            let session = session_sid.clone();
            launch_with_token(
                || {
                    linked_login_token()
                        .or_else(|| session.as_deref().and_then(|sid| explorer_login_token(sid)))
                },
                launch_target,
                &file,
                &args,
            )
        }
        LoginLaunchStrategy::ExplorerToken => {
            let session = match session_sid {
                Some(session) => session,
                None => return LaunchOutcome::Failed,
            };
            let launch_target = file;
            let (file, args) = resolve_for_token_launch(file, args);
            launch_with_token(
                || explorer_login_token(&session),
                launch_target,
                &file,
                &args,
            )
        }
    }
}

fn resolve_for_token_launch(file: &str, args: &str) -> (String, String) {
    let path = Path::new(file);
    if path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
    {
        if let Some((target, link_args)) = resolve_shortcut_launch(path) {
            let merged_args = if args.is_empty() {
                link_args
            } else {
                args.to_string()
            };
            return (
                expand_environment(&target),
                expand_environment(&merged_args),
            );
        }
        return (expand_environment(file), expand_environment(args));
    }
    (expand_environment(file), expand_environment(args))
}

fn launch_with_token(
    token_source: impl FnOnce() -> Option<HANDLE>,
    launch_target: &str,
    file: &str,
    args: &str,
) -> LaunchOutcome {
    let Some(token) = token_source() else {
        return LaunchOutcome::Failed;
    };
    let outcome = create_process_with_token(token, launch_target, file, args);
    unsafe {
        let _ = CloseHandle(token);
    }
    outcome
}

fn linked_login_token() -> Option<HANDLE> {
    enable_privilege(SE_DEBUG_NAME)?;
    enable_privilege(SE_IMPERSONATE_NAME)?;
    unsafe {
        let mut process_token = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_DUPLICATE,
            &mut process_token,
        )
        .ok()?;
        let linked = read_linked_token(process_token)?;
        let _ = CloseHandle(process_token);
        let primary = duplicate_primary_token(linked)?;
        let _ = CloseHandle(linked);
        Some(primary)
    }
}

fn explorer_login_token(session_sid: &str) -> Option<HANDLE> {
    enable_privilege(SE_DEBUG_NAME)?;
    let pid = find_session_explorer_pid(session_sid)?;
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_INFORMATION, false, pid).ok()?;
        let mut token = HANDLE::default();
        let access = TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY;
        if OpenProcessToken(process, access, &mut token).is_err() {
            let _ = CloseHandle(process);
            return None;
        }
        let _ = CloseHandle(process);
        let primary = duplicate_primary_token(token);
        let _ = CloseHandle(token);
        primary
    }
}

fn duplicate_primary_token(token: HANDLE) -> Option<HANDLE> {
    unsafe {
        let mut primary = HANDLE::default();
        let access = TOKEN_ASSIGN_PRIMARY
            | TOKEN_DUPLICATE
            | TOKEN_QUERY
            | TOKEN_ADJUST_DEFAULT
            | TOKEN_ADJUST_SESSIONID
            | TOKEN_ADJUST_PRIVILEGES;
        DuplicateTokenEx(
            token,
            access,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut primary,
        )
        .ok()?;
        if primary.is_invalid() {
            None
        } else {
            Some(primary)
        }
    }
}

unsafe fn read_linked_token(token: HANDLE) -> Option<HANDLE> {
    let mut linked = TOKEN_LINKED_TOKEN::default();
    let mut returned = 0u32;
    GetTokenInformation(
        token,
        TokenLinkedToken,
        Some(&mut linked as *mut _ as *mut c_void),
        std::mem::size_of::<TOKEN_LINKED_TOKEN>() as u32,
        &mut returned,
    )
    .ok()?;
    if linked.LinkedToken.is_invalid() {
        None
    } else {
        Some(linked.LinkedToken)
    }
}

fn find_session_explorer_pid(session_sid: &str) -> Option<u32> {
    let mut session_id = 0u32;
    unsafe {
        ProcessIdToSessionId(
            windows::Win32::System::Threading::GetCurrentProcessId(),
            &mut session_id,
        )
        .ok()?;
    }
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()? };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = None;
    unsafe {
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                if is_explorer_exe(&entry.szExeFile) {
                    let mut pid_session = 0u32;
                    if ProcessIdToSessionId(entry.th32ProcessID, &mut pid_session).is_ok()
                        && pid_session == session_id
                    {
                        if let Some(sid) = process_user_sid(entry.th32ProcessID) {
                            if sid == session_sid {
                                found = Some(entry.th32ProcessID);
                                break;
                            }
                        }
                    }
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    found
}

fn is_explorer_exe(name: &[u16; 260]) -> bool {
    let end = name
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(name.len());
    let text = String::from_utf16_lossy(&name[..end]);
    text.eq_ignore_ascii_case("explorer.exe")
}

fn process_user_sid(pid: u32) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_INFORMATION, false, pid).ok()?;
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let _ = CloseHandle(process);
        token_user_sid_string(token)
    }
}

pub fn process_is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

pub fn current_process_user_sid() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        token_user_sid_string(token)
    }
}

unsafe fn token_user_sid_string(token: HANDLE) -> Option<String> {
    let mut length = 0u32;
    let _ = GetTokenInformation(token, TokenUser, None, 0, &mut length);
    if length == 0 {
        let _ = CloseHandle(token);
        return None;
    }
    let mut buffer = vec![0u8; length as usize];
    GetTokenInformation(
        token,
        TokenUser,
        Some(buffer.as_mut_ptr().cast()),
        length,
        &mut length,
    )
    .ok()?;
    let _ = CloseHandle(token);
    let user = &*(buffer.as_ptr() as *const windows::Win32::Security::TOKEN_USER);
    string_sid(user.User.Sid)
}

fn string_sid(sid: PSID) -> Option<String> {
    unsafe {
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(sid, &mut text).ok()?;
        if text.is_null() {
            return None;
        }
        let value = text.to_string().ok();
        LocalFree(Some(HLOCAL(text.as_ptr().cast())));
        value.filter(|sid| !sid.is_empty())
    }
}

fn enable_privilege(name: PCWSTR) -> Option<()> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
        .ok()?;
        let mut luid = LUID::default();
        LookupPrivilegeValueW(None, name, &mut luid).ok()?;
        let mut tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [windows::Win32::Security::LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        AdjustTokenPrivileges(token, false, Some(&mut tp), 0, None, None).ok()?;
        let _ = CloseHandle(token);
        Some(())
    }
}

fn resolve_executable_for_launch(file: &str) -> String {
    // CreateProcessWithTokenW 不接受 canonicalize 产生的 `\\?\` 前缀。
    let file = crate::dos_path(&expand_environment(file));
    let path = Path::new(&file);
    if path.is_absolute() && path.is_file() {
        return file;
    }
    if file.eq_ignore_ascii_case("explorer.exe") {
        let system = expand_environment(r"%SystemRoot%\explorer.exe");
        if Path::new(&system).is_file() {
            return system;
        }
    }
    if let Some(resolved) = search_path_executable(&file) {
        return resolved;
    }
    file
}

fn search_path_executable(file: &str) -> Option<String> {
    if file.contains('\\') || file.contains('/') {
        return None;
    }
    let pathext = std::env::var_os("PATHEXT").unwrap_or_else(|| std::ffi::OsString::from(".EXE"));
    let extensions: Vec<String> = pathext
        .to_string_lossy()
        .split(';')
        .filter(|ext| !ext.is_empty())
        .map(|ext| ext.to_ascii_lowercase())
        .collect();
    let mut candidates = vec![file.to_string()];
    let lower = file.to_ascii_lowercase();
    for ext in extensions {
        if !lower.ends_with(&ext) {
            candidates.push(format!("{file}{ext}"));
        }
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for name in &candidates {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    None
}

fn create_process_with_token(
    token: HANDLE,
    launch_target: &str,
    file: &str,
    args: &str,
) -> LaunchOutcome {
    unsafe {
        let executable = resolve_executable_for_launch(file);
        let mut command_line = wide(&command_line(&executable, args));
        let mut desktop = wide("winsta0\\default");
        let mut environment: *mut c_void = std::ptr::null_mut();
        if CreateEnvironmentBlock(&mut environment, Some(token), false).is_err() {
            return LaunchOutcome::Failed;
        }
        let mut startup = STARTUPINFOW::default();
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = PWSTR(desktop.as_mut_ptr());
        startup.dwFlags = STARTF_USESHOWWINDOW;
        startup.wShowWindow = SW_SHOWNORMAL.0 as u16;
        let mut info = PROCESS_INFORMATION::default();
        let cwd = crate::working_directory_for_launch(launch_target);
        let cwd_wide = wide(&cwd);
        // 登录用户的配置文件已经加载。LOGON_WITH_PROFILE 会再次加载并因缺少
        // SeRestore/SeTcb 权限失败，子进程不会起来。
        let result = CreateProcessWithTokenW(
            token,
            CREATE_PROCESS_LOGON_FLAGS(0),
            PCWSTR::null(),
            Some(PWSTR(command_line.as_mut_ptr())),
            CREATE_UNICODE_ENVIRONMENT,
            Some(environment),
            PCWSTR(cwd_wide.as_ptr()),
            &startup,
            &mut info,
        );
        let _ = DestroyEnvironmentBlock(environment);
        if let Err(error) = result {
            eprintln!("LunaSeek: 无法以登录用户启动 {executable}：{error}");
            return LaunchOutcome::Failed;
        }
        let _ = CloseHandle(info.hProcess);
        let _ = CloseHandle(info.hThread);
        LaunchOutcome::Started
    }
}

fn command_line(file: &str, args: &str) -> String {
    if args.is_empty() {
        format!("\"{}\"", file)
    } else {
        format!("\"{}\" {}", file, args)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        choose_login_launch_strategy, login_token_missing_is_failure,
        resolve_executable_for_launch, LoginLaunchStrategy,
    };

    #[test]
    fn non_elevated_process_uses_shell_open() {
        assert_eq!(
            choose_login_launch_strategy(false, Some("S-1-5-21"), Some("S-1-5-21")),
            LoginLaunchStrategy::ShellOpen
        );
    }

    #[test]
    fn elevated_same_user_uses_linked_token() {
        assert_eq!(
            choose_login_launch_strategy(true, Some("S-1-5-21-1"), Some("S-1-5-21-1")),
            LoginLaunchStrategy::LinkedToken
        );
    }

    #[test]
    fn elevated_different_user_uses_explorer_token() {
        assert_eq!(
            choose_login_launch_strategy(true, Some("S-1-5-21-admin"), Some("S-1-5-21-user")),
            LoginLaunchStrategy::ExplorerToken
        );
    }

    #[test]
    fn missing_session_sid_still_targets_explorer_path() {
        assert_eq!(
            choose_login_launch_strategy(true, Some("S-1-5-21"), None),
            LoginLaunchStrategy::ExplorerToken
        );
    }

    #[test]
    fn launch_path_stays_a_normal_dos_path() {
        let resolved = resolve_executable_for_launch(r"C:\Windows\System32\notepad.exe");
        assert!(
            !resolved.starts_with(r"\\?\"),
            "CreateProcess 不能使用扩展路径: {resolved}"
        );
        assert!(resolved.eq_ignore_ascii_case(r"C:\Windows\System32\notepad.exe"));
    }

    #[test]
    fn canonical_prefix_is_removed_before_create_process() {
        let resolved = resolve_executable_for_launch(
            r"\\?\C:\Users\ktian01\AppData\Local\Programs\Microsoft VS Code\Code.exe",
        );
        assert_eq!(
            resolved,
            r"C:\Users\ktian01\AppData\Local\Programs\Microsoft VS Code\Code.exe"
        );
    }

    #[test]
    fn token_launch_strategies_fail_without_token() {
        assert!(login_token_missing_is_failure(
            LoginLaunchStrategy::LinkedToken
        ));
        assert!(login_token_missing_is_failure(
            LoginLaunchStrategy::ExplorerToken
        ));
        assert!(!login_token_missing_is_failure(
            LoginLaunchStrategy::ShellOpen
        ));
    }
}
