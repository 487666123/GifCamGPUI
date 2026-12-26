mod aac;
mod gif;
mod video;
mod webp;

use crate::{
    frames::{Film, Shot, dimensions},
    settings::{DefaultFormat, Settings},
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

#[derive(Clone, Copy, PartialEq, Default)]
pub enum Output {
    #[default]
    Gif,
    Avi,
    Mp4,
    Webp,
}

impl From<DefaultFormat> for Output {
    fn from(format: DefaultFormat) -> Self {
        match format {
            DefaultFormat::Gif => Self::Gif,
            DefaultFormat::Webp => Self::Webp,
            DefaultFormat::Mp4 => Self::Mp4,
        }
    }
}

impl Output {
    pub fn name(self) -> &'static str {
        match self {
            Self::Gif => "GIF",
            Self::Webp => "WebP",
            Self::Avi => "AVI",
            Self::Mp4 => "MP4",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::Avi => "avi",
            Self::Mp4 => "mp4",
            Self::Webp => "webp",
            Self::Gif => "gif",
        }
    }
}

#[derive(Default)]
pub struct Stat {
    pub bytes: u64,
    pub colors: usize,
    pub transparent: f32,
    pub ms: u64,
}

#[derive(Default)]
pub struct Report {
    pub format: Output,
    pub encoder: Option<&'static str>,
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

// 预览、保存和剪贴板共用最终文件，最后一个使用者释放时自动清理。
pub struct EncodedFile {
    pub path: tempfile::TempPath,
    pub report: Arc<Report>,
}

impl EncodedFile {
    pub fn prepare(
        film: &Film,
        cfg: &Settings,
        progress: &Progress,
        cache: &FrameCache,
    ) -> Result<Self> {
        let out = Output::from(cfg.default_format);
        let tmp = tempfile::Builder::new()
            .prefix("GifCam-")
            .suffix(&format!(".{}", out.ext()))
            .tempfile()?;
        Self::encode(tmp, out, film, cfg, progress, cache)
    }

    fn encode(
        tmp: tempfile::NamedTempFile,
        out: Output,
        film: &Film,
        cfg: &Settings,
        progress: &Progress,
        cache: &FrameCache,
    ) -> Result<Self> {
        validate(film, progress)?;
        let file = tmp.as_file();
        let mut report = match out {
            Output::Gif => gif::write(file, film, cfg, progress, cache)?,
            Output::Webp => Report {
                format: out,
                stats: webp::write(file, film, cfg, progress)?,
                ..Default::default()
            },
            Output::Mp4 => video::mp4(file, film, cfg, progress)?,
            Output::Avi => {
                video::avi(file, film, cfg.capture_fps(), progress)?;
                Report {
                    format: out,
                    ..Default::default()
                }
            }
        };
        progress.check()?;
        report.bytes = file.metadata()?.len();
        ensure!(
            report.bytes > 0 && (out == Output::Avi || !report.stats.is_empty()),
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
        let mut dest = tempfile::Builder::new().prefix(".gifcam-").tempfile_in(
            path.parent()
                .context(crate::tr("无效路径", "Invalid path"))?,
        )?;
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
            crate::tr("导出缓存不完整", "Incomplete export cache")
        );
        dest.flush()?;
        progress.check()?;
        dest.persist(path)?;
        Ok(self.report.clone())
    }
}

pub fn export_once(
    path: &Path,
    out: Output,
    film: &Film,
    cfg: &Settings,
    progress: &Progress,
) -> Result<Arc<Report>> {
    let dir = path
        .parent()
        .context(crate::tr("无效路径", "Invalid path"))?;
    let draft = tempfile::Builder::new()
        .prefix(".gifcam-")
        .tempfile_in(dir)?;
    let file = EncodedFile::encode(draft, out, film, cfg, progress, &FrameCache::default())?;
    progress.check()?;
    file.path.persist(path)?;
    Ok(file.report)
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
