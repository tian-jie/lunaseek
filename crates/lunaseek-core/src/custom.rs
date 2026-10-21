//! 用户拖入的自定义可执行程序：识别、去重、与系统索引合并。

use std::path::{Path, PathBuf};

use crate::{keys_from_names, AppId, AppRecord};

pub const MAX_SEARCH_RESULTS: usize = 16;
const RESULT_ROW_PX: u32 = 56;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostOs {
    Windows,
    Macos,
    Linux,
}

pub fn host_os() -> HostOs {
    if cfg!(windows) {
        HostOs::Windows
    } else if cfg!(target_os = "macos") {
        HostOs::Macos
    } else {
        HostOs::Linux
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomEntry {
    pub id: AppId,
    pub title: String,
    pub executable_name: String,
    pub subtitle: String,
    pub launch_file: String,
    pub launch_args: String,
    pub can_elevate: bool,
}

impl CustomEntry {
    pub fn into_record(self) -> AppRecord {
        let keys = keys_from_names(&self.title, &self.executable_name);
        AppRecord {
            id: self.id,
            title: self.title,
            keys,
            subtitle: self.subtitle,
            launch_file: self.launch_file,
            launch_args: self.launch_args,
            can_elevate: self.can_elevate,
        }
    }
}

pub struct CustomCatalog {
    entries: Vec<CustomEntry>,
}

impl CustomCatalog {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn add(&mut self, entry: CustomEntry) -> bool {
        if self.entries.iter().any(|existing| existing.id == entry.id) {
            return false;
        }
        self.entries.push(entry);
        true
    }

    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.entries.len() {
            return false;
        }
        self.entries.remove(index);
        true
    }

    pub fn entries(&self) -> &[CustomEntry] {
        &self.entries
    }
}

pub fn custom_id(os: HostOs, path: &str) -> AppId {
    let key = match os {
        HostOs::Windows => path.to_lowercase(),
        HostOs::Macos | HostOs::Linux => path.to_string(),
    };
    AppId(format!("custom:{key}"))
}

pub fn merge_installed(mut installed: Vec<AppRecord>, custom: &[AppRecord]) -> Vec<AppRecord> {
    installed.extend(custom.iter().cloned());
    installed
}

/// 结果列表在工作区放得下时返回内容高度；放不下时返回整行可见高度，并要求滚动。
pub fn list_viewport(rows: usize, max_list_px: u32) -> (u32, bool) {
    if rows == 0 {
        return (0, false);
    }
    let content = (rows as u32).saturating_mul(RESULT_ROW_PX);
    let cap = max_list_px.max(RESULT_ROW_PX);
    if content <= cap {
        return (content, false);
    }
    let visible = (cap / RESULT_ROW_PX).max(1) * RESULT_ROW_PX;
    (visible.min(content), true)
}

pub fn is_pe(bytes: &[u8]) -> bool {
    if bytes.len() < 0x40 || bytes[0] != b'M' || bytes[1] != b'Z' {
        return false;
    }
    let offset = u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]) as usize;
    bytes.get(offset..offset + 4) == Some(b"PE\0\0")
}

pub fn is_elf(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x7FELF")
}

pub fn is_macho(bytes: &[u8]) -> bool {
    matches!(
        bytes.get(..4),
        Some(b"\xFE\xED\xFA\xCE")
            | Some(b"\xFE\xED\xFA\xCF")
            | Some(b"\xCE\xFA\xED\xFE")
            | Some(b"\xCF\xFA\xED\xFE")
            | Some(b"\xCA\xFE\xBA\xBE")
            | Some(b"\xBE\xBA\xFE\xCA")
    )
}

pub fn accept_path(os: HostOs, path: &Path) -> Result<CustomEntry, ()> {
    if !path.exists() {
        return Err(());
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or(())?;
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.clone());
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let subtitle = path.to_string_lossy().into_owned();
    match os {
        HostOs::Windows => {
            if extension != "exe" || !path.is_file() || !is_pe(&read_header(path)?) {
                return Err(());
            }
            Ok(direct_entry(
                os, &subtitle, &stem, &name, &subtitle, "", true,
            ))
        }
        HostOs::Macos => {
            if path.is_dir() && extension == "app" {
                if !path.join("Contents").join("MacOS").is_dir() {
                    return Err(());
                }
                return Ok(direct_entry(
                    os, &subtitle, &stem, &stem, &subtitle, "", false,
                ));
            }
            if path.is_file() && extension.is_empty() && is_macho(&read_header(path)?) {
                return Ok(direct_entry(
                    os, &subtitle, &stem, &name, &subtitle, "", false,
                ));
            }
            Err(())
        }
        HostOs::Linux => {
            if extension == "desktop" && path.is_file() {
                let text = std::fs::read_to_string(path).map_err(|_| ())?;
                let command = parse_desktop_entry(&text)?;
                let title = if command.name.is_empty() {
                    stem
                } else {
                    command.name
                };
                let executable_name = Path::new(&command.program)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| command.program.clone());
                return Ok(direct_entry(
                    os,
                    &subtitle,
                    &title,
                    &executable_name,
                    &command.program,
                    &command.args,
                    false,
                ));
            }
            if path.is_file() && is_elf(&read_header(path)?) {
                return Ok(direct_entry(
                    os, &subtitle, &stem, &name, &subtitle, "", false,
                ));
            }
            Err(())
        }
    }
}

fn direct_entry(
    os: HostOs,
    dropped_path: &str,
    title: &str,
    executable_name: &str,
    launch_file: &str,
    launch_args: &str,
    can_elevate: bool,
) -> CustomEntry {
    CustomEntry {
        id: custom_id(os, dropped_path),
        title: title.to_string(),
        executable_name: executable_name.to_string(),
        subtitle: dropped_path.to_string(),
        launch_file: launch_file.to_string(),
        launch_args: launch_args.to_string(),
        can_elevate,
    }
}

fn read_header(path: &Path) -> Result<Vec<u8>, ()> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|_| ())?;
    let mut buffer = vec![0u8; 4096];
    let read = file.read(&mut buffer).map_err(|_| ())?;
    buffer.truncate(read);
    Ok(buffer)
}

struct DesktopCommand {
    name: String,
    program: String,
    args: String,
}

fn parse_desktop_entry(text: &str) -> Result<DesktopCommand, ()> {
    let mut in_entry = false;
    let mut name = String::new();
    let mut exec = String::new();
    let mut kind = String::new();
    let mut hidden = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if in_entry {
                break;
            }
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "Type" => kind = value.trim().to_string(),
            "Name" => name = value.trim().to_string(),
            "Exec" => exec = value.trim().to_string(),
            "Hidden" => hidden = value.trim().eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    if hidden || kind != "Application" {
        return Err(());
    }
    let (program, args) = split_program(&strip_field_codes(&exec))?;
    Ok(DesktopCommand {
        name,
        program,
        args,
    })
}

fn strip_field_codes(exec: &str) -> String {
    let chars: Vec<char> = exec.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '%' && index + 1 < chars.len() {
            let next = chars[index + 1];
            if next == '%' {
                out.push('%');
                index += 2;
                continue;
            }
            if "fFuUdDnNickvm".contains(next) {
                index += 2;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn split_program(exec: &str) -> Result<(String, String), ()> {
    let mut tokens = split_command_args(exec);
    if tokens.is_empty() {
        return Err(());
    }
    let program = tokens.remove(0);
    if program.is_empty() {
        return Err(());
    }
    Ok((program, tokens.join(" ")))
}

pub fn normalize_dropped_path(path: &Path) -> PathBuf {
    let Ok(canonical) = path.canonicalize() else {
        return path.to_path_buf();
    };
    let text = canonical.to_string_lossy();
    let Some(rest) = text.strip_prefix(r"\\?\") else {
        return canonical;
    };
    if let Some(unc) = rest.strip_prefix(r"UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    PathBuf::from(rest)
}

pub fn encode_custom_paths(paths: &[String]) -> String {
    let mut out = String::from('[');
    for (index, path) in paths.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push('"');
        for ch in path.chars() {
            match ch {
                '\\' => out.push_str(r"\\"),
                '"' => out.push_str(r#"\""#),
                '\n' => out.push_str(r"\n"),
                '\r' => out.push_str(r"\r"),
                other => out.push(other),
            }
        }
        out.push('"');
    }
    out.push(']');
    out
}

pub fn decode_custom_paths(text: &str) -> Vec<String> {
    let text = text.trim();
    if !text.starts_with('[') || !text.ends_with(']') {
        return Vec::new();
    }
    let mut paths = Vec::new();
    let chars: Vec<char> = text[1..text.len() - 1].chars().collect();
    let mut index = 0;
    while index < chars.len() {
        while index < chars.len() && chars[index].is_whitespace() {
            index += 1;
        }
        if index >= chars.len() {
            break;
        }
        if chars[index] == ',' {
            index += 1;
            continue;
        }
        if chars[index] != '"' {
            return Vec::new();
        }
        index += 1;
        let mut path = String::new();
        while index < chars.len() {
            match chars[index] {
                '\\' if index + 1 < chars.len() => {
                    index += 1;
                    match chars[index] {
                        'n' => path.push('\n'),
                        'r' => path.push('\r'),
                        other => path.push(other),
                    }
                }
                '"' => {
                    index += 1;
                    paths.push(path);
                    break;
                }
                ch => path.push(ch),
            }
            index += 1;
        }
    }
    paths
}

pub fn split_command_args(args: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = args.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => quoted = !quoted,
            ch if ch.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{search, Snapshot};
    use std::collections::HashMap;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir() -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("lunaseek-custom-{nanos}"));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn entry(path: &str, title: &str) -> CustomEntry {
        CustomEntry {
            id: custom_id(HostOs::Windows, path),
            title: title.into(),
            executable_name: "tool.exe".into(),
            subtitle: path.into(),
            launch_file: path.into(),
            launch_args: String::new(),
            can_elevate: true,
        }
    }

    #[test]
    fn search_cap_is_sixteen() {
        let mut records = Vec::new();
        for index in 0..20 {
            let title = format!("tool {index}");
            records.push(AppRecord {
                id: AppId(index.to_string()),
                title: title.clone(),
                keys: keys_from_names(&title, "tool.exe"),
                subtitle: title,
                launch_file: String::new(),
                launch_args: String::new(),
                can_elevate: false,
            });
        }
        let hits = search(
            &Snapshot { records },
            &HashMap::new(),
            "tool",
            MAX_SEARCH_RESULTS,
            0,
        );
        assert_eq!(hits.len(), 16);
    }

    #[test]
    fn list_grows_until_the_work_area_then_scrolls() {
        assert_eq!(list_viewport(0, 900), (0, false));
        assert_eq!(list_viewport(4, 900), (224, false));
        assert_eq!(list_viewport(16, 896), (896, false));
        assert_eq!(list_viewport(16, 400), (392, true));
        assert_eq!(list_viewport(3, 40), (56, true));
    }

    #[test]
    fn custom_catalog_keeps_one_path_and_removes_by_index() {
        let mut catalog = CustomCatalog::new();
        let first = entry(r"C:\Tools\Alpha.exe", "Alpha");
        let second = entry(r"C:\Tools\Beta.exe", "Beta");
        assert!(catalog.add(first.clone()));
        assert!(!catalog.add(first));
        assert!(catalog.add(second));
        assert_eq!(catalog.entries().len(), 2);
        assert!(catalog.remove(0));
        assert_eq!(catalog.entries()[0].title, "Beta");
        assert!(!catalog.remove(4));
    }

    #[test]
    fn merge_keeps_system_and_custom_records_for_the_same_program() {
        let installed = AppRecord {
            id: AppId(r"win32:c:\windows\notepad.exe\0".into()),
            title: "Notepad".into(),
            keys: keys_from_names("Notepad", "notepad.exe"),
            subtitle: "notepad.exe".into(),
            launch_file: r"C:\Windows\notepad.exe".into(),
            launch_args: String::new(),
            can_elevate: true,
        };
        let custom = entry(r"C:\Windows\notepad.exe", "notepad").into_record();
        let merged = merge_installed(vec![installed.clone()], &[custom.clone()]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].id, installed.id);
        assert_eq!(merged[1].id, custom.id);
        let hits = search(
            &Snapshot { records: merged },
            &HashMap::new(),
            "notepad",
            MAX_SEARCH_RESULTS,
            0,
        );
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn windows_ids_ignore_case() {
        assert_eq!(
            custom_id(HostOs::Windows, r"C:\Tools\Alpha.exe"),
            custom_id(HostOs::Windows, r"c:\tools\alpha.exe")
        );
        assert_ne!(
            custom_id(HostOs::Linux, "/opt/Alpha"),
            custom_id(HostOs::Linux, "/opt/alpha")
        );
    }

    #[test]
    fn recognizes_executable_headers() {
        let mut pe = vec![0u8; 0x80];
        pe[0] = b'M';
        pe[1] = b'Z';
        pe[0x3C] = 0x40;
        pe[0x40..0x44].copy_from_slice(b"PE\0\0");
        assert!(is_pe(&pe));
        assert!(!is_pe(b"MZ-not-a-pe"));
        assert!(is_elf(b"\x7FELF\x02\x01"));
        assert!(!is_elf(b"#!/bin/sh"));
        assert!(is_macho(b"\xCF\xFA\xED\xFE"));
        assert!(is_macho(b"\xFE\xED\xFA\xCF"));
        assert!(!is_macho(b"text"));
    }

    #[test]
    fn accepts_platform_executables_and_rejects_the_rest() {
        let root = temp_dir();
        let exe = root.join("Tool.exe");
        let mut pe = vec![0u8; 0x80];
        pe[0] = b'M';
        pe[1] = b'Z';
        pe[0x3C] = 0x40;
        pe[0x40..0x44].copy_from_slice(b"PE\0\0");
        fs::write(&exe, &pe).unwrap();
        let accepted = accept_path(HostOs::Windows, &exe).unwrap();
        assert_eq!(accepted.title, "Tool");
        assert_eq!(accepted.launch_file, accepted.subtitle);
        assert!(accepted.can_elevate);
        assert!(accepted.id.0.starts_with("custom:"));

        let text = root.join("notes.txt");
        fs::write(&text, b"hello").unwrap();
        assert!(accept_path(HostOs::Windows, &text).is_err());
        let fake = root.join("fake.exe");
        fs::write(&fake, b"MZ").unwrap();
        assert!(accept_path(HostOs::Windows, &fake).is_err());

        let macho = root.join("helper");
        fs::write(&macho, b"\xCF\xFA\xED\xFE\x00").unwrap();
        let accepted = accept_path(HostOs::Macos, &macho).unwrap();
        assert_eq!(accepted.title, "helper");
        assert!(!accepted.can_elevate);
        assert!(accept_path(HostOs::Macos, &text).is_err());

        let bundle = root.join("Demo.app").join("Contents").join("MacOS");
        fs::create_dir_all(&bundle).unwrap();
        let accepted = accept_path(HostOs::Macos, &root.join("Demo.app")).unwrap();
        assert_eq!(accepted.title, "Demo");
        fs::create_dir_all(root.join("Empty.app")).unwrap();
        assert!(accept_path(HostOs::Macos, &root.join("Empty.app")).is_err());

        let elf = root.join("runner");
        fs::write(&elf, b"\x7FELF\x02").unwrap();
        let accepted = accept_path(HostOs::Linux, &elf).unwrap();
        assert_eq!(accepted.executable_name, "runner");
        let appimage = root.join("Editor.AppImage");
        fs::write(&appimage, b"\x7FELF\x02").unwrap();
        assert!(accept_path(HostOs::Linux, &appimage).is_ok());

        let desktop = root.join("firefox.desktop");
        fs::write(
            &desktop,
            "[Desktop Entry]\nType=Application\nName=Firefox\nExec=firefox %u\n",
        )
        .unwrap();
        let accepted = accept_path(HostOs::Linux, &desktop).unwrap();
        assert_eq!(accepted.title, "Firefox");
        assert_eq!(accepted.launch_file, "firefox");
        assert!(accepted.launch_args.is_empty());
        assert_eq!(accepted.subtitle, desktop.to_string_lossy());
        let link = root.join("site.desktop");
        fs::write(
            &link,
            "[Desktop Entry]\nType=Link\nURL=https://example.com\n",
        )
        .unwrap();
        assert!(accept_path(HostOs::Linux, &link).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn desktop_exec_keeps_quoted_program_paths() {
        let root = temp_dir();
        let desktop = root.join("editor.desktop");
        fs::write(
            &desktop,
            "[Desktop Entry]\nType=Application\nExec=\"/opt/My Editor/editor\" --new %f\n",
        )
        .unwrap();
        let accepted = accept_path(HostOs::Linux, &desktop).unwrap();
        assert_eq!(accepted.launch_file, "/opt/My Editor/editor");
        assert_eq!(accepted.launch_args, "--new");
        assert_eq!(
            split_command_args(&accepted.launch_args),
            vec!["--new".to_string()]
        );
        assert_eq!(
            split_command_args(r#""my app" --flag"#),
            vec!["my app".to_string(), "--flag".to_string()]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn path_list_roundtrips_and_normalized_paths_drop_the_extended_prefix() {
        let stored = vec![
            r"C:\Tools\My App.exe".to_string(),
            "/opt/tools/runner".to_string(),
        ];
        let decoded = decode_custom_paths(&encode_custom_paths(&stored));
        assert_eq!(decoded, stored);
        assert!(decode_custom_paths("not json").is_empty());

        let root = temp_dir();
        let file = root.join("Tool.exe");
        fs::write(&file, b"x").unwrap();
        let normalized = normalize_dropped_path(&file);
        assert!(!normalized.to_string_lossy().starts_with(r"\\?\"));
        assert_eq!(normalized.file_name().unwrap(), "Tool.exe");
        let _ = fs::remove_dir_all(&root);
    }
}
