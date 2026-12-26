use ico::{IconDir, IconDirEntry, IconImage, ResourceType};
use resvg::{tiny_skia, usvg};
use std::{fs, io::Cursor, path::PathBuf};

// 构建时生成短促的上行双音，起音和尾音做淡化，避免点击声。
fn copy_chime() -> Vec<u8> {
    const RATE: u32 = 24_000;
    const SAMPLES: u32 = RATE * 220 / 1000;
    let mut wav = Vec::with_capacity(44 + SAMPLES as usize * 2);
    wav.extend(b"RIFF");
    wav.extend((36 + SAMPLES * 2).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend(RATE.to_le_bytes());
    wav.extend((RATE * 2).to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend((SAMPLES * 2).to_le_bytes());
    let tone = |t: f32, hz: f32| {
        // 短暂保持峰值再衰减，让单次提示也清晰可听。
        let envelope = (t / 0.004).clamp(0., 1.) * ((0.15 - t) / 0.128).clamp(0., 1.).powi(2);
        envelope * (std::f32::consts::TAU * hz * t).sin()
    };
    for i in 0..SAMPLES {
        let t = i as f32 / RATE as f32;
        let sample = 21000. * tone(t, 784.) + 17700. * tone(t - 0.07, 1046.5);
        wav.extend((sample as i16).to_le_bytes());
    }
    wav
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=assets/app.svg");
    println!("cargo:rerun-if-changed=docs/codec-licenses.txt");
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("copied.wav"), copy_chime())?;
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
