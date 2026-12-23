use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON,
    SHGFI_LARGEICON, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

pub struct IconRgba {
    pub id: String,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

pub fn load_icons(apps: &[lunaseek_core::AppRecord]) -> Vec<IconRgba> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    apps.iter().filter_map(icon_for).collect()
}

fn icon_for(app: &lunaseek_core::AppRecord) -> Option<IconRgba> {
    let parsing = icon_parsing_name(&app.launch_file, &app.launch_args)?;
    let (width, height, pixels) = icon_rgba(&parsing)?;
    Some(IconRgba {
        id: app.id.0.clone(),
        width,
        height,
        pixels,
    })
}

/// 图标查询用的 Shell 名字。打包应用走 AppsFolder，Win32 去掉 `\\?\`。
pub(crate) fn icon_parsing_name(launch_file: &str, launch_args: &str) -> Option<String> {
    if launch_file.eq_ignore_ascii_case("explorer.exe") {
        let aumid = launch_args
            .strip_prefix("shell:AppsFolder\\")
            .filter(|aumid| !aumid.is_empty())?;
        return Some(format!(r"shell:AppsFolder\{aumid}"));
    }
    let file = crate::dos_path(launch_file);
    Path::new(&file).is_file().then_some(file)
}

fn icon_rgba(parsing_name: &str) -> Option<(u32, u32, Vec<u8>)> {
    shell_item_rgba(parsing_name).or_else(|| file_icon_rgba(Path::new(parsing_name)))
}

fn shell_item_rgba(parsing_name: &str) -> Option<(u32, u32, Vec<u8>)> {
    let wide = wide_null(parsing_name);
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let bitmap = factory
            .GetImage(
                SIZE { cx: 64, cy: 64 },
                SIIGBF_ICONONLY | SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?;
        let image = hbitmap_to_rgba(bitmap, true);
        let _ = DeleteObject(bitmap.into());
        image
    }
}

fn file_icon_rgba(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    if !path.is_file() {
        return None;
    }
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let mut info = SHFILEINFOW::default();
        let result = SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            Default::default(),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if result == 0 || info.hIcon.is_invalid() {
            return None;
        }
        let image = hicon_to_rgba(info.hIcon);
        let _ = DestroyIcon(info.hIcon);
        image
    }
}

fn wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn hbitmap_to_rgba(bitmap: HBITMAP, premultiplied: bool) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let mut info = BITMAP::default();
        if GetObjectW(
            bitmap.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut info as *mut BITMAP as *mut _),
        ) == 0
        {
            return None;
        }
        let width = info.bmWidth.unsigned_abs();
        let height = info.bmHeight.unsigned_abs();
        let pixels = read_dib(bitmap, width, height)?;
        Some((width, height, finish_pixels(pixels, premultiplied)))
    }
}

fn hicon_to_rgba(icon: HICON) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let mut icon_info = ICONINFO::default();
        GetIconInfo(icon, &mut icon_info).ok()?;
        let mut bitmap = BITMAP::default();
        if GetObjectW(
            icon_info.hbmColor.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bitmap as *mut BITMAP as *mut _),
        ) == 0
        {
            let _ = DeleteObject(icon_info.hbmColor.into());
            let _ = DeleteObject(icon_info.hbmMask.into());
            return None;
        }
        let width = bitmap.bmWidth.unsigned_abs();
        let height = bitmap.bmHeight.unsigned_abs();
        let pixels = read_dib(icon_info.hbmColor, width, height);
        let _ = DeleteObject(icon_info.hbmColor.into());
        let _ = DeleteObject(icon_info.hbmMask.into());
        let pixels = pixels?;
        Some((width, height, finish_pixels(pixels, false)))
    }
}

fn read_dib(bitmap: HBITMAP, width: u32, height: u32) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || width > 256 || height > 256 {
        return None;
    }
    unsafe {
        let mut header = BITMAPINFOHEADER::default();
        header.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        header.biWidth = width as i32;
        header.biHeight = -(height as i32);
        header.biPlanes = 1;
        header.biBitCount = 32;
        header.biCompression = BI_RGB.0;
        let mut info = BITMAPINFO {
            bmiHeader: header,
            ..Default::default()
        };
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        let dc = GetDC(None);
        let rows = GetDIBits(
            dc,
            bitmap,
            0,
            height,
            Some(pixels.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        if rows == 0 {
            return None;
        }
        Some(pixels)
    }
}

fn finish_pixels(mut pixels: Vec<u8>, premultiplied: bool) -> Vec<u8> {
    let mut any_alpha = false;
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        if pixel[3] != 0 {
            any_alpha = true;
        }
    }
    if !any_alpha {
        for pixel in pixels.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        return pixels;
    }
    if premultiplied {
        for pixel in pixels.chunks_exact_mut(4) {
            let alpha = u32::from(pixel[3]);
            if alpha == 0 || alpha == 255 {
                continue;
            }
            for channel in &mut pixel[..3] {
                *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::icon_parsing_name;

    #[test]
    fn parsing_name_strips_extended_prefix_and_keeps_store_apps() {
        assert_eq!(
            icon_parsing_name(r"\\?\C:\Windows\System32\notepad.exe", ""),
            Path::new(r"C:\Windows\System32\notepad.exe")
                .is_file()
                .then(|| r"C:\Windows\System32\notepad.exe".to_string())
        );
        assert_eq!(
            icon_parsing_name(
                "explorer.exe",
                r"shell:AppsFolder\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"
            ),
            Some(r"shell:AppsFolder\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App".to_string())
        );
        assert!(icon_parsing_name("explorer.exe", "shell:AppsFolder\\").is_none());
        assert!(icon_parsing_name(r"D:\missing\gone.exe", "").is_none());
    }

    #[test]
    fn extended_path_yields_pixels() {
        let current = std::env::current_exe().expect("test executable");
        let extended = format!(r"\\?\{}", current.display());
        let record = lunaseek_core::AppRecord {
            id: lunaseek_core::AppId("self".into()),
            title: "LunaSeek".into(),
            keys: lunaseek_core::keys_from_names("LunaSeek", "lunaseek"),
            subtitle: String::new(),
            launch_file: extended,
            launch_args: String::new(),
            launch_dir: String::new(),
            can_elevate: true,
        };
        let icon = super::icon_for(&record).expect("executable icon");
        assert!(icon.width >= 16 && icon.height >= 16);
        assert!(icon.pixels.iter().any(|byte| *byte != 0));
    }

    #[test]
    #[ignore = "需要装有商店版记事本"]
    fn store_app_yields_pixels() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
        }
        let notepad = lunaseek_core::AppRecord {
            id: lunaseek_core::AppId("pkg:Microsoft.WindowsNotepad_8wekyb3d8bbwe!App".into()),
            title: "Notepad".into(),
            keys: lunaseek_core::keys_from_names("Notepad", "notepad.exe"),
            subtitle: "notepad.exe".into(),
            launch_file: "explorer.exe".into(),
            launch_args: r"shell:AppsFolder\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App".into(),
            launch_dir: String::new(),
            can_elevate: false,
        };
        let icon = super::icon_for(&notepad).expect("notepad store icon");
        assert!(icon.pixels.iter().any(|byte| *byte != 0));
    }
}
