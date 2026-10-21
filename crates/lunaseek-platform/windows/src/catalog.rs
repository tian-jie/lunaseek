use std::collections::HashMap;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use lunaseek_core::{keys_from_names, AppId, AppRecord};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
    STGM,
};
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

/// 扫描开始菜单快捷方式和当前用户的打包应用。
pub fn scan_installed_apps() -> Vec<AppRecord> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let mut merged: HashMap<AppId, Candidate> = HashMap::new();
    for root in start_menu_roots() {
        walk_shortcuts(&root, &mut merged);
    }
    for record in packaged_apps() {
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

fn start_menu_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(program_data) = std::env::var_os("ProgramData") {
        roots.push(PathBuf::from(program_data).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Some(app_data) = std::env::var_os("APPDATA") {
        roots.push(PathBuf::from(app_data).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    roots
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
    let executable = Path::new(&resolved.file)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let id = AppId(format!(
        "win32:{}\\0{}",
        resolved.file.to_lowercase(),
        resolved.args.to_lowercase()
    ));
    Some(AppRecord {
        id,
        title: display.clone(),
        keys: keys_from_names(&display, &executable),
        subtitle: executable,
        launch_file: resolved.file,
        launch_args: resolved.args,
        can_elevate: true,
    })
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

fn packaged_apps() -> Vec<AppRecord> {
    let packages = windows::Management::Deployment::PackageManager::new().ok();
    let Some(manager) = packages else {
        return Vec::new();
    };
    let found = match manager.FindPackagesByUserSecurityId(&windows::core::HSTRING::new()) {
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
