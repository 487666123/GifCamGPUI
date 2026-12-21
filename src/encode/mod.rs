mod gif;
mod video;

use crate::{
    frames::{Shot, dimensions},
    settings::Settings,
};
use anyhow::{Context, Result, ensure};
pub use gif::{FrameCache, PreEncoder};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
};

#[derive(Clone, Copy, PartialEq)]
pub enum Output {
    Gif,
    Avi,
    Mp4,
    Webp,
}

impl Output {
    pub fn ext(self) -> &'static str {
        match self {
            Self::Avi => "avi",
            Self::Mp4 => "mp4",
            Self::Webp => "webp",
            Self::Gif => "gif",
        }
    }
}

pub struct Stat {
    pub bytes: u64,
    pub colors: usize,
    pub transparent: f32,
    pub ms: u64,
}

#[derive(Default)]
pub struct Report {
    pub selected: usize,
    pub bytes: u64,
    pub cached: usize,
    pub stats: Vec<Stat>,
}

#[derive(Default)]
pub struct Progress {
    pub cancel: AtomicBool,
    pub done: AtomicUsize,
}

impl Progress {
    fn check(&self) -> Result<()> {
        ensure!(
            !self.cancel.load(Relaxed),
            "{}",
            crate::tr("已取消", "Canceled")
        );
        Ok(())
    }
}

// 预览和保存共用最终文件，最后一个使用者释放时自动清理。
pub struct GifFile {
    pub path: tempfile::TempPath,
    pub report: Arc<Report>,
}

impl GifFile {
    pub fn prepare(
        film: &[Shot],
        cfg: &Settings,
        progress: &Progress,
        cache: &FrameCache,
    ) -> Result<Self> {
        validate(film, progress)?;
        let tmp = tempfile::Builder::new().prefix(".gifcam-").tempfile()?;
        let mut report = gif::write(tmp.as_file(), film, cfg, progress, cache)?;
        progress.check()?;
        report.bytes = tmp.as_file().metadata()?.len();
        ensure!(
            !report.stats.is_empty() && report.bytes > 0,
            "{}",
            crate::tr("编码结果为空", "Empty output")
        );
        Ok(Self {
            path: tmp.into_temp_path(),
            report: Arc::new(report),
        })
    }

    pub fn save(&self, path: &Path, progress: &Progress) -> Result<Arc<Report>> {
        // 在目标目录写完再替换，取消和写入失败都不会破坏已有文件。
        let mut dest = tempfile::Builder::new()
            .prefix(".gifcam-")
            .tempfile_in(path.parent().context("GIF")?)?;
        let mut source = File::open(&self.path)?;
        let mut buf = vec![0; 1024 * 1024];
        let mut bytes = 0;
        loop {
            progress.check()?;
            let n = source.read(&mut buf)?;
            if n == 0 {
                break;
            }
            dest.write_all(&buf[..n])?;
            bytes += n as u64;
        }
        ensure!(
            bytes == self.report.bytes,
            "{}",
            crate::tr("GIF 缓存不完整", "Incomplete GIF cache")
        );
        dest.flush()?;
        progress.check()?;
        dest.persist(path)?;
        Ok(self.report.clone())
    }
}

pub fn export_video(
    path: &Path,
    out: Output,
    film: &[Shot],
    cfg: &Settings,
    progress: &Progress,
) -> Result<Arc<Report>> {
    validate(film, progress)?;
    let dir = path
        .parent()
        .context(crate::tr("无效路径", "Invalid path"))?;
    // 在 FFmpeg 接管文件前释放 Windows 文件句柄。
    let draft = tempfile::Builder::new()
        .prefix(".gifcam-")
        .tempfile_in(dir)?
        .into_temp_path();
    video::write(&draft, out.ext(), film, cfg, progress)?;
    progress.check()?;
    let bytes = std::fs::metadata(&draft)?.len();
    ensure!(bytes > 0, "{}", crate::tr("编码结果为空", "Empty output"));
    draft.persist(path)?;
    Ok(Arc::new(Report {
        bytes,
        ..Default::default()
    }))
}

fn validate(film: &[Shot], progress: &Progress) -> Result<()> {
    progress.check()?;
    ensure!(
        !film.is_empty(),
        "{}",
        crate::tr("请先录制", "Record first")
    );
    let (width, height) = dimensions(film);
    ensure!(
        width as u64 * height as u64 <= 100_000_000,
        "{}",
        crate::tr("导出画布过大", "Output canvas too large")
    );
    Ok(())
}
