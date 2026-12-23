use std::collections::HashMap;
use std::path::{Path, PathBuf};

use lunaseek_core::{fold_usage_path, UsageMark};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    REG_BINARY, REG_DWORD,
};
use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};

use crate::catalog::resolve_shortcut_as_process;

/// 读取 Windows 自己记下的启动次数，供搜索把常用程序排到前面。
pub fn usage_marks() -> Vec<UsageMark> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let mut marks = Vec::new();
    let mut folders = HashMap::new();
    for (name, launches, last) in user_assist_entries() {
        push_mark(&mut marks, &mut folders, &name, launches, last);
    }
    for (name, launches) in app_launch_entries() {
        push_mark(&mut marks, &mut folders, &name, launches, 0);
    }
    marks
}

fn push_mark(
    marks: &mut Vec<UsageMark>,
    folders: &mut HashMap<String, PathBuf>,
    name: &str,
    launches: u32,
    last: u64,
) {
    if launches == 0 || name.is_empty() || name.starts_with("UEME_") {
        return;
    }
    if name.contains('!') && !name.contains('\\') && !name.contains('/') {
        marks.push(UsageMark {
            launches,
            last_launched_ms: last,
            target_folded: format!("pkg:{}", name.to_lowercase()),
        });
        return;
    }
    let expanded = expand_known_folder(name, folders);
    let target = if Path::new(&expanded)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
    {
        resolve_shortcut_as_process(Path::new(&expanded))
            .map(|file| crate::expand_environment(&file))
            .filter(|file| Path::new(file).is_file())
            .unwrap_or(expanded)
    } else {
        expanded
    };
    if !target.contains('\\') && !target.contains('/') && !target.contains(':') {
        return;
    }
    let folded = if Path::new(&target).exists() {
        Path::new(&target)
            .canonicalize()
            .map(|path| fold_usage_path(&path.to_string_lossy()))
            .unwrap_or_else(|_| fold_usage_path(&target))
    } else {
        fold_usage_path(&target)
    };
    marks.push(UsageMark {
        launches,
        last_launched_ms: last,
        target_folded: folded,
    });
}

fn expand_known_folder(name: &str, folders: &mut HashMap<String, PathBuf>) -> String {
    let Some(rest) = name.strip_prefix('{') else {
        return name.to_string();
    };
    let Some((guid, tail)) = rest.split_once('}') else {
        return name.to_string();
    };
    let guid = format!("{{{guid}}}");
    if !folders.contains_key(&guid) {
        let folder = known_folder(&guid).unwrap_or_default();
        folders.insert(guid.clone(), folder);
    }
    let Some(root) = folders.get(&guid).cloned() else {
        return name.to_string();
    };
    if root.as_os_str().is_empty() {
        return name.to_string();
    }
    let tail = tail.trim_start_matches(['\\', '/']);
    root.join(tail).to_string_lossy().into_owned()
}

fn known_folder(guid: &str) -> Option<PathBuf> {
    let parsed = parse_guid(guid)?;
    unsafe {
        let pwstr = SHGetKnownFolderPath(&parsed, KF_FLAG_DEFAULT, None).ok()?;
        let text = pwstr.to_string().ok().filter(|path| !path.is_empty());
        CoTaskMemFree(Some(pwstr.as_ptr().cast()));
        text.map(PathBuf::from)
    }
}

fn user_assist_entries() -> Vec<(String, u32, u64)> {
    let mut entries = Vec::new();
    unsafe {
        let Some(root) = open_key(
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\UserAssist",
        ) else {
            return entries;
        };
        for subkey in enum_subkeys(root) {
            let count_key = format!(r"{subkey}\Count");
            let Some(key) = open_key(root, &count_key) else {
                continue;
            };
            for (name, bytes, kind) in enum_values(key) {
                if kind != REG_BINARY.0 {
                    continue;
                }
                let Some((launches, last)) = parse_userassist_blob(&bytes) else {
                    continue;
                };
                entries.push((rot13(&name), launches, last));
            }
            let _ = RegCloseKey(key);
        }
        let _ = RegCloseKey(root);
    }
    entries
}

fn app_launch_entries() -> Vec<(String, u32)> {
    let mut entries = Vec::new();
    unsafe {
        let Some(key) = open_key(
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\FeatureUsage\AppLaunch",
        ) else {
            return entries;
        };
        for (name, bytes, kind) in enum_values(key) {
            if kind == REG_DWORD.0 && bytes.len() >= 4 {
                let launches = u32::from_le_bytes(bytes[..4].try_into().unwrap_or([0; 4]));
                entries.push((name, launches));
            }
        }
        let _ = RegCloseKey(key);
    }
    entries
}

unsafe fn open_key(parent: HKEY, subkey: &str) -> Option<HKEY> {
    let mut key = HKEY::default();
    let name = wide(subkey);
    let status = RegOpenKeyExW(parent, PCWSTR(name.as_ptr()), None, KEY_READ, &mut key);
    (status == ERROR_SUCCESS).then_some(key)
}

unsafe fn enum_subkeys(key: HKEY) -> Vec<String> {
    let mut names = Vec::new();
    let mut index = 0u32;
    loop {
        let mut buffer = vec![0u16; 256];
        let mut length = buffer.len() as u32;
        let status = RegEnumKeyExW(
            key,
            index,
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut length,
            None,
            None,
            None,
            None,
        );
        if status != ERROR_SUCCESS {
            break;
        }
        names.push(String::from_utf16_lossy(&buffer[..length as usize]));
        index += 1;
        if index > 10_000 {
            break;
        }
    }
    names
}

unsafe fn enum_values(key: HKEY) -> Vec<(String, Vec<u8>, u32)> {
    let mut values = Vec::new();
    let mut index = 0u32;
    loop {
        let mut name = vec![0u16; 1024];
        let mut name_len = name.len() as u32;
        let mut kind = 0u32;
        let mut data = vec![0u8; 2048];
        let mut data_len = data.len() as u32;
        let status = RegEnumValueW(
            key,
            index,
            Some(PWSTR(name.as_mut_ptr())),
            &mut name_len,
            None,
            Some(&mut kind),
            Some(data.as_mut_ptr()),
            Some(&mut data_len),
        );
        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        if status == ERROR_MORE_DATA {
            index += 1;
            continue;
        }
        if status != ERROR_SUCCESS {
            break;
        }
        let label = String::from_utf16_lossy(&name[..name_len as usize]);
        data.truncate(data_len as usize);
        values.push((label, data, kind));
        index += 1;
        if index > 100_000 {
            break;
        }
    }
    values
}

fn parse_guid(text: &str) -> Option<windows::core::GUID> {
    let text = text.trim_matches(|ch| ch == '{' || ch == '}');
    let mut parts = text.split('-');
    let data1 = u32::from_str_radix(parts.next()?, 16).ok()?;
    let data2 = u16::from_str_radix(parts.next()?, 16).ok()?;
    let data3 = u16::from_str_radix(parts.next()?, 16).ok()?;
    let fourth = parts.next()?;
    let fifth = parts.next()?;
    if parts.next().is_some() || fourth.len() != 4 || fifth.len() != 12 {
        return None;
    }
    let tail = format!("{fourth}{fifth}");
    let mut data4 = [0u8; 8];
    for (index, byte) in data4.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&tail[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(windows::core::GUID::from_values(data1, data2, data3, data4))
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn rot13(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            'a'..='z' => char::from(b'a' + (ch as u8 - b'a' + 13) % 26),
            'A'..='Z' => char::from(b'A' + (ch as u8 - b'A' + 13) % 26),
            other => other,
        })
        .collect()
}

pub(crate) fn parse_userassist_blob(bytes: &[u8]) -> Option<(u32, u64)> {
    if bytes.len() < 8 {
        return None;
    }
    let launches = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    if launches == 0 {
        return None;
    }
    let last = if bytes.len() >= 72 {
        let filetime = u64::from_le_bytes(bytes[64..72].try_into().ok()?);
        filetime_to_unix_ms(filetime)
    } else {
        0
    };
    Some((launches, last))
}

fn filetime_to_unix_ms(filetime: u64) -> u64 {
    const EPOCH_DIFF: u64 = 11_644_473_600_000_0000;
    if filetime < EPOCH_DIFF {
        return 0;
    }
    let unix_ms = (filetime - EPOCH_DIFF) / 10_000;
    let year_2000 = 946_684_800_000u64;
    let year_2100 = 4_102_444_800_000u64;
    if (year_2000..year_2100).contains(&unix_ms) {
        unix_ms
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::{filetime_to_unix_ms, parse_userassist_blob, rot13};

    #[test]
    fn rot13_round_trips_program_names() {
        assert_eq!(rot13("Zvpeb"), "Micro");
        assert_eq!(
            rot13(&rot13(r"{GUID}\Visual Studio Code.lnk")),
            r"{GUID}\Visual Studio Code.lnk"
        );
    }

    #[test]
    fn userassist_blob_reads_count_and_ignores_a_zero_count() {
        let mut bytes = vec![0u8; 72];
        bytes[4..8].copy_from_slice(&5u32.to_le_bytes());
        let filetime = 11_644_473_600_000_0000u64 + 1_700_000_000_000u64 * 10_000;
        bytes[64..72].copy_from_slice(&filetime.to_le_bytes());
        let (launches, last) = parse_userassist_blob(&bytes).expect("count");
        assert_eq!(launches, 5);
        assert_eq!(last, 1_700_000_000_000);
        bytes[4..8].copy_from_slice(&0u32.to_le_bytes());
        assert!(parse_userassist_blob(&bytes).is_none());
    }

    #[test]
    fn filetime_outside_the_calendar_is_ignored() {
        assert_eq!(filetime_to_unix_ms(0), 0);
        assert_eq!(filetime_to_unix_ms(u64::MAX), 0);
    }
}
