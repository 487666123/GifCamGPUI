use super::{Progress, Stat, video::timeline};
use crate::{
    frames::{FrameReader, Shot, dimensions},
    settings::{Settings, scale_size},
    tr,
};
use anyhow::{Context, Result, ensure};
use image::imageops::{FilterType, resize};
use libwebp_sys as webp;
use std::{
    fs::File,
    io::{Cursor, Read, Seek, SeekFrom, Write},
    ptr,
};

// 编码器和输出缓冲区由 libwebp 分配，取消或写入出错时也要释放。
struct Animation {
    encoder: *mut webp::WebPAnimEncoder,
    picture: webp::WebPPicture,
    data: webp::WebPData,
}

impl Drop for Animation {
    fn drop(&mut self) {
        unsafe {
            webp::WebPAnimEncoderDelete(self.encoder);
            webp::WebPPictureFree(&mut self.picture);
            webp::WebPDataClear(&mut self.data);
        }
    }
}

pub(super) fn write(
    mut file: &File,
    film: &[Shot],
    cfg: &Settings,
    progress: &Progress,
) -> Result<Vec<Stat>> {
    let source = dimensions(film);
    let (w, h) = scale_size(source, cfg.webp.scale);
    ensure!(
        w <= 16383 && h <= 16383,
        "{}",
        tr(
            "WebP 宽高不能超过 16383 像素，请降低导出缩放。",
            "WebP dimensions cannot exceed 16383 pixels. Reduce the export scale."
        )
    );
    let init = tr("无法初始化 WebP 编码器", "Cannot initialize WebP encoder");
    let failed = tr("WebP 编码失败", "WebP encoding failed");
    let mut config = webp::WebPConfig::new().ok().context(init)?;
    config.lossless = cfg.webp.lossless.into();
    config.quality = cfg.webp.quality as f32;
    config.method = cfg.webp.compression as i32;
    // 让 libwebp 在单帧内部并行处理，帧间差分和时间戳仍按顺序提交。
    config.thread_level = 1;
    let mut picture = webp::WebPPicture::new().ok().context(init)?;
    picture.width = w as i32;
    picture.height = h as i32;
    picture.use_argb = 1;
    // 默认动图选项为无限循环。每个画面只提交一次，用时间戳表示持续时长。
    let encoder = unsafe {
        webp::WebPAnimEncoderNewInternal(
            picture.width,
            picture.height,
            ptr::null(),
            webp::WebPGetMuxABIVersion(),
        )
    };
    ensure!(!encoder.is_null(), "{init}");
    let mut anim = Animation {
        encoder,
        picture,
        data: webp::WebPData::default(),
    };
    // Windows 小端内存中的 ARGB 与录制的 BGRA 一致。整个动图复用同一块输入缓冲区。
    ensure!(
        unsafe { webp::WebPPictureAlloc(&mut anim.picture) } != 0,
        "{init}"
    );
    ensure!(
        !anim.picture.argb.is_null() && anim.picture.argb_stride == w as i32,
        "{init}"
    );
    let frame_bytes = w as usize * h as usize * 4;
    let fps = cfg.capped_fps(cfg.webp.fps);
    let timestamp = |i: u64| i32::try_from((i * 1000 + u64::from(fps) / 2) / u64::from(fps));
    let mut reader = FrameReader::default();
    let count = timeline(film, fps, progress, |shot, frames| {
        let img = reader.canvas(shot, source)?;
        let scaled;
        let pixels = if source == (w, h) {
            img.as_raw()
        } else {
            scaled = resize(&*img, w, h, FilterType::Triangle);
            scaled.as_raw()
        };
        // WebPPictureImportBGRA 会在每帧释放并重新分配整张位图。
        ensure!(pixels.len() >= frame_bytes, "{failed}");
        unsafe {
            ptr::copy_nonoverlapping(pixels.as_ptr(), anim.picture.argb.cast::<u8>(), frame_bytes);
        }
        // WebP 单帧时长只有 24 位，超长静止画面分段提交。
        for i in frames.step_by(fps as usize * 14_400) {
            progress.check()?;
            let ms = timestamp(i)?;
            ensure!(
                unsafe { webp::WebPAnimEncoderAdd(anim.encoder, &mut anim.picture, ms, &config) }
                    != 0,
                "{failed}"
            );
        }
        Ok(())
    })?;
    progress.check()?;
    let end = timestamp(count)?;
    // 空帧给出最后一帧的结束时间，输出数据在 anim 释放前始终有效。
    let bytes = unsafe {
        ensure!(
            webp::WebPAnimEncoderAdd(anim.encoder, ptr::null_mut(), end, ptr::null()) != 0,
            "{failed}"
        );
        ensure!(
            webp::WebPAnimEncoderAssemble(anim.encoder, &mut anim.data) != 0
                && !anim.data.bytes.is_null(),
            "{failed}"
        );
        std::slice::from_raw_parts(anim.data.bytes, anim.data.size)
    };
    progress.check()?;
    file.write_all(bytes)?;
    stats(bytes, progress)
}

// libwebp 可能合并相同帧。直接读取成品中的块头和时长，跳过压缩图像数据。
fn stats(data: &[u8], progress: &Progress) -> Result<Vec<Stat>> {
    let mut file = Cursor::new(data);
    let mut header = [0; 12];
    file.read_exact(&mut header)?;
    let invalid = crate::tr("WebP 文件不完整", "Incomplete WebP file");
    ensure!(
        &header[..4] == b"RIFF" && &header[8..] == b"WEBP",
        "{invalid}"
    );
    let end = 8 + u64::from(u32::from_le_bytes(header[4..8].try_into()?));
    ensure!(end <= data.len() as u64, "{invalid}");
    let mut frames = Vec::new();
    let mut pos = 12;
    while pos < end {
        progress.check()?;
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk)?;
        let len = u64::from(u32::from_le_bytes(chunk[4..].try_into()?));
        let bytes = 8 + len + len % 2;
        pos += bytes;
        ensure!(pos <= end, "{invalid}");
        match &chunk[..4] {
            b"ANMF" => {
                ensure!(len >= 16, "{invalid}");
                let mut frame = [0; 16];
                file.read_exact(&mut frame)?;
                let ms = u32::from_le_bytes([frame[12], frame[13], frame[14], 0]);
                frames.push(Stat {
                    bytes,
                    ms: ms.into(),
                    ..Default::default()
                });
            }
            // 静止画面可被编码成无动画头的单帧 WebP。
            b"VP8 " | b"VP8L" => frames.push(Stat {
                bytes,
                ..Default::default()
            }),
            _ => {}
        }
        file.seek(SeekFrom::Start(pos))?;
    }
    Ok(frames)
}
