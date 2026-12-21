use crate::frames::{Mode, Settings, Shot, dimensions};
use anyhow::{Context, Result, ensure};
use gif::{Encoder, Repeat};
use quantette::{
    color_map::{IndexedColorMap, NearestNeighborColorMap},
    deps::palette::Srgb,
    wu::{BinnerU8x3, WuU8x3},
};
use rayon::prelude::*;
use std::{
    fs::File,
    io::{BufWriter, Read, Seek, Write},
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
};

mod gif_frames;
use gif_frames::{Block, Indexed, Prepared, SharedPalette};

#[derive(Clone, Copy, PartialEq)]
pub enum Output {
    Gif,
    Profile,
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
            _ => "gif",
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
    pub frames: usize,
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

#[derive(Clone, Copy, PartialEq)]
struct Options {
    source: (u32, u32),
    size: (u32, u32),
    filter: Option<image::imageops::FilterType>,
    mode: Mode,
    colors: usize,
    alpha: bool,
}

impl Options {
    fn new(cfg: &Settings, source: (u32, u32), alpha: bool) -> Self {
        let colors = cfg.mode.color_limit(cfg.colors);
        Self {
            source,
            size: cfg.gif.size(source),
            filter: cfg.gif.resize_filter(),
            mode: if cfg.mode == Mode::Custom && colors == 256 {
                Mode::Quantize
            } else {
                cfg.mode
            },
            colors,
            alpha,
        }
    }
}

pub struct Cached {
    options: Options,
    image: Arc<Indexed>,
    lzw: Vec<u8>,
}

fn windows_palette(rgb: &[Srgb<u8>], limit: usize) -> Result<quantette::PaletteBuf<Srgb<u8>>> {
    use quantette::deps::palette::cast::AsComponents;
    use windows::Win32::{Graphics::Imaging::*, System::Com::*};
    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }
    // 使用系统 WIC 的优化调色板，COM 初始化与释放必须在同一工作线程。
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _com = Com;
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let w = rgb.len().min(4096) as u32;
        let h = rgb.len().div_ceil(w as usize) as u32;
        let mut bytes: Vec<u8> = rgb.as_components().to_vec();
        bytes.resize(w as usize * h as usize * 3, 0);
        let bitmap =
            factory.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat24bppRGB, w * 3, &bytes)?;
        let palette = factory.CreatePalette()?;
        palette.InitializeFromBitmap(&bitmap, limit as u32, false)?;
        let mut data = vec![0; palette.GetColorCount()? as usize];
        let mut count = 0;
        palette.GetColors(&mut data, &mut count)?;
        let colors = data
            .into_iter()
            .take(count as usize)
            .map(|v| Srgb::new((v >> 16) as u8, (v >> 8) as u8, v as u8))
            .collect::<Vec<_>>();
        quantette::PaletteBuf::new(colors)
            .map_err(|_| anyhow::anyhow!("{}", crate::tr("WIC 调色板无效", "Invalid WIC palette")))
    }
}

fn quantize(rgb: &[Srgb<u8>], opt: Options, trans: bool) -> Result<(Vec<u8>, Vec<u8>)> {
    let limit = opt.colors - trans as usize;
    if rgb.is_empty() {
        return Ok((vec![0, 0, 0], vec![]));
    }
    if matches!(opt.mode, Mode::Gray | Mode::Mono) {
        let n = if opt.mode == Mode::Mono { 2 } else { limit };
        let pal = (0..n)
            .flat_map(|i| [(i * 255 / (n - 1)) as u8; 3])
            .collect();
        let indices = rgb
            .iter()
            .map(|p| {
                let l = image::Pixel::to_luma(&image::Rgb([p.red, p.green, p.blue]))[0];
                ((l as usize * (n - 1) + 127) / 255) as u8
            })
            .collect();
        return Ok((pal, indices));
    }
    if opt.mode == Mode::Fixed {
        let pal = (0..limit)
            .flat_map(|i| {
                if i + 1 == limit {
                    [255, 255, 255]
                } else {
                    [
                        ((i >> 5) * 255 / 7) as u8,
                        ((i >> 2 & 7) * 255 / 7) as u8,
                        ((i & 3) * 85) as u8,
                    ]
                }
            })
            .collect();
        let indices = rgb
            .iter()
            .map(|p| {
                let i = (p.red & 224) | ((p.green >> 3) & 28) | (p.blue >> 6);
                // 透明帧保留一个索引，白色使用最后一个可用位置。
                i.min((limit - 1) as u8)
            })
            .collect();
        return Ok((pal, indices));
    }
    let k = (limit as u16).try_into()?;
    let (pal, indices) = if matches!(opt.mode, Mode::Nearest | Mode::Windows) {
        let palette = if opt.mode == Mode::Windows {
            windows_palette(rgb, limit)?
        } else {
            WuU8x3::run_slice(rgb, BinnerU8x3::rgb())?.palette(k)
        };
        let map = NearestNeighborColorMap::new(palette);
        let indices = map.map_to_indices(rgb);
        (map.into_palette(), indices)
    } else {
        let map = WuU8x3::run_slice(rgb, BinnerU8x3::rgb())?.color_map(k);
        let indices = map.map_to_indices(rgb);
        (map.into_palette(), indices)
    };
    Ok((
        pal.into_vec()
            .into_iter()
            .flat_map(|p| [p.red, p.green, p.blue])
            .collect(),
        indices,
    ))
}

fn index_frame(shot: &Shot, opt: Options) -> Result<Indexed> {
    let source = shot.canvas(opt.source)?;
    let (w, h) = opt.size;
    let resized;
    let img = if let Some(filter) = opt.filter
        && opt.source != opt.size
    {
        resized = image::imageops::resize(&*source, w, h, filter);
        &resized
    } else {
        &*source
    };
    // 在完整画面上调色，透明索引只用于源图像的透明像素。
    let pixels = img.as_chunks::<4>().0;
    let mut rgb = Vec::with_capacity(pixels.len());
    rgb.extend(
        pixels
            .iter()
            .filter(|p| p[3] >= 128)
            .map(|p| Srgb::new(p[2], p[1], p[0])),
    );
    let trans = rgb.len() != pixels.len();
    let (mut pal, indices) = quantize(&rgb, opt, trans)?;
    let buffer = if trans {
        pal.splice(..0, [0, 0, 0]);
        let mut colors = indices.into_iter();
        pixels
            .iter()
            .map(|p| {
                if p[3] >= 128 {
                    colors.next().unwrap() + 1
                } else {
                    0
                }
            })
            .collect()
    } else {
        indices
    };
    Ok(Indexed {
        pixels: buffer,
        palette: pal,
        visible: rgb.len(),
    })
}

fn tick(ms: u64, fps: u32) -> u64 {
    (ms * fps as u64).div_ceil(1000)
}

// 按导出时间轴跳过无需预编码的帧。
pub struct PreEncoder {
    elapsed: u64,
}

impl PreEncoder {
    pub fn new(film: &[Shot]) -> Self {
        let prefix = &film[..film.len().saturating_sub(1)];
        Self {
            elapsed: prefix.iter().map(|s| s.ms).sum(),
        }
    }

    pub fn warm(&mut self, film: &[Shot], cfg: &Settings) {
        static PENDING: AtomicUsize = AtomicUsize::new(0);
        let Some(shot) = film.last() else {
            return;
        };
        if cfg.disk {
            return;
        }
        let fps = cfg.gif.fps;
        let start = self.elapsed;
        self.elapsed += shot.ms;
        if fps > 0 && tick(start, fps) == tick(self.elapsed, fps) {
            return;
        }
        if shot.alpha || shot.cache.get().is_some() {
            return;
        }
        let options = Options::new(cfg, (shot.w, shot.h), false);
        let budget = if options.source == options.size {
            8
        } else {
            28
        };
        let max = (128 * 1024 * 1024 / (shot.w as usize * shot.h as usize * budget)).clamp(1, 6);
        if PENDING
            .try_update(Relaxed, Relaxed, |n| (n < max).then_some(n + 1))
            .is_err()
        {
            return;
        }
        // 限制后台预编码的内存和任务数量，队列满时优先抓帧。
        let shot = shot.clone();
        rayon::spawn_fifo(move || {
            if let Ok(image) = index_frame(&shot, options) {
                let mut lzw = gif_frames::lzw(&image.pixels);
                lzw.shrink_to_fit();
                let _ = shot.cache.set(Cached {
                    options,
                    image: Arc::new(image),
                    lzw,
                });
            }
            PENDING.fetch_sub(1, Relaxed);
        });
    }
}

// 以时间轴为准抽帧，静止段不展开成重复帧，末帧延时补齐原片总时长。
fn timeline(film: &[Shot], fps: u32) -> Vec<(usize, u64)> {
    if fps == 0 || film.iter().all(|s| s.ms >= 1000 / fps as u64) {
        return film.iter().enumerate().map(|(i, s)| (i, s.ms)).collect();
    }
    let mut selected = Vec::with_capacity(film.len());
    let (mut end, mut previous_tick, mut emitted) = (0, 0, 0);
    for (i, shot) in film.iter().enumerate() {
        end += shot.ms;
        let tick = tick(end, fps);
        if tick > previous_tick {
            let until = (tick * 1000 + fps as u64 / 2) / fps as u64;
            selected.push((i, until - emitted));
            emitted = until;
            previous_tick = tick;
        }
    }
    if selected.len() == film.len() {
        for ((_, ms), shot) in selected.iter_mut().zip(film) {
            *ms = shot.ms;
        }
    } else if let Some((_, ms)) = selected.last_mut() {
        *ms = ms.saturating_sub(emitted - end).max(1);
    }
    selected
}

fn gif(
    file: &File,
    film: &[Shot],
    cfg: &Settings,
    progress: &Progress,
    profile: bool,
) -> Result<Report> {
    let mut report = Report::default();
    let source = dimensions(film);
    let options = Options::new(cfg, source, film.iter().any(|s| s.alpha));
    let (w, h) = options.size;
    let plan = timeline(film, cfg.gif.fps);
    report.selected = plan.len();
    // 缩放的中间缓冲使用浮点通道，降低大画布的并行批量。
    let bytes_per_pixel = if source == (w, h) { 14 } else { 28 };
    let batch = (256 * 1024 * 1024 / (source.0 as usize * source.1 as usize * bytes_per_pixel))
        .clamp(1, rayon::current_num_threads() * 2);
    // 从整段时间轴均匀取样。样本复用于正式编码，额外索引图限制在一个批次内。
    let stride = plan.len().div_ceil(batch.min(16)).max(1);
    let mut samples = Vec::new();
    let global = if options.alpha || plan.len() < 2 {
        SharedPalette::default()
    } else {
        samples = plan
            .par_chunks(stride)
            .map(|chunk| {
                progress.check()?;
                Prepared::new(&film[chunk[0].0], options)
            })
            .collect::<Result<Vec<_>>>()?;
        SharedPalette::choose(&samples, options.colors)
    };
    let mut enc = Encoder::new(BufWriter::new(file), w as u16, h as u16, &global.bytes)?;
    enc.set_repeat(Repeat::Infinite)?;
    let (mut elapsed, mut written) = (0u64, 0u64);
    let mut write_block = |mut block: Block<'_>, end: u64| -> Result<()> {
        // 合帧后按累计时间换算为百分之一秒，超过 GIF 单帧延时上限时拆分。
        let target = ((end + 5) / 10).max(written + 1);
        while written < target {
            progress.check()?;
            block.frame.delay = (target - written).min(u16::MAX as u64) as u16;
            let before = if profile {
                enc.get_mut().stream_position()?
            } else {
                0
            };
            enc.write_lzw_pre_encoded_frame(&block.frame)?;
            report.frames += 1;
            written += block.frame.delay as u64;
            if profile {
                report.stats.push(Stat {
                    bytes: enc.get_mut().stream_position()? - before,
                    colors: block.colors,
                    transparent: block.transparent,
                    ms: block.frame.delay as u64 * 10,
                });
            }
        }
        Ok(())
    };
    let mut previous: Option<Arc<Indexed>> = None;
    let mut pending = None;
    for (n, chunk) in plan.chunks(batch).enumerate() {
        let images = chunk
            .par_iter()
            .enumerate()
            .map(|(j, &(i, _))| {
                progress.check()?;
                let pos = n * batch + j;
                if !samples.is_empty() && pos.is_multiple_of(stride) {
                    return Ok(samples[pos / stride].clone());
                }
                Prepared::new(&film[i], options)
            })
            .collect::<Result<Vec<_>>>()?;
        report.cached += images.iter().filter(|p| p.cached.is_some()).count();
        let blocks = images
            .par_iter()
            .enumerate()
            .map(|(j, image)| {
                progress.check()?;
                let prev = if j == 0 {
                    previous.as_deref()
                } else {
                    Some(images[j - 1].image.as_ref())
                };
                Ok(image.encode(prev, options, &global))
            })
            .collect::<Result<Vec<_>>>()?;
        previous = images.last().map(|p| p.image.clone());
        // 延迟写入最后一帧，让跨批次的相同画面也能合并。
        for (block, &(source_id, ms)) in blocks.into_iter().zip(chunk) {
            if let Some(block) = block
                && let Some(last) = pending.replace(block)
            {
                write_block(last, elapsed)?;
            }
            elapsed += ms;
            progress.done.store(source_id + 1, Relaxed);
        }
    }
    if let Some(last) = pending {
        write_block(last, elapsed)?;
    }
    progress.done.store(film.len(), Relaxed);
    enc.into_inner()?.flush()?;
    Ok(report)
}

fn video(path: &Path, ext: &str, film: &[Shot], cfg: &Settings, progress: &Progress) -> Result<()> {
    let (w, h) = dimensions(film);
    let fps = cfg.fps[cfg.rate];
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
        cmd.args(["-c:v", "libwebp_anim", "-loop", "0", "-quality", "85"]);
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
    let mut child = cmd
        .args(["-f", ext])
        .arg(path)
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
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
    result?;
    ensure!(
        status.success(),
        "{}: {status}",
        crate::tr("FFmpeg 导出失败", "FFmpeg export failed")
    );
    Ok(())
}

// 预览和保存共用最终文件，最后一个使用者释放时自动清理。
pub struct GifFile {
    pub path: tempfile::TempPath,
    pub report: Report,
}

impl GifFile {
    pub fn prepare(film: &[Shot], cfg: &Settings, progress: &Progress) -> Result<Self> {
        let (report, path) = render(&std::env::temp_dir(), Output::Gif, film, cfg, progress)?;
        Ok(Self { path, report })
    }

    pub fn save(&self, path: &Path, progress: &Progress) -> Result<Report> {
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
        Ok(Report {
            bytes,
            frames: self.report.frames,
            selected: self.report.selected,
            cached: self.report.cached,
            stats: vec![],
        })
    }
}

pub fn export(
    path: Option<&Path>,
    out: Output,
    film: &[Shot],
    cfg: &Settings,
    progress: Arc<Progress>,
) -> Result<Report> {
    if out == Output::Profile {
        return Ok(render(&std::env::temp_dir(), out, film, cfg, &progress)?.0);
    }
    let path = path.context("Missing export path")?;
    let dir = path
        .parent()
        .context(crate::tr("无效路径", "Invalid path"))?;
    let (report, draft) = render(dir, out, film, cfg, &progress)?;
    draft.persist(path)?;
    Ok(report)
}

fn render(
    dir: &Path,
    out: Output,
    film: &[Shot],
    cfg: &Settings,
    progress: &Progress,
) -> Result<(Report, tempfile::TempPath)> {
    progress.check()?;
    ensure!(
        !film.is_empty(),
        "{}",
        crate::tr("请先录制", "Record first")
    );
    let tmp = tempfile::Builder::new()
        .prefix(".gifcam-")
        .tempfile_in(dir)?;
    let (width, height) = dimensions(film);
    ensure!(
        width as u64 * height as u64 <= 100_000_000,
        "{}",
        crate::tr("导出画布过大", "Output canvas too large")
    );
    let (mut report, path_tmp) = if out.ext() == "gif" {
        let report = gif(tmp.as_file(), film, cfg, progress, out == Output::Profile)?;
        (report, tmp.into_temp_path())
    } else {
        // 在 FFmpeg 接管文件前释放 Windows 文件句柄。
        let path_tmp = tmp.into_temp_path();
        video(&path_tmp, out.ext(), film, cfg, progress)?;
        (Report::default(), path_tmp)
    };
    progress.check()?;
    let bytes = std::fs::metadata(&path_tmp)?.len();
    ensure!(bytes > 0, "{}", crate::tr("编码结果为空", "Empty output"));
    report.bytes = bytes;
    Ok((report, path_tmp))
}
