use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, CGWindowImageOption, CGWindowListOption,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};

#[allow(deprecated)]
pub fn assert_text_visible(window_number: isize) {
    let image = objc2_core_graphics::CGWindowListCreateImage(
        NSRect::new(
            NSPoint::new(f64::INFINITY, f64::INFINITY),
            NSSize::new(0.0, 0.0),
        ),
        CGWindowListOption::OptionIncludingWindow,
        window_number.try_into().unwrap(),
        CGWindowImageOption::BoundsIgnoreFraming | CGWindowImageOption::NominalResolution,
    )
    .expect("cannot capture the test's own native window");
    let width = CGImage::width(Some(&image));
    let height = CGImage::height(Some(&image));
    let space = CGColorSpace::new_device_rgb().unwrap();
    let mut pixels = vec![0u8; width * height * 4];
    let context = unsafe {
        CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0,
        )
    }
    .unwrap();
    CGContext::draw_image(
        Some(&context),
        NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(width as f64, height as f64),
        ),
        Some(&image),
    );
    drop(context);
    let dark = (15..height.min(57))
        .flat_map(|y| (20..width.min(250)).map(move |x| (x, y)))
        .filter(|(x, y)| {
            let offset = (y * width + x) * 4;
            pixels[offset + 3] > 230
                && pixels[offset..offset + 3]
                    .iter()
                    .all(|channel| *channel < 90)
        })
        .count();
    assert!(
        dark >= 10,
        "native composited text must remain visible; only {dark} dark pixels found"
    );
}
