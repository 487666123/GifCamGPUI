use super::{Progress, Report, Stat};
use crate::{
    frames::{FrameReader, Shot, dimensions},
    settings::{DefaultFormat, Mode, Settings},
};
use ::gif::{Encoder, Repeat};
use anyhow::{Result, ensure};
use quantette::{
    color_map::{IndexedColorMap, NearestNeighborColorMap},
    deps::palette::Srgb,
    wu::{BinnerU8x3, WuU8x3},
};
use rayon::prelude::*;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufWriter, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
};

#[path = "gif_frames.rs"]
mod gif_frames;
use gif_frames::{Block, Indexed, Prepared, SharedPalette};

#[derive(Clone, Copy, PartialEq)]
struct Options {
    source: (u32, u32),
    scaled: (u32, u32),
    size: (u32, u32),
    filter: Option<image::imageops::FilterType>,
    mode: Mode,
    colors: usize,
    alpha: bool,
}

impl Options {
    fn new(cfg: &Settings, source: (u32, u32), alpha: bool) -> Result<Self> {
        let (w, h) = cfg.gif.size(source);
        ensure!(
            crate::frames::valid_canvas(w, h),
            "{} ({w} × {h})",
            crate::tr(
                "GIF 画布过大，请降低缩放或放大比例",
                "GIF canvas too large. Reduce the scale or upscale percentage."
            )
        );
        Ok(Self {
            source,
            scaled: cfg.gif.scaled_size(source),
            size: (w, h),
            filter: cfg.gif.resize_filter(),
            mode: cfg.gif.mode,
            colors: cfg.gif.color_limit(),
            alpha,
        })
    }

    fn working_bytes(self, base: usize) -> usize {
        // 缩小需要浮点缓冲；放大后还要为索引、变化区域和压缩数据留出空间。
        let source = self.source.0 as usize * self.source.1 as usize;
        let output = self.size.0 as usize * self.size.1 as usize;
        // 并行工作区还需容纳无损解码后的画面和变化块。
        let per_pixel = if self.source == self.scaled {
            base + 6
        } else {
            34
        };
        (source * per_pixel).max(output * base)
    }
}

struct Cached {
    options: Options,
    image: Arc<Indexed>,
    lzw: Vec<u8>,
}

impl Cached {
    fn bytes(&self) -> usize {
        self.image.pixels.capacity() + self.image.palette.capacity() + self.lzw.capacity()
    }
}

// 只在同一段连续录制内按帧号复用。新建、导入和切换参数时更换整份缓存。
#[derive(Default, Clone)]
pub struct FrameCache(Arc<Mutex<CacheData>>);

#[derive(Default)]
struct CacheData {
    frames: BTreeMap<usize, Arc<Cached>>,
    used: usize,
    budget: usize,
}

impl FrameCache {
    pub fn resize(&self, cfg: &Settings, original: usize) {
        let limit = cfg.limit_mb * 1024 * 1024;
        let mut data = self.0.lock().unwrap();
        data.budget = if cfg.disk {
            0
        } else {
            (limit / 4)
                .min(256 * 1024 * 1024)
                .min(limit.saturating_sub(original))
        };
        while data.used > data.budget {
            let Some((_, old)) = data.frames.pop_first() else {
                break;
            };
            data.used -= old.bytes();
        }
    }

    fn accepts(&self, index: usize, bytes: usize) -> bool {
        let data = self.0.lock().unwrap();
        data.used + bytes <= data.budget && !data.frames.contains_key(&index)
    }

    fn insert(&self, index: usize, frame: Cached) {
        let mut data = self.0.lock().unwrap();
        let bytes = frame.bytes();
        // 任务执行期间预算可能收紧，写入时再核对一次。
        if data.used + bytes <= data.budget && !data.frames.contains_key(&index) {
            data.used += bytes;
            data.frames.insert(index, Arc::new(frame));
        }
    }

    fn snapshot(&self, options: Options) -> BTreeMap<usize, Arc<Cached>> {
        let mut data = self.0.lock().unwrap();
        data.frames.retain(|_, c| c.options == options);
        data.used = data.frames.values().map(|c| c.bytes()).sum();
        data.frames.clone()
    }
}

fn windows_palette(rgb: &[Srgb<u8>], limit: usize) -> Result<quantette::PaletteBuf<Srgb<u8>>> {
    use quantette::deps::palette::cast::AsComponents;
    use windows::Win32::{Graphics::Imaging::*, System::Com::*};
    let _com = crate::native::Com::init()?;
    unsafe {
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
    // 双色图含透明像素时只剩一个可见颜色，避免灰度除零和 WIC 单色调色失败。
    if limit == 1 && opt.mode != Mode::Mono {
        let mut sum = [0u64; 3];
        for p in rgb {
            sum[0] += u64::from(p.red);
            sum[1] += u64::from(p.green);
            sum[2] += u64::from(p.blue);
        }
        let mut color = sum.map(|v| (v / rgb.len() as u64) as u8);
        if opt.mode == Mode::Gray {
            color = [image::Pixel::to_luma(&image::Rgb(color))[0]; 3];
        }
        return Ok((color.to_vec(), vec![0; rgb.len()]));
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

fn index_frame(reader: &mut FrameReader, shot: &Shot, opt: Options) -> Result<Indexed> {
    let source = reader.canvas(shot, opt.source)?;
    let (w, h) = opt.scaled;
    let resized;
    let img = if let Some(filter) = opt.filter
        && opt.source != opt.scaled
    {
        resized = image::imageops::resize(&*source, w, h, filter);
        &resized
    } else {
        &*source
    };
    // 在完整画面上调色，透明索引只用于源图像的透明像素。
    let pixels = img.as_chunks::<4>().0;
    // 屏幕录制帧已知完全不透明，直接转换通道，避免逐像素筛选。
    let color = |p: &[u8; 4]| Srgb::new(p[2], p[1], p[0]);
    let rgb: Vec<_> = if shot.alpha {
        pixels.iter().filter(|p| p[3] >= 128).map(color).collect()
    } else {
        pixels.iter().map(color).collect()
    };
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
    let mut image = Indexed {
        pixels: buffer,
        palette: pal,
        visible: rgb.len(),
    };
    if opt.scaled != opt.size {
        image.upscale(opt.scaled, opt.size);
    }
    Ok(image)
}

fn tick(ms: u64, fps: u32) -> u64 {
    // 累计时间直接折算采样数，兼容 60 FPS 下交替出现的 16、17 毫秒。
    ((ms * u64::from(fps) + 500) / 1000).max(u64::from(ms != 0))
}

// 按导出时间轴跳过无需预编码的帧。
pub struct PreEncoder {
    elapsed: u64,
    cache: FrameCache,
}

impl PreEncoder {
    pub fn new(film: &[Shot], cache: FrameCache) -> Self {
        let prefix = &film[..film.len().saturating_sub(1)];
        Self {
            elapsed: prefix.iter().map(|s| s.ms).sum(),
            cache,
        }
    }

    pub fn warm(&mut self, film: &[Shot], cfg: &Settings) {
        static PENDING: AtomicUsize = AtomicUsize::new(0);
        let Some(shot) = film.last() else {
            return;
        };
        if cfg.disk || cfg.default_format != DefaultFormat::Gif {
            return;
        }
        let fps = cfg.gif.effective_fps();
        let start = self.elapsed;
        self.elapsed += shot.ms;
        if tick(start, fps) == tick(self.elapsed, fps) {
            return;
        }
        let index = film.len() - 1;
        let Ok(options) = Options::new(cfg, (shot.w, shot.h), false) else {
            // 预编码只跳过超限画面，正式生成时再提示用户调整比例。
            return;
        };
        if shot.alpha
            || !self
                .cache
                .accepts(index, options.size.0 as usize * options.size.1 as usize)
        {
            return;
        }
        let max = (128 * 1024 * 1024 / options.working_bytes(8)).clamp(1, 6);
        if PENDING
            .try_update(Relaxed, Relaxed, |n| (n < max).then_some(n + 1))
            .is_err()
        {
            return;
        }
        // 限制后台预编码的内存和任务数量，队列满时优先抓帧。
        let shot = shot.clone();
        let cache = self.cache.clone();
        rayon::spawn_fifo(move || {
            if let Ok(image) = index_frame(&mut FrameReader::default(), &shot, options) {
                let mut lzw = gif_frames::lzw(&image.pixels);
                lzw.shrink_to_fit();
                cache.insert(
                    index,
                    Cached {
                        options,
                        image: Arc::new(image),
                        lzw,
                    },
                );
            }
            PENDING.fetch_sub(1, Relaxed);
        });
    }
}

// 记录每幅画面在 GIF 时间轴上的结束位置（百分之一秒），静止段只占一项。
fn timeline(film: &[Shot], fps: u32) -> Vec<(usize, u64)> {
    let total = ((film.iter().map(|s| s.ms).sum::<u64>() + 5) / 10).max(1);
    // 以最终可表示的时长向下取整帧数，短于一个采样周期时仍需保留首帧。
    let rate = u64::from(fps);
    let limit = (total * rate / 100).max(1);
    // 只有原间隔均达到完整采样周期才保留原始节奏，不能将周期截断到整毫秒。
    if film.len() as u64 <= limit && film.iter().all(|s| s.ms * rate >= 1000) {
        let mut elapsed = 0;
        return film
            .iter()
            .enumerate()
            .map(|(i, shot)| {
                elapsed += shot.ms;
                (i, (elapsed + 5) / 10)
            })
            .collect();
    }
    let mut selected = Vec::with_capacity(film.len());
    let (mut end, mut previous_tick) = (0, 0);
    for (i, shot) in film.iter().enumerate() {
        end += shot.ms;
        let tick = tick(end, fps);
        if tick > previous_tick {
            let until = ((tick * 100 + rate / 2) / rate).min(total);
            selected.push((i, until));
            // 静止段跨过的采样点不占输出帧数，末尾仍有时间时允许保留下一幅画面。
            if selected.len() as u64 == limit || until == total {
                break;
            }
            previous_tick = tick;
        }
    }
    if let Some((_, until)) = selected.last_mut() {
        *until = total;
    } else {
        selected.push((0, total));
    }
    selected
}

// 在缓冲写入之前统计逻辑字节数，不为每一帧查询文件位置或刷新磁盘。
struct CountingWriter<W> {
    inner: W,
    bytes: u64,
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.bytes += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub(super) fn write(
    file: &File,
    film: &[Shot],
    cfg: &Settings,
    progress: &Progress,
    cache: &FrameCache,
) -> Result<Report> {
    let mut report = Report::default();
    let source = dimensions(film);
    let options = Options::new(cfg, source, film.iter().any(|s| s.alpha))?;
    let frames = cache.snapshot(options);
    let prepare = |reader: &mut FrameReader, i: usize| {
        Prepared::new(reader, &film[i], options, frames.get(&i).map(Arc::as_ref))
    };
    let (w, h) = options.size;
    // GIF 延时按百分之一秒计，高帧率录制必须先抽帧，避免逐帧取整拖慢播放。
    let plan = timeline(film, cfg.gif.effective_fps());
    report.selected = plan.len();
    let batch =
        (256 * 1024 * 1024 / options.working_bytes(14)).clamp(1, rayon::current_num_threads() * 2);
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
                prepare(&mut FrameReader::default(), chunk[0].0)
            })
            .collect::<Result<Vec<_>>>()?;
        SharedPalette::choose(&samples, options.colors)
    };
    let writer = CountingWriter {
        inner: BufWriter::new(file),
        bytes: 0,
    };
    let mut enc = Encoder::new(writer, w as u16, h as u16, &global.bytes)?;
    enc.set_repeat(Repeat::Infinite)?;
    let (mut elapsed, mut written) = (0u64, 0u64);
    let mut write_block = |mut block: Block<'_>, target: u64| -> Result<()> {
        // 合帧后超过 GIF 单帧延时上限时拆分。
        while written < target {
            progress.check()?;
            block.frame.delay = (target - written).min(u16::MAX as u64) as u16;
            let before = enc.get_mut().bytes;
            enc.write_lzw_pre_encoded_frame(&block.frame)?;
            written += block.frame.delay as u64;
            report.stats.push(Stat {
                bytes: enc.get_mut().bytes - before,
                colors: block.colors,
                transparent: block.transparent,
                ms: block.frame.delay as u64 * 10,
            });
        }
        Ok(())
    };
    let mut previous: Option<Arc<Indexed>> = None;
    let mut pending = None;
    // 每个并行任务连续处理一组帧，复用上一个画面和解压缓冲区。
    let group = batch.div_ceil(rayon::current_num_threads());
    for (n, chunk) in plan.chunks(batch).enumerate() {
        let images = chunk
            .par_iter()
            .enumerate()
            .with_min_len(group)
            .map_init(FrameReader::default, |reader, (j, &(i, _))| {
                progress.check()?;
                let pos = n * batch + j;
                if !samples.is_empty() && pos.is_multiple_of(stride) {
                    return Ok(samples[pos / stride].clone());
                }
                prepare(reader, i)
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
        for (block, &(source_id, until)) in blocks.into_iter().zip(chunk) {
            if let Some(block) = block
                && let Some(last) = pending.replace(block)
            {
                write_block(last, elapsed)?;
            }
            elapsed = until;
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
