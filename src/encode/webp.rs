mod mux;

use super::{Progress, Stat, video::timeline};
use crate::{
    frames::{FrameReader, Shot, dimensions},
    settings::{Settings, scale_size},
    tr,
};
use anyhow::{Context, Result, ensure};
use image::imageops::{FilterType, resize};
use libwebp_sys as webp;
use std::{fs::File, ops::Range, ptr};

type Pixel = [u8; 4];

#[derive(Clone, Copy)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Rect {
    fn full(w: usize, h: usize) -> Self {
        Self { x: 0, y: 0, w, h }
    }

    fn rows(self, stride: usize) -> impl Iterator<Item = Range<usize>> {
        (self.y..self.y + self.h).map(move |y| {
            let start = y * stride + self.x;
            start..start + self.w
        })
    }
}

// 沿用 libwebp 动图编码器按质量计算的色差阈值。透明度始终精确比较。
fn different(a: &Pixel, b: &Pixel, tolerance: u16) -> bool {
    if a[3] != b[3] {
        return true;
    }
    if a == b || a[3] == 0 {
        return false;
    }
    tolerance == 0
        || (0..3).any(|i| u16::from(a[i].abs_diff(b[i])) * u16::from(a[3]) > tolerance * 255)
}

fn changed_rect(old: &[Pixel], new: &[Pixel], stride: usize, tolerance: u16) -> Option<Rect> {
    let differs = |(a, b): (&Pixel, &Pixel)| different(a, b, tolerance);
    let rows = old.chunks_exact(stride).zip(new.chunks_exact(stride));
    let changed = |(a, b): (&[Pixel], &[Pixel])| a != b && a.iter().zip(b).any(differs);
    let top = rows.clone().position(changed)?;
    let bottom = rows.len() - rows.clone().rev().position(changed)?;
    let (mut left, mut right) = (stride, 0);
    for (a, b) in rows.skip(top).take(bottom - top) {
        if a == b {
            continue;
        }
        let pairs = a.iter().zip(b);
        if let Some(x) = pairs.clone().take(left).position(differs) {
            left = x;
        }
        if let Some(x) = pairs.rev().take(stride - right).position(differs) {
            right = stride - x;
        }
        if left == 0 && right == stride {
            break;
        }
    }
    // ANMF 偏移以两个像素为单位，奇数起点向外扩展。
    let x = left & !1;
    let y = top & !1;
    Some(Rect {
        x,
        y,
        w: right - x,
        h: bottom - y,
    })
}

// 录屏常有相距很远的几个小变化。保留矩形内部未变的背景，避免反复压缩整片纹理。
fn prepare_pixels(
    pixels: &mut Vec<u32>,
    rect: Rect,
    stride: usize,
    old: &[Pixel],
    new: &[Pixel],
    tolerance: u16,
) -> bool {
    pixels.clear();
    pixels.reserve(rect.w * rect.h);
    for row in rect.rows(stride) {
        pixels.extend(new[row].iter().copied().map(u32::from_le_bytes));
    }
    if old.is_empty() {
        return false;
    }
    // 变为透明或半透明的像素必须覆盖旧值；未变化的半透明像素则挖空，避免重复叠加。
    if pixels.iter().any(|&p| p >> 24 != 255) {
        if rect.rows(stride).any(|row| {
            new[row.clone()]
                .iter()
                .zip(&old[row])
                .any(|(a, b)| a[3] != 255 && a != b)
        }) {
            return false;
        }
        for p in pixels.iter_mut() {
            if *p >> 24 != 255 {
                *p = 0;
            }
        }
    }
    if tolerance == 0 {
        for (row, out) in rect.rows(stride).zip(pixels.chunks_exact_mut(rect.w)) {
            for (p, &before) in out.iter_mut().zip(&old[row]) {
                if *p == u32::from_le_bytes(before) {
                    *p = 0;
                }
            }
        }
    } else {
        // 有损模式按完整的 8×8 块挖空，避免在细线和文字边缘生成碎片化的透明蒙版。
        for y in (0..rect.h / 8).map(|i| i * 8) {
            for x in (0..rect.w / 8).map(|i| i * 8) {
                let start = (rect.y + y) * stride + rect.x + x;
                if (0..8).all(|i| {
                    let pos = start + i * stride;
                    let (a, b) = (&old[pos..pos + 8], &new[pos..pos + 8]);
                    a == b || !a.iter().zip(b).any(|(a, b)| different(a, b, tolerance))
                }) {
                    for i in y..y + 8 {
                        let pos = i * rect.w + x;
                        pixels[pos..pos + 8].fill(0);
                    }
                }
            }
        }
    }
    true
}

// 仅保留尚未确定延时和清除方式的这一帧，缓冲区由 libwebp 管理。
struct Frame {
    rect: Rect,
    blend: bool,
    alpha: bool,
    ms: u64,
    data: webp::WebPMemoryWriter,
}

impl Drop for Frame {
    fn drop(&mut self) {
        unsafe { webp::WebPMemoryWriterClear(&mut self.data) }
    }
}

impl Frame {
    fn encode(
        rect: Rect,
        pixels: &mut [u32],
        blend: bool,
        ms: u64,
        mut config: webp::WebPConfig,
    ) -> Result<Self> {
        let failed = tr("WebP 编码失败", "WebP encoding failed");
        ensure!(pixels.len() == rect.w * rect.h, "{failed}");
        let mut picture = webp::WebPPicture::new().ok().context(failed)?;
        picture.width = rect.w as i32;
        picture.height = rect.h as i32;
        picture.use_argb = 1;
        picture.argb = pixels.as_mut_ptr();
        picture.argb_stride = picture.width;
        if blend && config.lossless == 0 {
            // 与 libwebp 的混合帧一致，关掉块边界滤波。
            config.autofilter = 0;
            config.filter_strength = 0;
        }
        let mut frame = Self {
            rect,
            blend,
            alpha: unsafe { webp::WebPPictureHasTransparency(&picture) != 0 },
            ms,
            data: webp::WebPMemoryWriter {
                mem: ptr::null_mut(),
                size: 0,
                max_size: 0,
                pad: [0],
            },
        };
        picture.writer = Some(webp::WebPMemoryWrite);
        picture.custom_ptr = ptr::from_mut(&mut frame.data).cast();
        // ARGB 借用对齐的工作区；同步编码结束后只释放库内部分配的 YUV 等临时内存。
        let ok = unsafe {
            let ok = webp::WebPEncode(&config, &mut picture);
            webp::WebPPictureFree(&mut picture);
            ok != 0
        };
        ensure!(ok && !frame.data.mem.is_null(), "{failed}");
        Ok(frame)
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.data.mem, self.data.size) }
    }
}

pub(super) fn write(
    file: &File,
    film: &[Shot],
    cfg: &Settings,
    progress: &Progress,
) -> Result<Vec<Stat>> {
    let source = dimensions(film);
    let (w, h) = scale_size(source, cfg.webp.scale);
    ensure!(
        w.max(h) <= crate::settings::WebpSettings::MAX_SIDE,
        "{}",
        tr(
            "WebP 宽高不能超过 16383 像素，请降低导出缩放。",
            "WebP dimensions cannot exceed 16383 pixels. Reduce the export scale."
        )
    );
    let mut config = webp::WebPConfig::new().ok().context(tr(
        "无法初始化 WebP 编码器",
        "Cannot initialize WebP encoder",
    ))?;
    config.lossless = cfg.webp.lossless.into();
    config.quality = cfg.webp.quality as f32;
    config.method = cfg.webp.compression as i32;
    config.thread_level = 1;
    let tolerance = if cfg.webp.lossless {
        0
    } else {
        (31. - 30. * (config.quality / 100.).sqrt()).round() as u16
    };
    let fps = cfg.capped_fps(cfg.webp.fps);
    let timestamp = |i: u64| (i * 1000 + u64::from(fps) / 2) / u64::from(fps);
    let canvas = Rect::full(w as usize, h as usize);
    let mut writer = mux::Writer::new(file);
    let mut reader = FrameReader::default();
    let mut previous = Vec::new();
    let mut pixels = Vec::new();
    let mut pending: Option<Frame> = None;
    timeline(film, fps, progress, |shot, frames| {
        let img = reader.canvas(shot, source)?;
        let scaled;
        let img = if source == (w, h) {
            &*img
        } else {
            scaled = resize(&*img, w, h, FilterType::Triangle);
            &scaled
        };
        let current = img.as_chunks::<4>().0;
        let ms = timestamp(frames.end) - timestamp(frames.start);
        let (rect, blend) = if let Some(mut last) = pending.take() {
            let Some(mut rect) = changed_rect(&previous, current, canvas.w, tolerance) else {
                last.ms += ms;
                pending = Some(last);
                return Ok(());
            };
            let mut blend =
                prepare_pixels(&mut pixels, rect, canvas.w, &previous, current, tolerance);
            let mut dispose = false;
            // 透明动画中，先清除上帧区域可能只需写入移动后的前景。长延时的
            // 续帧只有一个透明像素，无法替原帧清除整个区域。
            if shot.alpha && last.ms <= mux::MAX_MS {
                // 有损模式下未写出的近似色仍要沿用旧值，试算清除方案前先保存该区域。
                let mut saved = Vec::new();
                for row in last.rect.rows(canvas.w) {
                    if tolerance != 0 {
                        saved.extend_from_slice(&previous[row.clone()]);
                    }
                    previous[row].fill([0; 4]);
                }
                let cleared = changed_rect(&previous, current, canvas.w, tolerance)
                    .unwrap_or(Rect::full(1, 1));
                if cleared.w * cleared.h < rect.w * rect.h {
                    dispose = true;
                    rect = cleared;
                    blend =
                        prepare_pixels(&mut pixels, rect, canvas.w, &previous, current, tolerance);
                } else if tolerance != 0 {
                    for (row, old) in last
                        .rect
                        .rows(canvas.w)
                        .zip(saved.chunks_exact(last.rect.w))
                    {
                        previous[row].copy_from_slice(old);
                    }
                }
            }
            writer.push(&last, dispose, config, progress)?;
            (rect, blend)
        } else {
            prepare_pixels(&mut pixels, canvas, canvas.w, &[], current, tolerance);
            (canvas, false)
        };
        if previous.is_empty() || (shot.alpha && tolerance == 0) {
            // 无损透明动画可直接用当前画面重建参考图。
            previous.clear();
            previous.extend_from_slice(current);
        } else {
            // 只更新写出的区域。有损模式跳过的近似块保留原参考色，
            // 避免逐帧微小的渐变一直被忽略。
            for (row, out) in rect.rows(canvas.w).zip(pixels.chunks_exact(rect.w)) {
                if blend && tolerance != 0 && out.contains(&0) {
                    for (p, &argb) in previous[row].iter_mut().zip(out) {
                        if argb != 0 {
                            *p = argb.to_le_bytes();
                        }
                    }
                } else {
                    previous[row.clone()].copy_from_slice(&current[row]);
                }
            }
        }
        progress.check()?;
        pending = Some(Frame::encode(rect, &mut pixels, blend, ms, config)?);
        Ok(())
    })?;
    progress.check()?;
    let last = pending.context(tr("编码结果为空", "Empty output"))?;
    writer.finish(&last, canvas, config, progress)
}
