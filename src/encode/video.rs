use super::Progress;
use crate::{
    frames::{Shot, dimensions},
    settings::{Settings, scale_size},
};
use anyhow::{Context, Result, ensure};
use std::{
    io::{Read, Write},
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    sync::atomic::Ordering::Relaxed,
};

pub(super) fn write(
    path: &Path,
    ext: &str,
    film: &[Shot],
    cfg: &Settings,
    progress: &Progress,
) -> Result<()> {
    let (w, h) = dimensions(film);
    let fps = if ext == "webp" {
        cfg.webp_fps()
    } else {
        cfg.fps[cfg.rate]
    };
    let mut cmd = Command::new("ffmpeg.exe");
    cmd.creation_flags(0x08000000).args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "bgra",
        "-s",
        &format!("{w}x{h}"),
        "-framerate",
        &fps.to_string(),
        "-i",
        "pipe:0",
        "-an",
    ]);
    if ext == "webp" {
        let webp = &cfg.webp;
        let (width, height) = scale_size((w, h), webp.scale);
        ensure!(
            width <= 16383 && height <= 16383,
            "{}",
            crate::tr(
                "WebP 宽高不能超过 16383 像素，请降低导出缩放。",
                "WebP dimensions cannot exceed 16383 pixels. Reduce the export scale."
            )
        );
        if (width, height) != (w, h) {
            cmd.args(["-vf", &format!("scale={width}:{height}:flags=bilinear")]);
        }
        cmd.args([
            "-c:v",
            "libwebp_anim",
            "-loop",
            "0",
            "-pix_fmt",
            "bgra",
            "-lossless",
            if webp.lossless { "1" } else { "0" },
            "-quality",
            &webp.quality.to_string(),
            "-compression_level",
            &webp.compression.to_string(),
        ]);
    } else if ext == "mp4" {
        cmd.args([
            "-vf",
            "pad=ceil(iw/2)*2:ceil(ih/2)*2",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
        ]);
    } else {
        cmd.args(["-c:v", "rawvideo", "-pix_fmt", "bgr24"]);
    }
    // 错误输出写入自动清理的临时文件，避免管道积满后阻塞视频输入。
    let mut errors = tempfile::tempfile()?;
    let mut child = cmd
        .args(["-f", ext])
        .arg(path)
        .stdin(Stdio::piped())
        .stderr(Stdio::from(errors.try_clone()?))
        .spawn()
        .context(crate::tr(
            "启动 FFmpeg 失败，请检查 PATH",
            "Cannot start FFmpeg. Check PATH.",
        ))?;
    let result = (|| -> Result<()> {
        let mut input = child
            .stdin
            .take()
            .context(crate::tr("FFmpeg 输入不可用", "FFmpeg input unavailable"))?;
        let (mut elapsed, mut written) = (0, 0);
        for shot in film {
            progress.check()?;
            let img = shot.canvas((w, h))?;
            elapsed += shot.ms;
            let target = ((elapsed * fps as u64 + 500) / 1000).max(1);
            while written < target {
                progress.check()?;
                input.write_all(img.as_raw())?;
                written += 1;
            }
            progress.done.fetch_add(1, Relaxed);
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    if !status.success() {
        use std::io::Seek;
        errors.rewind()?;
        let mut message = Vec::new();
        errors.take(4096).read_to_end(&mut message)?;
        if !message.is_empty() {
            anyhow::bail!(
                "{}: {status}\n{}",
                crate::tr("FFmpeg 导出失败", "FFmpeg export failed"),
                String::from_utf8_lossy(&message).trim()
            );
        }
    }
    result?;
    ensure!(
        status.success(),
        "{}: {status}",
        crate::tr("FFmpeg 导出失败", "FFmpeg export failed")
    );
    Ok(())
}
