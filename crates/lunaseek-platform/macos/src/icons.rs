use std::io;
use std::path::Path;

use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

pub struct ApplicationIcon {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

pub fn load_application_icon(path: &str) -> io::Result<ApplicationIcon> {
    let path_ref = Path::new(path);
    if !path_ref.is_absolute()
        || !path_ref
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid application bundle path: {path}"),
        ));
    }
    if !std::fs::metadata(path_ref)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("application bundle not found: {path}"),
        ));
    }
    autoreleasepool(|_| {
        let size = 64usize;
        let image = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(path));
        let mut rect = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(size as f64, size as f64),
        );
        let cg_image = unsafe { image.CGImageForProposedRect_context_hints(&mut rect, None, None) }
            .ok_or_else(|| io::Error::other(format!("cannot decode application icon: {path}")))?;
        let space = CGColorSpace::new_device_rgb()
            .ok_or_else(|| io::Error::other("cannot create icon color space"))?;
        let mut pixels = vec![0u8; size * size * 4];
        let context = unsafe {
            CGBitmapContextCreate(
                pixels.as_mut_ptr().cast(),
                size,
                size,
                8,
                size * 4,
                Some(&space),
                CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0,
            )
        }
        .ok_or_else(|| io::Error::other("cannot create application icon bitmap"))?;
        CGContext::draw_image(Some(&context), rect, Some(&cg_image));
        drop(context);
        for pixel in pixels.chunks_exact_mut(4) {
            let alpha = u32::from(pixel[3]);
            if alpha != 0 {
                for channel in &mut pixel[..3] {
                    *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
                }
            }
        }
        Ok(ApplicationIcon {
            width: size as u32,
            height: size as u32,
            pixels,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_real_application_icon_on_a_background_thread() {
        std::thread::spawn(|| {
            let icon =
                load_application_icon("/System/Applications/Utilities/Terminal.app").unwrap();
            assert_eq!((icon.width, icon.height), (64, 64));
            assert_eq!(icon.pixels.len(), 64 * 64 * 4);
            assert!(icon.pixels.chunks_exact(4).any(|pixel| pixel[3] > 200));
            assert!(icon.pixels.chunks_exact(4).any(|pixel| pixel[3] == 0));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn missing_bundles_are_explicit_errors_not_generic_icons() {
        assert_eq!(
            load_application_icon("/nonexistent/LunaSeek.app")
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::NotFound
        );
    }
}
