use std::collections::HashMap;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use lunaseek_core::{keys_from_names, AppId, AppRecord};
use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{LocalFree, ERROR_MORE_DATA, ERROR_SUCCESS, HLOCAL};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{LookupAccountNameW, PSID, SID_NAME_USE};
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
    STGM,
};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSDomainName, WTSFreeMemory, WTSQuerySessionInformationW, WTSUserName,
    WTS_CURRENT_SERVER_HANDLE, WTS_INFO_CLASS,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

/// 把用户拖入的 `.exe` 或指向可执行文件的 `.lnk` 变成一条自定义程序。
pub fn custom_app(path: &Path) -> Option<AppRecord> {
    let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    if extension.eq_ignore_ascii_case("lnk") {
        return shortcut_custom_app(path);
    }
    lunaseek_core::accept_path(lunaseek_core::HostOs::Windows, path)
        .ok()
        .map(lunaseek_core::CustomEntry::into_record)
}

fn shortcut_custom_app(path: &Path) -> Option<AppRecord> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let resolved = resolve_shortcut(path)?;
    let target = Path::new(&resolved.file);
    if !target.is_file() || !lunaseek_core::is_pe(&read_prefix(target)?) {
        return None;
    }
    let subtitle = path.to_string_lossy().into_owned();
    let title = path.file_stem()?.to_string_lossy().into_owned();
    let executable = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(
        lunaseek_core::CustomEntry {
            id: lunaseek_core::custom_id(lunaseek_core::HostOs::Windows, &subtitle),
            title,
            executable_name: executable,
            subtitle: subtitle.clone(),
            launch_file: subtitle,
            launch_args: String::new(),
            can_elevate: true,
        }
        .into_record(),
    )
}

fn read_prefix(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut buffer = vec![0u8; 4096];
    let read = file.read(&mut buffer).ok()?;
    buffer.truncate(read);
    Some(buffer)
}

/// 扫描开始菜单快捷方式和交互会话登录用户的打包应用。
/// 以其他管理员启动时，用户范围仍是会话登录者，不是进程账户。
pub fn scan_installed_apps() -> Vec<AppRecord> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let session = session_login_user();
    let mut merged: HashMap<AppId, Candidate> = HashMap::new();
    for root in start_menu_roots(session.as_ref()) {
        walk_shortcuts(&root, &mut merged);
    }
    for record in packaged_apps(session.as_ref().map(|user| user.sid.as_str())) {
        merged.insert(record.id.clone(), Candidate { depth: 0, record });
    }
    let mut records: Vec<AppRecord> = merged.into_values().map(|item| item.record).collect();
    records.sort_by(|left, right| left.title.cmp(&right.title));
    records
}

struct Candidate {
    depth: usize,
    record: AppRecord,
}

struct LoginUser {
    sid: String,
    profile: PathBuf,
}

fn start_menu_roots(session: Option<&LoginUser>) -> Vec<PathBuf> {
    let program_data = std::env::var_os("ProgramData");
    let app_data = std::env::var_os("APPDATA");
    start_menu_roots_for(
        program_data.as_deref().map(Path::new),
        session.map(|user| user.profile.as_path()),
        app_data.as_deref().map(Path::new),
    )
}

/// 全用户开始菜单始终包含。能解析到交互会话登录者时用对方的配置文件，
/// 解析失败才退回进程自己的 `APPDATA`。
fn start_menu_roots_for(
    program_data: Option<&Path>,
    session_profile: Option<&Path>,
    process_app_data: Option<&Path>,
) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(program_data) = program_data {
        roots.push(program_data.join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Some(profile) = session_profile {
        roots.push(profile.join(r"AppData\Roaming\Microsoft\Windows\Start Menu\Programs"));
    } else if let Some(app_data) = process_app_data {
        roots.push(app_data.join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    roots
}

/// 交互会话登录用户的 SID 字符串，供启动身份判断复用。
pub fn interactive_login_sid() -> Option<String> {
    session_login_user().map(|user| user.sid)
}

/// 解析快捷方式目标，供无法用 ShellExecute 打开 `.lnk` 的启动路径使用。
pub fn resolve_shortcut_launch(path: &Path) -> Option<(String, String)> {
    resolve_shortcut(path).map(|resolved| (resolved.file, resolved.args))
}

/// 快捷方式属性里的「起始位置」，未设置时返回 `None`。
pub fn shortcut_working_directory(path: &Path) -> Option<String> {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        persist.Load(PCWSTR(wide.as_ptr()), STGM(0)).ok()?;
        let mut buffer = vec![0u16; 1024];
        link.GetWorkingDirectory(&mut buffer).ok()?;
        let dir = string_from_wide(&buffer);
        if dir.is_empty() {
            None
        } else {
            Some(dir)
        }
    }
}

/// 交互会话的登录用户。进程以其他管理员运行时，令牌用户和会话登录者不是同一个人。
fn session_login_user() -> Option<LoginUser> {
    let (domain, user) = session_account()?;
    let sid = account_sid(&domain, &user)?;
    let profile = profile_for_sid(&sid)?;
    Some(LoginUser { sid, profile })
}

fn session_account() -> Option<(String, String)> {
    unsafe {
        let mut session_id = 0u32;
        ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id).ok()?;
        let user = wts_string(session_id, WTSUserName)?;
        let domain = wts_string(session_id, WTSDomainName).unwrap_or_default();
        Some((domain, user))
    }
}

fn wts_string(session_id: u32, class: WTS_INFO_CLASS) -> Option<String> {
    unsafe {
        let mut buffer = PWSTR::null();
        let mut bytes = 0u32;
        if WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session_id,
            class,
            &mut buffer,
            &mut bytes,
        )
        .is_err()
        {
            return None;
        }
        let value = if buffer.is_null() {
            None
        } else {
            let text = buffer.to_string().ok();
            WTSFreeMemory(buffer.as_ptr().cast());
            text
        };
        value.filter(|text| !text.is_empty())
    }
}

fn account_sid(domain: &str, user: &str) -> Option<String> {
    let account = if domain.is_empty() {
        user.to_string()
    } else {
        format!(r"{domain}\{user}")
    };
    let account_wide = wide_null(&account);
    let mut sid = vec![0u8; 256];
    let mut sid_len = sid.len() as u32;
    let mut domain_buf = vec![0u16; 512];
    let mut domain_len = domain_buf.len() as u32;
    let mut name_use = SID_NAME_USE::default();
    unsafe {
        LookupAccountNameW(
            PCWSTR::null(),
            PCWSTR(account_wide.as_ptr()),
            Some(PSID(sid.as_mut_ptr().cast())),
            &mut sid_len,
            Some(PWSTR(domain_buf.as_mut_ptr())),
            &mut domain_len,
            &mut name_use,
        )
        .ok()?;
        string_sid(PSID(sid.as_mut_ptr().cast()))
    }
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

fn profile_for_sid(sid: &str) -> Option<PathBuf> {
    let subkey = format!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{sid}");
    let wide_key = wide_null(&subkey);
    let mut buffer = vec![0u16; 512];
    unsafe {
        loop {
            let mut bytes = (buffer.len() * std::mem::size_of::<u16>()) as u32;
            let status = RegGetValueW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(wide_key.as_ptr()),
                windows::core::w!("ProfileImagePath"),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut bytes),
            );
            if status == ERROR_MORE_DATA {
                let needed = bytes.div_ceil(2).max(buffer.len() as u32 + 1) as usize;
                buffer.resize(needed, 0);
                continue;
            }
            if status != ERROR_SUCCESS {
                return None;
            }
            let path = string_from_wide(&buffer);
            if path.is_empty() {
                return None;
            }
            let profile = PathBuf::from(path);
            return profile.is_dir().then_some(profile);
        }
    }
}

fn wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn walk_shortcuts(dir: &Path, merged: &mut HashMap<AppId, Candidate>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_shortcuts(&path, merged);
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) != Some("lnk") {
            continue;
        }
        if let Some(record) = shortcut_record(&path) {
            let id = record.id.clone();
            let depth = path.components().count();
            match merged.get(&id) {
                Some(existing) if existing.depth <= depth => {}
                _ => {
                    merged.insert(id, Candidate { depth, record });
                }
            }
        }
    }
}

fn shortcut_record(path: &Path) -> Option<AppRecord> {
    let display = path.file_stem()?.to_string_lossy().to_string();
    if should_skip_name(&display) {
        return None;
    }
    let resolved = resolve_shortcut(path)?;
    if should_skip_target(&resolved.file) {
        return None;
    }
    let launch_file = normalize_resolved_launch_path(&resolved.file);
    let executable = Path::new(&launch_file)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let id = AppId(format!(
        "win32:{}\\0{}",
        launch_file.to_lowercase(),
        resolved.args.to_lowercase()
    ));
    Some(AppRecord {
        id,
        title: display.clone(),
        keys: keys_from_names(&display, &executable),
        subtitle: executable,
        launch_file,
        launch_args: resolved.args,
        can_elevate: true,
    })
}

fn normalize_resolved_launch_path(file: &str) -> String {
    let path = Path::new(file);
    path.canonicalize()
        .or_else(|_| std::path::absolute(path))
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| file.to_string())
}

struct Resolved {
    file: String,
    args: String,
}

fn resolve_shortcut(path: &Path) -> Option<Resolved> {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        persist.Load(PCWSTR(wide.as_ptr()), STGM(0)).ok()?;
        let mut buffer = vec![0u16; 1024];
        let mut find = WIN32_FIND_DATAW::default();
        link.GetPath(&mut buffer, &mut find, 0).ok()?;
        let file = string_from_wide(&buffer);
        if file.is_empty() {
            return None;
        }
        buffer.fill(0);
        let _ = link.GetArguments(&mut buffer);
        Some(Resolved {
            file,
            args: string_from_wide(&buffer),
        })
    }
}

fn package_query_sid(session_sid: Option<&str>) -> String {
    session_sid.unwrap_or("").to_string()
}

fn packaged_apps(session_sid: Option<&str>) -> Vec<AppRecord> {
    let sid = package_query_sid(session_sid);
    let packages = windows::Management::Deployment::PackageManager::new().ok();
    let Some(manager) = packages else {
        return Vec::new();
    };
    let found = match manager.FindPackagesByUserSecurityId(&windows::core::HSTRING::from(sid)) {
        Ok(found) => found,
        Err(_) => return Vec::new(),
    };
    let mut records = Vec::new();
    for package in found {
        let entries = match package.GetAppListEntries() {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries {
            let Some(record) = packaged_record(&entry) else {
                continue;
            };
            records.push(record);
        }
    }
    records
}

fn packaged_record(entry: &windows::ApplicationModel::Core::AppListEntry) -> Option<AppRecord> {
    let title = entry.DisplayInfo().ok()?.DisplayName().ok()?.to_string();
    if title.is_empty() || should_skip_name(&title) {
        return None;
    }
    let aumid = entry.AppUserModelId().ok()?.to_string();
    if aumid.is_empty() {
        return None;
    }
    Some(AppRecord {
        id: AppId(format!("pkg:{aumid}")),
        title: title.clone(),
        keys: keys_from_names(&title, ""),
        subtitle: String::new(),
        launch_file: "explorer.exe".to_string(),
        launch_args: format!("shell:AppsFolder\\{aumid}"),
        can_elevate: false,
    })
}

fn should_skip_name(name: &str) -> bool {
    let folded = name.to_lowercase();
    const PREFIXES: &[&str] = &["卸载", "uninstall"];
    PREFIXES
        .iter()
        .any(|prefix| folded.starts_with(&prefix.to_lowercase()))
}

fn should_skip_target(file: &str) -> bool {
    let path = Path::new(file);
    if path.is_dir() {
        return true;
    }
    let stem = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if should_skip_name(stem) {
        return true;
    }
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_lowercase();
    !matches!(extension.as_str(), "exe" | "bat" | "cmd" | "com" | "msc")
}

fn string_from_wide(buffer: &[u16]) -> String {
    let end = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end]).trim().to_string()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{should_skip_name, should_skip_target};

    #[test]
    fn skips_uninstallers_and_keeps_programs() {
        assert!(should_skip_name("卸载 微信"));
        assert!(should_skip_name("Uninstall Visual Studio"));
        assert!(!should_skip_name("Visual Studio Code"));
    }

    #[test]
    fn scans_this_machine() {
        let apps = super::scan_installed_apps();
        assert!(apps.len() > 5, "索引结果太少: {}", apps.len());
        assert!(apps.iter().any(|app| app.id.0.starts_with("win32:")));
    }

    #[test]
    fn start_menu_uses_session_profile_instead_of_process_appdata() {
        let roots = super::start_menu_roots_for(
            Some(Path::new(r"C:\ProgramData")),
            Some(Path::new(r"C:\Users\login")),
            Some(Path::new(r"C:\Users\admin\AppData\Roaming")),
        );
        assert_eq!(
            roots,
            vec![
                PathBuf::from(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs"),
                PathBuf::from(
                    r"C:\Users\login\AppData\Roaming\Microsoft\Windows\Start Menu\Programs"
                ),
            ]
        );
    }

    #[test]
    fn start_menu_falls_back_to_process_appdata_when_session_profile_is_missing() {
        let roots = super::start_menu_roots_for(
            Some(Path::new(r"C:\ProgramData")),
            None,
            Some(Path::new(r"C:\Users\admin\AppData\Roaming")),
        );
        assert_eq!(
            roots,
            vec![
                PathBuf::from(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs"),
                PathBuf::from(
                    r"C:\Users\admin\AppData\Roaming\Microsoft\Windows\Start Menu\Programs"
                ),
            ]
        );
    }

    #[test]
    fn packaged_apps_query_the_session_user_when_known() {
        assert_eq!(super::package_query_sid(Some("S-1-5-21-1")), "S-1-5-21-1");
        assert_eq!(super::package_query_sid(None), "");
    }

    #[test]
    fn resolves_the_interactive_session_user() {
        let user = super::session_login_user().expect("session login user");
        assert!(user.sid.starts_with("S-1-"), "{}", user.sid);
        assert!(user.profile.is_dir(), "{}", user.profile.display());
        let programs = user
            .profile
            .join(r"AppData\Roaming\Microsoft\Windows\Start Menu\Programs");
        assert!(
            programs.is_dir(),
            "登录用户的开始菜单不存在: {}",
            programs.display()
        );
    }

    #[test]
    fn skips_documents_and_keeps_executables() {
        assert!(should_skip_target(r"C:\App\readme.pdf"));
        assert!(should_skip_target(r"C:\App\Help.chm"));
        assert!(!should_skip_target(r"C:\App\Help.exe"));
        assert!(!should_skip_target(r"C:\Windows\notepad.exe"));
    }

    #[test]
    fn custom_app_accepts_pe_and_shortcuts_to_executables() {
        let root = std::env::temp_dir().join(format!(
            "lunaseek-lnk-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let mut pe = vec![0u8; 0x80];
        pe[0] = b'M';
        pe[1] = b'Z';
        pe[0x3C] = 0x40;
        pe[0x40..0x44].copy_from_slice(b"PE\0\0");
        let exe = root.join("Portable.exe");
        std::fs::write(&exe, pe).unwrap();
        let record = super::custom_app(&exe).expect("pe executable");
        assert_eq!(record.title, "Portable");
        assert!(record.can_elevate);
        assert!(record.id.0.starts_with("custom:"));

        let text = root.join("readme.txt");
        std::fs::write(&text, b"notes").unwrap();
        assert!(super::custom_app(&text).is_none());

        let notepad = std::path::PathBuf::from(r"C:\Windows\System32\notepad.exe");
        if notepad.is_file() {
            let link = root.join("Notepad Link.lnk");
            write_shortcut(&link, &notepad);
            let record = super::custom_app(&link).expect("shortcut");
            assert_eq!(record.title, "Notepad Link");
            assert!(record.can_elevate);
            assert_eq!(record.launch_file, link.to_string_lossy());
            assert!(record.subtitle.contains("Notepad Link.lnk"));
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    fn write_shortcut(link_path: &std::path::Path, target: &std::path::Path) {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::{Interface, PCWSTR};
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

        fn wide(path: &std::path::Path) -> Vec<u16> {
            path.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        }

        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            link.SetPath(PCWSTR(wide(target).as_ptr())).unwrap();
            let persist: IPersistFile = link.cast().unwrap();
            persist
                .Save(PCWSTR(wide(link_path).as_ptr()), true)
                .unwrap();
        }
    }
}
