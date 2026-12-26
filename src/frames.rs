mod cache;
pub use cache::{FrameReader, FrameWriter};

use crate::settings::Settings;
use anyhow::{Result, ensure};
use image::{AnimationDecoder, ImageDecoder, RgbaImage, codecs::gif::GifDecoder};
use std::{fs, io::BufReader, path::Path, sync::Arc};
// 内部统一为 BGRA；预览和 GDI 直接复用，导出调色时再取 RGB 分量。
#[derive(Clone)]
pub struct Shot {
    packet: Arc<cache::Packet>,
    pub w: u32,
    pub h: u32,
    pub ms: u64,
    pub alpha: bool,
}

#[derive(Clone, Default)]
pub struct Film {
    pub shots: Vec<Shot>,
    pub audio: Vec<crate::audio::Clip>,
    pub cache_bytes: u64,
    // 单独导入 GIF 时为否，实际录入画面后才显示侧栏的继续按钮。
    pub has_recording: bool,
}

impl std::ops::Deref for Film {
    type Target = [Shot];
    fn deref(&self) -> &[Shot] {
        &self.shots
    }
}

impl Film {
    pub fn push(&mut self, shot: Shot) -> u64 {
        let bytes = shot.cache_bytes();
        self.cache_bytes += bytes;
        self.shots.push(shot);
        bytes
    }

    pub fn duration_ms(&self) -> u64 {
        self.iter().map(|s| s.ms).sum()
    }
}

pub fn dimensions(film: &[Shot]) -> (u32, u32) {
    film.iter()
        .fold((0, 0), |(w, h), s| (w.max(s.w), h.max(s.h)))
}

pub(crate) fn valid_canvas(w: u32, h: u32) -> bool {
    (1..=65535).contains(&w)
        && (1..=65535).contains(&h)
        && u64::from(w) * u64::from(h) <= 100_000_000
}

// 导出时各帧共用最大宽度和最大高度，两者可能来自不同录制段。
pub(crate) fn capture_canvas(
    cfg: &Settings,
    (w, h): (u32, u32),
    width: i32,
    height: i32,
) -> Result<(u32, u32)> {
    ensure!(
        width > 0 && height > 0,
        "{}",
        crate::tr("请扩大录制区域", "Enlarge the capture area")
    );
    let canvas = (w.max(width as u32), h.max(height as u32));
    // 首段允许先录制再调整缩放。续录或窗口变大时，保护原本可按默认格式保存的内容。
    if w > 0 && canvas != (w, h) && cfg.fits_output((w, h)) && !cfg.fits_output(canvas) {
        anyhow::bail!(
            "{} × {}: {}",
            canvas.0,
            canvas.1,
            crate::tr(
                "合并后的画布超过当前导出尺寸限制，已保留原片。请降低导出缩放后续录。",
                "The combined canvas exceeds the current export dimensions. Existing frames were kept. Reduce export scale before resuming."
            )
        );
    }
    ensure!(
        valid_canvas(canvas.0, canvas.1),
        "{} × {}: {}",
        canvas.0,
        canvas.1,
        crate::tr(
            "合并画布过大，已停止录制。已有内容仍可保存，请缩小录制区域后继续。",
            "Combined canvas too large. Recording stopped. Save the existing frames or continue with a smaller area."
        )
    );
    Ok(canvas)
}

pub fn memory(film: &[Shot]) -> usize {
    film.iter().map(Shot::memory).sum()
}

pub fn swap_rb(image: &mut RgbaImage) {
    for p in image.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
}

pub fn open(path: &Path, cfg: &Settings) -> Result<Film> {
    let decoder = GifDecoder::new(BufReader::new(fs::File::open(path)?))?;
    let (w, h) = decoder.dimensions();
    ensure!(
        valid_canvas(w, h),
        "{}",
        crate::tr("GIF 画布过大", "GIF canvas too large")
    );
    ensure!(
        cfg.disk || decoder.total_bytes() <= cfg.limit_mb as u64 * 1048576,
        "{}",
        crate::tr("单帧超过内存限制", "One frame exceeds the memory limit")
    );
    let mut writer = FrameWriter::new(cfg.disk, None)?;
    let mut film = Film::default();
    let mut bytes = 0;
    for frame in decoder.into_frames() {
        let frame = frame?;
        let (n, d) = frame.delay().numer_denom_ms();
        let mut img = frame.into_buffer();
        swap_rb(&mut img);
        let alpha = img.as_chunks::<4>().0.iter().any(|p| p[3] < 128);
        let ms = (n as u64 / d as u64).max(10);
        let Some(shot) = writer.store(img.dimensions(), &img, ms, alpha)? else {
            if let Some(last) = film.shots.last_mut() {
                last.ms += ms;
            }
            continue;
        };
        bytes += shot.memory();
        ensure!(
            cfg.disk || bytes <= cfg.limit_mb * 1048576,
            "{}",
            crate::tr(
                "超过内存限制，请切换到硬盘缓存",
                "Memory limit reached. Switch to disk storage."
            )
        );
        film.push(shot);
    }
    ensure!(
        !film.is_empty(),
        "{}",
        crate::tr("GIF 没有可用帧", "GIF contains no frames")
    );
    Ok(film)
}
