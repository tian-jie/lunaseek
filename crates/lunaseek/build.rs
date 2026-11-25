//! Windows：从应用 PNG 生成 `.ico` 并嵌入 `lunaseek.exe` 资源。

use std::env;
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let icon_png = manifest_dir
        .join("../lunaseek-platform/windows/assets/tray.png");
    println!("cargo:rerun-if-changed={}", icon_png.display());

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let icon_ico = out_dir.join("lunaseek.ico");
    if let Err(error) = write_ico_from_png(&icon_png, &icon_ico) {
        panic!("生成 Windows 应用图标失败：{error}");
    }

    let mut res = winres::WindowsResource::new();
    res.set_icon(icon_ico.to_string_lossy().as_ref());
    if let Err(error) = res.compile() {
        panic!("嵌入 Windows 应用图标失败：{error}");
    }
}

fn write_ico_from_png(png: &Path, ico: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let image = image::open(png)?;
    let mut dir = ico::IconDir::new(ico::ResourceType::Icon);
    for size in [16u32, 32, 48, 256] {
        let rgba = image
            .resize_exact(size, size, image::imageops::FilterType::Lanczos3)
            .to_rgba8();
        let icon_image =
            ico::IconImage::from_rgba_data(size, size, rgba.as_raw().to_vec());
        let entry = ico::IconDirEntry::encode(&icon_image)?;
        dir.add_entry(entry);
    }
    let file = File::create(ico)?;
    let mut writer = BufWriter::new(file);
    dir.write(&mut writer)?;
    Ok(())
}