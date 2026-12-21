use crate::settings::Settings;
use anyhow::{Context, Result, ensure};
use image::{AnimationDecoder, ImageBuffer, ImageDecoder, RgbaImage, codecs::gif::GifDecoder};
use std::{
    fs,
    io::{BufReader, Write},
    path::Path,
    sync::Arc,
};
// 内部统一为 BGRA；预览和 GDI 直接复用，导出调色时再取 RGB 分量。
#[derive(Clone)]
enum Storage {
    Memory(Arc<RgbaImage>),
    Disk(Arc<tempfile::TempPath>),
}

#[derive(Clone)]
pub struct Shot {
    data: Storage,
    pub w: u32,
    pub h: u32,
    pub ms: u64,
    pub alpha: bool,
}

pub type Film = Vec<Shot>;

pub fn dimensions(film: &[Shot]) -> (u32, u32) {
    film.iter()
        .fold((0, 0), |(w, h), s| (w.max(s.w), h.max(s.h)))
}

pub fn memory(film: &[Shot]) -> usize {
    film.iter()
        .map(|s| match s.data {
            Storage::Memory(_) => s.w as usize * s.h as usize * 4,
            _ => 0,
        })
        .sum()
}

pub fn swap_rb(image: &mut RgbaImage) {
    for p in image.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
}

impl Shot {
    pub fn new(image: Arc<RgbaImage>, ms: u64, disk: bool, alpha: bool) -> Result<Self> {
        let (w, h) = image.dimensions();
        ensure!(
            w > 0 && h > 0 && w <= 65535 && h <= 65535,
            "{}",
            crate::tr("尺寸超出 GIF 限制", "Dimensions exceed GIF limits")
        );
        let data = if disk {
            let mut f = tempfile::Builder::new().prefix("GifCamGPUI-").tempfile()?;
            f.write_all(image.as_raw())?;
            Storage::Disk(Arc::new(f.into_temp_path()))
        } else {
            Storage::Memory(image)
        };
        Ok(Self {
            data,
            w,
            h,
            ms,
            alpha,
        })
    }
    pub fn pixels(&self) -> Result<Arc<RgbaImage>> {
        match &self.data {
            Storage::Memory(img) => Ok(img.clone()),
            Storage::Disk(p) => Ok(Arc::new(
                ImageBuffer::from_raw(self.w, self.h, fs::read(&**p)?)
                    .context(crate::tr("帧缓存损坏", "Corrupt frame cache"))?,
            )),
        }
    }
    pub fn canvas(&self, size: (u32, u32)) -> Result<Arc<RgbaImage>> {
        let img = self.pixels()?;
        if img.dimensions() == size {
            return Ok(img);
        }
        let mut out = RgbaImage::from_pixel(size.0, size.1, image::Rgba([0, 0, 0, 255]));
        image::imageops::replace(&mut out, &*img, 0, 0);
        Ok(Arc::new(out))
    }
}

pub fn open(path: &Path, cfg: &Settings) -> Result<Film> {
    let decoder = GifDecoder::new(BufReader::new(fs::File::open(path)?))?;
    let (w, h) = decoder.dimensions();
    ensure!(
        w as u64 * h as u64 <= 100_000_000,
        "{}",
        crate::tr("GIF 画布过大", "GIF canvas too large")
    );
    ensure!(
        cfg.disk || decoder.total_bytes() <= cfg.limit_mb as u64 * 1048576,
        "{}",
        crate::tr("单帧超过内存限制", "One frame exceeds the memory limit")
    );
    let mut film = vec![];
    let mut bytes = 0;
    for frame in decoder.into_frames() {
        let frame = frame?;
        let (n, d) = frame.delay().numer_denom_ms();
        let mut img = frame.into_buffer();
        bytes += img.len();
        ensure!(
            cfg.disk || bytes <= cfg.limit_mb * 1048576,
            "{}",
            crate::tr(
                "超过内存限制，请切换到硬盘缓存",
                "Memory limit reached. Switch to disk storage."
            )
        );
        swap_rb(&mut img);
        let alpha = img.as_chunks::<4>().0.iter().any(|p| p[3] < 128);
        film.push(Shot::new(
            Arc::new(img),
            (n as u64 / d as u64).max(10),
            cfg.disk,
            alpha,
        )?);
    }
    ensure!(
        !film.is_empty(),
        "{}",
        crate::tr("GIF 没有可用帧", "GIF contains no frames")
    );
    Ok(film)
}
