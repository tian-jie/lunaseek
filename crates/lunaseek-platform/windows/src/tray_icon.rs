//! 嵌入的托盘 PNG → `HICON`。

use std::io::Cursor;
use std::sync::Mutex;

use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, HGDIOBJ};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, HICON, ICONINFO};

const TRAY_PNG: &[u8] = include_bytes!("../assets/tray.png");
const TRAY_ICON_SIZE: u32 = 32;

/// 以 `usize` 保存句柄，便于在 `static` 中跨线程共享。
static TRAY_HICON: Mutex<Option<usize>> = Mutex::new(None);

pub(crate) fn tray_icon() -> Option<HICON> {
    let mut guard = TRAY_HICON
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if let Some(handle) = *guard {
        return Some(HICON(handle as *mut _));
    }
    let icon = unsafe { create_tray_icon() }?;
    *guard = Some(icon.0 as usize);
    Some(icon)
}

pub(crate) fn destroy_tray_icon() {
    let mut guard = TRAY_HICON
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if let Some(handle) = guard.take() {
        unsafe {
            let _ = DestroyIcon(HICON(handle as *mut _));
        }
    }
}

unsafe fn create_tray_icon() -> Option<HICON> {
    let image = image::ImageReader::new(Cursor::new(TRAY_PNG))
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    let rgba = image
        .resize_exact(
            TRAY_ICON_SIZE,
            TRAY_ICON_SIZE,
            image::imageops::FilterType::Lanczos3,
        )
        .to_rgba8();
    rgba_to_hicon(TRAY_ICON_SIZE, TRAY_ICON_SIZE, rgba.as_raw())
}

unsafe fn rgba_to_hicon(width: u32, height: u32, rgba: &[u8]) -> Option<HICON> {
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .and_then(|len| len.checked_mul(4))?;
    if rgba.len() != pixels {
        return None;
    }

    let mut bgra = vec![0u8; pixels];
    for (dest, src) in bgra.chunks_exact_mut(4).zip(rgba.chunks_exact(4)) {
        dest[0] = src[2];
        dest[1] = src[1];
        dest[2] = src[0];
        dest[3] = src[3];
    }

    let row_bytes = ((width + 7) / 8) as usize;
    let mut mask_bits = vec![0u8; row_bytes * height as usize];
    for y in 0..height {
        for x in 0..width {
            let alpha = rgba[((y * width + x) * 4 + 3) as usize];
            if alpha < 128 {
                let index = (y as usize) * row_bytes + (x as usize) / 8;
                mask_bits[index] |= 1 << (7 - (x % 8));
            }
        }
    }

    let color = CreateBitmap(
        width as i32,
        height as i32,
        1,
        32,
        Some(bgra.as_ptr().cast()),
    );
    if color.is_invalid() {
        return None;
    }
    let mask = CreateBitmap(
        width as i32,
        height as i32,
        1,
        1,
        Some(mask_bits.as_ptr().cast()),
    );
    if mask.is_invalid() {
        let _ = DeleteObject(HGDIOBJ::from(color));
        return None;
    }

    let icon_info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask,
        hbmColor: color,
    };
    let icon = CreateIconIndirect(&icon_info).ok();
    let _ = DeleteObject(HGDIOBJ::from(color));
    let _ = DeleteObject(HGDIOBJ::from(mask));
    icon
}
