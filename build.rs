use ico::{IconDir, IconDirEntry, IconImage, ResourceType};
use resvg::{tiny_skia, usvg};
use std::{fs, io::Cursor, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=assets/app.svg");
    println!("cargo:rerun-if-changed=docs/codec-licenses.txt");
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let tree = usvg::Tree::from_data(include_bytes!("assets/app.svg"), &usvg::Options::default())?;
    let mut icons = IconDir::new(ResourceType::Icon);
    // 同一份矢量图生成标题栏和 Windows 各缩放倍率所需的图标。
    for n in [16, 20, 24, 32, 40, 48, 64, 96, 128, 256] {
        let mut pixmap = tiny_skia::Pixmap::new(n, n).unwrap();
        let scale = n as f32 / 64.;
        resvg::render(
            &tree,
            tiny_skia::Transform::from_scale(scale, scale),
            &mut pixmap.as_mut(),
        );
        let png = pixmap.encode_png()?;
        if n == 64 {
            fs::write(out.join("app.png"), &png)?;
        }
        icons.add_entry(IconDirEntry::encode(&IconImage::read_png(Cursor::new(
            png,
        ))?)?);
    }
    let file = out.join("app.ico");
    icons.write(fs::File::create(&file)?)?;
    winresource::WindowsResource::new()
        .append_rc_content(r#"101 RCDATA "docs/codec-licenses.txt""#)
        .set_icon_with_id(&file.to_string_lossy(), "1")
        .set("FileDescription", "GifCam GPUI")
        .set("ProductName", "GifCam GPUI")
        .compile()?;
    Ok(())
}
