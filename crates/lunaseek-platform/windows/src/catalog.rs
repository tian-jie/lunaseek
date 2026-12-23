use std::collections::HashMap;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use lunaseek_core::{keys_from_names, AppId, AppRecord};
use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{LocalFree, ERROR_MORE_DATA, ERROR_SUCCESS, HLOCAL};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{LookupAccountNameW, PSID, SID_NAME_USE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    WIN32_FIND_DATAW,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, STGM,
};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSDomainName, WTSFreeMemory, WTSQuerySessionInformationW, WTSUserName,
    WTS_CURRENT_SERVER_HANDLE, WTS_INFO_CLASS,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, FOLDERID_Profile, IEnumShellItems, IShellItem,
    IShellLinkW, SHGetKnownFolderItem, SHGetKnownFolderPath, ShellLink, KF_FLAG_DEFAULT,
    SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};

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
    let resolved = resolve_shortcut_for_session(path)?;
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
    let shift = ProfileShift::for_session(session.as_ref());
    for root in start_menu_roots(session.as_ref()) {
        walk_shortcuts(&root, shift.as_ref(), &mut merged);
    }
    for record in packaged_apps(session.as_ref().map(|user| user.sid.as_str())) {
        merged.insert(record.id.clone(), Candidate { depth: 0, record });
    }
    // PackageManager 在进程提权后常常枚举不到当前用户的商店应用。
    // 开始菜单的 AppsFolder 不依赖这个接口，执行别名用来给它补上 `mspaint` 这类可搜的名字。
    let aliases = execution_aliases(session.as_ref().map(|user| user.profile.as_path()));
    for record in apps_folder_records(&aliases) {
        merged
            .entry(record.id.clone())
            .and_modify(|existing| {
                if existing.record.keys.exe_folded.is_empty() && !record.keys.exe_folded.is_empty()
                {
                    existing.record.keys = record.keys.clone();
                    existing.record.subtitle = record.subtitle.clone();
                }
            })
            .or_insert(Candidate { depth: 0, record });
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

/// 把进程账户配置文件里的路径换成会话登录者的同名路径。
///
/// 快捷方式按已知文件夹记录目标。以其他管理员运行时，`IShellLink` 会把登录用户的
/// `AppData\Local\Programs\...` 解析到管理员自己的目录，那里没有这个程序。
struct ProfileShift {
    process: PathBuf,
    session: PathBuf,
}

impl ProfileShift {
    /// 进程账户就是登录用户，或者解析不到其中一方时，不需要转换。
    fn for_session(session: Option<&LoginUser>) -> Option<Self> {
        Self::between(process_profile()?, session?.profile.clone())
    }

    fn between(process: PathBuf, session: PathBuf) -> Option<Self> {
        let same = strip_prefix_ignore_case(&process, &session)
            .is_some_and(|rest| rest.as_os_str().is_empty());
        (!same).then_some(Self { process, session })
    }

    fn hides(&self, path: &Path) -> bool {
        strip_prefix_ignore_case(path, &self.process).is_some()
    }

    /// 只有登录用户目录里确实有这个文件或目录时才转换。
    fn relocate(&self, path: &str) -> Option<String> {
        let rest = strip_prefix_ignore_case(Path::new(path), &self.process)?;
        let candidate = self.session.join(rest);
        candidate
            .exists()
            .then(|| candidate.to_string_lossy().into_owned())
    }
}

/// 进程令牌所属用户的配置文件目录。`IShellLink` 按令牌重定位目标，
/// 环境变量可能是从登录用户继承来的，不能用来判断。
fn process_profile() -> Option<PathBuf> {
    unsafe {
        let pwstr = SHGetKnownFolderPath(&FOLDERID_Profile, KF_FLAG_DEFAULT, None).ok()?;
        let text = pwstr.to_string().ok().filter(|path| !path.is_empty());
        CoTaskMemFree(Some(pwstr.as_ptr().cast()));
        text.map(PathBuf::from)
    }
}

/// 按路径分量比较并忽略大小写，`C:\Users\adm` 不会匹配 `C:\Users\admin`。
fn strip_prefix_ignore_case(path: &Path, prefix: &Path) -> Option<PathBuf> {
    let mut rest = path.components();
    for expected in prefix.components() {
        let actual = rest.next()?;
        if actual.as_os_str().to_string_lossy().to_lowercase()
            != expected.as_os_str().to_string_lossy().to_lowercase()
        {
            return None;
        }
    }
    Some(rest.as_path().to_path_buf())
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

/// 监视开始菜单。快捷方式新增或删除时调用 `on_change`，由索引线程去抖后重扫。
pub fn watch_start_menu(on_change: impl Fn() + Send + Sync + 'static) {
    let on_change = std::sync::Arc::new(on_change);
    let roots: Vec<PathBuf> = start_menu_roots(session_login_user().as_ref())
        .into_iter()
        .filter(|path| path.is_dir())
        .collect();
    if roots.is_empty() {
        eprintln!("LunaSeek: 没有可监视的开始菜单目录，改为每 60 秒重新扫描");
        return;
    }
    for root in roots {
        let on_change = std::sync::Arc::clone(&on_change);
        let path = root.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("lunaseek-start-menu".into())
            .spawn(move || crate::watch::watch_directory(&path, move || on_change()))
        {
            eprintln!("LunaSeek: 无法监视 {}：{error}", root.display());
        }
    }
}

/// 交互会话登录用户的 SID 字符串，供启动身份判断复用。
pub fn interactive_login_sid() -> Option<String> {
    session_login_user().map(|user| user.sid)
}

/// 登录用户的 `AppData\Local`。以其他管理员运行时也不会落到管理员自己的目录。
pub fn login_user_data_dir() -> Option<PathBuf> {
    session_login_user()
        .map(|user| user.profile.join(r"AppData\Local"))
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
}

/// 路径在进程账户自己的用户目录里，而登录用户是另一个人，因此打不开它。
pub(crate) fn hidden_from_login_user(path: &Path) -> bool {
    ProfileShift::for_session(session_login_user().as_ref()).is_some_and(|shift| shift.hides(path))
}

/// 按进程账户解析快捷方式。使用记录来自进程账户的注册表，不能换成登录用户的目录。
pub fn resolve_shortcut_as_process(path: &Path) -> Option<String> {
    resolve_shortcut(path, None).map(|resolved| resolved.file)
}

/// 按登录用户解析快捷方式，供无法用 ShellExecute 打开 `.lnk` 的启动路径使用。
pub(crate) fn resolve_shortcut_for_session(path: &Path) -> Option<Resolved> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let shift = ProfileShift::for_session(session_login_user().as_ref());
    resolve_shortcut(path, shift.as_ref())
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

fn walk_shortcuts(
    dir: &Path,
    shift: Option<&ProfileShift>,
    merged: &mut HashMap<AppId, Candidate>,
) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_shortcuts(&path, shift, merged);
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) != Some("lnk") {
            continue;
        }
        if let Some(record) = shortcut_record(&path, shift) {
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

fn shortcut_record(path: &Path, shift: Option<&ProfileShift>) -> Option<AppRecord> {
    let display = path.file_stem()?.to_string_lossy().to_string();
    if should_skip_name(&display) {
        return None;
    }
    let resolved = resolve_shortcut(path, shift)?;
    let target = crate::expand_environment(&resolved.file);
    if !resolved_target_is_runnable(&target) {
        return None;
    }
    let launch_file = normalize_resolved_launch_path(&target);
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
        launch_dir: resolved.dir,
        can_elevate: true,
    })
}

fn normalize_resolved_launch_path(file: &str) -> String {
    let path = Path::new(file);
    let normalized = path
        .canonicalize()
        .or_else(|_| std::path::absolute(path))
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| file.to_string());
    // canonicalize 会写出 `\\?\`。图标和启动接口都不接受这个前缀。
    crate::dos_path(&normalized)
}

pub(crate) struct Resolved {
    pub(crate) file: String,
    pub(crate) args: String,
    /// 属性里的「起始位置」。没有填或目录不存在时为空。
    pub(crate) dir: String,
}

fn resolve_shortcut(path: &Path, shift: Option<&ProfileShift>) -> Option<Resolved> {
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
        let relocate = |path: String| {
            shift
                .and_then(|shift| shift.relocate(&crate::expand_environment(&path)))
                .unwrap_or(path)
        };
        buffer.fill(0);
        let _ = link.GetArguments(&mut buffer);
        let args = string_from_wide(&buffer);
        buffer.fill(0);
        let _ = link.GetWorkingDirectory(&mut buffer);
        let dir = crate::expand_environment(&relocate(string_from_wide(&buffer)));
        Some(Resolved {
            file: relocate(file),
            args,
            dir: if Path::new(&dir).is_dir() {
                dir
            } else {
                String::new()
            },
        })
    }
}

fn package_query_sid(session_sid: Option<&str>) -> String {
    session_sid.unwrap_or("").to_string()
}

fn packaged_apps(session_sid: Option<&str>) -> Vec<AppRecord> {
    let sid = package_query_sid(session_sid);
    // PackageManager 必须在 MTA 上调用。索引线程为了读快捷方式已经进了 STA。
    let (sender, receiver) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("lunaseek-packages".into())
        .spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            let _ = sender.send(packaged_apps_in_this_apartment(&sid));
        });
    if spawned.is_err() {
        eprintln!("LunaSeek: 无法启动打包应用枚举线程");
        return Vec::new();
    }
    receiver.recv().unwrap_or_default()
}

fn packaged_apps_in_this_apartment(sid: &str) -> Vec<AppRecord> {
    let manager = match windows::Management::Deployment::PackageManager::new() {
        Ok(manager) => manager,
        Err(error) => {
            eprintln!("LunaSeek: 无法创建打包应用管理器：{error}");
            return Vec::new();
        }
    };
    let user = windows::core::HSTRING::from(sid);
    let found = match manager.FindPackagesByUserSecurityIdWithPackageTypes(
        &user,
        windows::Management::Deployment::PackageTypes::Main,
    ) {
        Ok(found) => found,
        Err(error) => {
            eprintln!("LunaSeek: 无法枚举当前用户的打包应用：{error}");
            return Vec::new();
        }
    };
    let mut records = Vec::new();
    for package in found {
        let entries = match package.GetAppListEntries() {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries {
            let Some(record) = packaged_record(&package, &entry) else {
                continue;
            };
            records.push(record);
        }
    }
    records
}

fn packaged_record(
    package: &windows::ApplicationModel::Package,
    entry: &windows::ApplicationModel::Core::AppListEntry,
) -> Option<AppRecord> {
    let title = entry.DisplayInfo().ok()?.DisplayName().ok()?.to_string();
    if title.is_empty() || should_skip_name(&title) {
        return None;
    }
    let aumid = entry.AppUserModelId().ok()?.to_string();
    if aumid.is_empty() {
        return None;
    }
    let aliases = package_execution_aliases(package);
    let subtitle = if let Some(alias) = aliases.first() {
        alias.clone()
    } else {
        package
            .Id()
            .ok()
            .and_then(|id| id.FamilyName().ok())
            .map(|name| name.to_string())
            .unwrap_or_default()
    };
    Some(AppRecord {
        id: AppId(format!("pkg:{aumid}")),
        title: title.clone(),
        keys: keys_from_names(&title, &aliases.join(" ")),
        subtitle,
        launch_file: "explorer.exe".to_string(),
        launch_args: format!("shell:AppsFolder\\{aumid}"),
        launch_dir: String::new(),
        can_elevate: false,
    })
}

fn package_execution_aliases(package: &windows::ApplicationModel::Package) -> Vec<String> {
    let Ok(installed) = package.InstalledPath() else {
        return Vec::new();
    };
    let manifest = Path::new(&installed.to_string()).join("AppxManifest.xml");
    let Ok(text) = std::fs::read_to_string(manifest) else {
        return Vec::new();
    };
    aliases_from_manifest(&text)
}

/// 从清单里取出用户会敲的程序名，例如 Paint 的 `mspaint.exe`。
fn aliases_from_manifest(manifest: &str) -> Vec<String> {
    let mut aliases = Vec::new();
    for value in xml_attribute_values(manifest, "Alias") {
        push_alias(&mut aliases, &value);
    }
    for value in xml_attribute_values(manifest, "Executable") {
        push_alias(&mut aliases, &value);
    }
    aliases
}

fn push_alias(aliases: &mut Vec<String>, value: &str) {
    let name = Path::new(value)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| value.to_string());
    if name.is_empty() || !name.to_ascii_lowercase().ends_with(".exe") {
        return;
    }
    if aliases
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(&name))
    {
        return;
    }
    aliases.push(name);
}

fn xml_attribute_values<'a>(manifest: &'a str, attribute: &str) -> Vec<&'a str> {
    let needle = format!("{attribute}=\"");
    let mut values = Vec::new();
    let mut rest = manifest;
    while let Some(index) = rest.find(&needle) {
        rest = &rest[index + needle.len()..];
        let Some(end) = rest.find('"') else {
            break;
        };
        values.push(&rest[..end]);
        rest = &rest[end + 1..];
    }
    values
}

fn apps_folder_records(aliases: &HashMap<String, Vec<String>>) -> Vec<AppRecord> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let folder =
        unsafe { SHGetKnownFolderItem::<IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None) };
    let folder = match folder {
        Ok(folder) => folder,
        Err(error) => {
            eprintln!("LunaSeek: 无法打开应用列表：{error}");
            return Vec::new();
        }
    };
    let enumerator = unsafe { folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) };
    let enumerator = match enumerator {
        Ok(enumerator) => enumerator,
        Err(error) => {
            eprintln!("LunaSeek: 无法枚举应用列表：{error}");
            return Vec::new();
        }
    };
    let mut records = Vec::new();
    loop {
        let mut item = [None];
        let mut fetched = 0u32;
        let next = unsafe { enumerator.Next(&mut item, Some(&mut fetched)) };
        if next.is_err() || fetched == 0 {
            break;
        }
        let Some(item) = item[0].take() else {
            continue;
        };
        let Some(record) = apps_folder_record(&item, aliases) else {
            continue;
        };
        records.push(record);
    }
    records
}

fn apps_folder_record(
    item: &IShellItem,
    aliases: &HashMap<String, Vec<String>>,
) -> Option<AppRecord> {
    let aumid = shell_display_name(item, SIGDN_PARENTRELATIVEPARSING)?;
    if !aumid.contains('!') {
        return None;
    }
    let alias_names = aliases
        .get(&aumid.to_ascii_lowercase())
        .cloned()
        .unwrap_or_default();
    let raw = shell_display_name(item, SIGDN_NORMALDISPLAY)?;
    let title = display_title(&raw, &alias_names)?;
    if should_skip_name(&title) {
        return None;
    }
    app_record(title, aumid, alias_names)
}

fn display_title(raw: &str, alias_names: &[String]) -> Option<String> {
    if !raw.starts_with("@{") {
        return (!raw.is_empty()).then(|| raw.to_string());
    }
    if let Some(resolved) = resolve_indirect_string(raw) {
        if !resolved.is_empty() && !resolved.starts_with("@{") {
            return Some(resolved);
        }
    }
    alias_names.first().map(|name| title_from_alias(name))
}

fn resolve_indirect_string(source: &str) -> Option<String> {
    let wide = wide_null(source);
    let mut buffer = vec![0u16; 512];
    unsafe {
        windows::Win32::UI::Shell::SHLoadIndirectString(PCWSTR(wide.as_ptr()), &mut buffer, None)
            .ok()?;
    }
    let text = string_from_wide(&buffer);
    (!text.is_empty()).then_some(text)
}

fn title_from_alias(alias: &str) -> String {
    let stem = Path::new(alias)
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| alias.to_string());
    let mut chars = stem.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => stem,
    }
}

fn app_record(title: String, aumid: String, aliases: Vec<String>) -> Option<AppRecord> {
    if title.is_empty() || aumid.is_empty() {
        return None;
    }
    let subtitle = if let Some(alias) = aliases.first() {
        alias.clone()
    } else {
        aumid.split('!').next().unwrap_or(&aumid).to_string()
    };
    Some(AppRecord {
        id: AppId(format!("pkg:{aumid}")),
        title: title.clone(),
        keys: keys_from_names(&title, &aliases.join(" ")),
        subtitle,
        launch_file: "explorer.exe".to_string(),
        launch_args: format!("shell:AppsFolder\\{aumid}"),
        launch_dir: String::new(),
        can_elevate: false,
    })
}

fn shell_display_name(item: &IShellItem, kind: windows::Win32::UI::Shell::SIGDN) -> Option<String> {
    unsafe {
        let name = item.GetDisplayName(kind).ok()?;
        let text = name.to_string().ok();
        CoTaskMemFree(Some(name.as_ptr().cast()));
        text.map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    }
}

/// 用户目录 `WindowsApps` 里的执行别名，按小写的应用用户模型 ID 归组。重解析数据带有应用用户模型 ID，
/// 提权进程读不到包清单时仍能让 `mspaint` 搜到画图。
fn execution_aliases(profile: Option<&Path>) -> HashMap<String, Vec<String>> {
    let mut aliases: HashMap<String, Vec<String>> = HashMap::new();
    let Some(dir) = windows_apps_dir(profile) else {
        return aliases;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return aliases;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            continue;
        }
        let Some(name) = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        let Some(aumid) = execution_alias_aumid(&path) else {
            continue;
        };
        push_alias(
            aliases.entry(aumid.to_ascii_lowercase()).or_default(),
            &name,
        );
    }
    aliases
}

fn windows_apps_dir(profile: Option<&Path>) -> Option<PathBuf> {
    if let Some(profile) = profile {
        let dir = profile.join(r"AppData\Local\Microsoft\WindowsApps");
        if dir.is_dir() {
            return Some(dir);
        }
    }
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|dir| dir.join(r"Microsoft\WindowsApps"))
        .filter(|dir| dir.is_dir())
}

fn execution_alias_aumid(path: &Path) -> Option<String> {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0),
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .ok()?
    };
    let mut buffer = vec![0u8; 16 * 1024];
    let mut returned = 0u32;
    let read = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_GET_REPARSE_POINT,
            None,
            0,
            Some(buffer.as_mut_ptr().cast()),
            buffer.len() as u32,
            Some(&mut returned),
            None,
        )
    };
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(handle);
    }
    read.ok()?;
    let header = returned as usize;
    let bytes = &buffer[..header.min(buffer.len())];
    if bytes.len() < 8 {
        return None;
    }
    let tag = u32::from_le_bytes(bytes[0..4].try_into().ok()?);
    if tag != IO_REPARSE_TAG_APPEXECLINK {
        return None;
    }
    let length = u16::from_le_bytes(bytes[4..6].try_into().ok()?) as usize;
    let end = (8 + length).min(bytes.len());
    utf16_strings(&bytes[8..end])
        .into_iter()
        .find(|text| text.contains('!'))
}

fn utf16_strings(payload: &[u8]) -> Vec<String> {
    let mut strings = Vec::new();
    let mut units = Vec::new();
    let mut index = 0;
    while index + 1 < payload.len() {
        let unit = u16::from_le_bytes([payload[index], payload[index + 1]]);
        index += 2;
        if unit == 0 {
            if !units.is_empty() {
                if let Ok(text) = String::from_utf16(&units) {
                    strings.push(text);
                }
                units.clear();
            }
            continue;
        }
        units.push(unit);
    }
    strings
}

const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
const IO_REPARSE_TAG_APPEXECLINK: u32 = 0x8000_001B;

fn should_skip_name(name: &str) -> bool {
    let folded = name.to_lowercase();
    const PREFIXES: &[&str] = &["卸载", "uninstall"];
    PREFIXES
        .iter()
        .any(|prefix| folded.starts_with(&prefix.to_lowercase()))
}

fn resolved_target_is_runnable(file: &str) -> bool {
    !should_skip_target(file) && Path::new(file).is_file()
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

    use super::{
        aliases_from_manifest, resolved_target_is_runnable, should_skip_name, should_skip_target,
    };

    #[test]
    fn skips_uninstallers_and_keeps_programs() {
        assert!(should_skip_name("卸载 微信"));
        assert!(should_skip_name("Uninstall Visual Studio"));
        assert!(!should_skip_name("Visual Studio Code"));
    }

    /// 夹具目录里放各种快捷方式，不看本机装了什么。
    #[test]
    fn fixture_start_menu_keeps_programs_and_drops_the_rest() {
        let root = std::env::temp_dir().join(format!("lunaseek-menu-{}", std::process::id()));
        let menu = root.join("menu");
        let work = root.join("work");
        std::fs::create_dir_all(menu.join("Nested")).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let exe = root.join("Tool.exe");
        let gone = root.join("gone.exe");
        let manual = root.join("manual.txt");
        for file in [&exe, &gone, &manual] {
            std::fs::write(file, b"MZ").unwrap();
        }
        write_shortcut(&menu.join("Tool.lnk"), &exe, &work);
        write_shortcut(&menu.join("Nested").join("Tool deeper.lnk"), &exe, &work);
        write_shortcut(&menu.join("Uninstall Tool.lnk"), &exe, &work);
        write_shortcut(&menu.join("Manual.lnk"), &manual, &work);
        write_shortcut(&menu.join("Gone.lnk"), &gone, &work);
        std::fs::remove_file(&gone).unwrap();

        let mut merged = std::collections::HashMap::new();
        super::walk_shortcuts(&menu, None, &mut merged);
        let records: Vec<_> = merged.into_values().map(|item| item.record).collect();
        assert_eq!(records.len(), 1, "{records:?}");
        assert_eq!(records[0].title, "Tool");
        assert_eq!(records[0].subtitle, "Tool.exe");
        assert_eq!(Path::new(&records[0].launch_dir), work);

        write_shortcut(&menu.join("Tool.lnk"), &exe, &root.join("missing"));
        let record = super::shortcut_record(&menu.join("Tool.lnk"), None).unwrap();
        assert!(record.launch_dir.is_empty(), "不存在的起始位置不能用");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 只检查对任何机器都成立的事。具体程序能不能搜到，由沙箱测试负责。
    #[test]
    fn scanned_records_can_all_be_launched() {
        for app in super::scan_installed_apps() {
            assert!(!app.launch_file.starts_with(r"\\?\"), "{app:?}");
            assert!(
                app.launch_file == "explorer.exe" || Path::new(&app.launch_file).is_file(),
                "{app:?}"
            );
        }
    }

    #[test]
    fn unresolved_store_name_falls_back_to_the_alias() {
        assert_eq!(
            super::display_title("@{Microsoft.WindowsNotepad}", &["notepad.exe".into()]).as_deref(),
            Some("Notepad")
        );
        assert_eq!(
            super::display_title("Notepad", &["notepad.exe".into()]).as_deref(),
            Some("Notepad")
        );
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
    fn shortcut_resolved_into_the_admin_profile_is_indexed_from_the_login_profile() {
        let root = std::env::temp_dir().join(format!(
            "lunaseek-shift-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let root = PathBuf::from(crate::dos_path(
            &root.canonicalize().unwrap().to_string_lossy(),
        ));
        let relative = r"AppData\Local\Programs\winc\winc.exe";
        let admin = root.join("admin");
        let login = root.join("login");
        for profile in [&admin, &login] {
            let exe = profile.join(relative);
            std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
            std::fs::write(&exe, b"MZ").unwrap();
        }
        let link = root.join("Winc.lnk");
        write_shortcut(&link, &admin.join(relative), &admin.join("AppData"));
        std::fs::remove_dir_all(admin.join("AppData")).unwrap();
        std::fs::create_dir_all(admin.join(relative).parent().unwrap()).unwrap();
        std::fs::write(admin.join(relative), b"MZ").unwrap();
        std::fs::remove_file(admin.join(relative)).unwrap();

        assert!(
            super::shortcut_record(&link, None).is_none(),
            "不转换时目标不存在，应该被过滤"
        );
        let shift = super::ProfileShift::between(admin, login.clone()).expect("两个不同的用户");
        let record = super::shortcut_record(&link, Some(&shift)).expect("登录用户的程序");
        assert_eq!(record.title, "Winc");
        assert!(record
            .launch_file
            .eq_ignore_ascii_case(&login.join(relative).to_string_lossy()));
        assert!(
            record
                .launch_dir
                .eq_ignore_ascii_case(&login.join("AppData").to_string_lossy()),
            "起始位置也要换成登录用户的目录: {}",
            record.launch_dir
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn profile_shift_only_applies_between_different_users() {
        assert!(super::ProfileShift::between(
            PathBuf::from(r"C:\Users\KTIAN01"),
            PathBuf::from(r"C:\Users\ktian01"),
        )
        .is_none());
        assert_eq!(
            super::strip_prefix_ignore_case(
                Path::new(r"C:\Users\ADM\AppData\a.exe"),
                Path::new(r"C:\Users\adm"),
            ),
            Some(PathBuf::from(r"AppData\a.exe"))
        );
        assert!(super::strip_prefix_ignore_case(
            Path::new(r"C:\Users\admin\a.exe"),
            Path::new(r"C:\Users\adm"),
        )
        .is_none());
    }

    #[test]
    fn packaged_apps_query_the_session_user_when_known() {
        assert_eq!(super::package_query_sid(Some("S-1-5-21-1")), "S-1-5-21-1");
        assert_eq!(super::package_query_sid(None), "");
    }

    #[test]
    #[ignore = "需要有人登录的桌面会话，CI 上没有；沙箱测试会覆盖"]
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
    fn manifest_aliases_include_the_name_users_type() {
        let manifest = r#"
            <Application Executable="Paint\Paint.exe">
              <uap5:Extension Category="windows.appExecutionAlias">
                <uap5:AppExecutionAlias>
                  <uap5:ExecutionAlias Alias="mspaint.exe"/>
                </uap5:AppExecutionAlias>
              </uap5:Extension>
            </Application>
        "#;
        assert_eq!(
            aliases_from_manifest(manifest),
            vec!["mspaint.exe".to_string(), "Paint.exe".to_string()]
        );
    }

    #[test]
    fn missing_shortcut_targets_are_not_runnable() {
        assert!(!resolved_target_is_runnable(
            r"D:\missing\VenusSimulator.exe"
        ));
        assert!(!resolved_target_is_runnable(r"C:\App\readme.pdf"));
        let current = std::env::current_exe().expect("test executable");
        assert!(resolved_target_is_runnable(
            current.to_str().expect("utf8 path")
        ));
    }

    #[test]
    fn indexed_paths_drop_the_extended_prefix() {
        let current = std::env::current_exe().expect("test executable");
        let normalized = super::normalize_resolved_launch_path(&current.to_string_lossy());
        assert!(
            !normalized.starts_with(r"\\?\"),
            "索引路径不应带扩展前缀: {normalized}"
        );
        assert!(std::path::Path::new(&normalized).is_file());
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

        let link = root.join("Portable Link.lnk");
        // Shell 不给上面那个假的 PE 建快捷方式，用测试程序自己当目标。
        write_shortcut(&link, &std::env::current_exe().unwrap(), &root);
        let record = super::custom_app(&link).expect("shortcut");
        assert_eq!(record.title, "Portable Link");
        assert!(record.can_elevate);
        assert_eq!(record.launch_file, link.to_string_lossy());
        assert!(record.subtitle.contains("Portable Link.lnk"));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn write_shortcut(link_path: &Path, target: &Path, start_in: &Path) {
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
            link.SetWorkingDirectory(PCWSTR(wide(start_in).as_ptr()))
                .unwrap();
            let persist: IPersistFile = link.cast().unwrap();
            persist
                .Save(PCWSTR(wide(link_path).as_ptr()), true)
                .unwrap();
        }
    }
}
