use anyhow::{Context, Result, ensure};
use image::{AnimationDecoder, ImageBuffer, ImageDecoder, RgbaImage, codecs::gif::GifDecoder};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{BufReader, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub enum Mode {
    #[default]
    Quantize,
    Nearest,
    Fixed,
    Twenty,
    Gray,
    Mono,
    Custom,
    Windows,
}

impl Mode {
    pub fn color_limit(self, custom: usize) -> usize {
        match self {
            Self::Twenty => 20,
            Self::Mono => 2,
            Self::Custom => custom,
            _ => 256,
        }
    }

    pub const ALL: [(Self, &'static str, &'static str); 8] = [
        (Self::Quantize, "自适应调色", "Quantize"),
        (Self::Nearest, "最近色", "Nearest"),
        (Self::Fixed, "256 色", "256 colors"),
        (Self::Twenty, "20 色", "20 colors"),
        (Self::Gray, "灰度", "Grayscale"),
        (Self::Mono, "黑白", "Monochrome"),
        (Self::Custom, "自定义颜色数…", "Custom color count…"),
        (Self::Windows, "Windows 调色", "Quantize Windows"),
    ];
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub enum ScaleFilter {
    Nearest,
    #[default]
    Triangle,
    CatmullRom,
    Lanczos3,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GifSettings {
    pub scale: u32,
    pub fps: u32,
    pub filter: ScaleFilter,
}

impl Default for GifSettings {
    fn default() -> Self {
        Self {
            scale: 100,
            fps: 0,
            filter: ScaleFilter::default(),
        }
    }
}

impl GifSettings {
    // 原尺寸下保留用户选择，但切换算法无需使已有 GIF 和预编码失效。
    pub fn resize_filter(&self) -> Option<image::imageops::FilterType> {
        use image::imageops::FilterType;
        (self.scale < 100).then_some(match self.filter {
            ScaleFilter::Nearest => FilterType::Nearest,
            ScaleFilter::Triangle => FilterType::Triangle,
            ScaleFilter::CatmullRom => FilterType::CatmullRom,
            ScaleFilter::Lanczos3 => FilterType::Lanczos3,
        })
    }

    pub fn size(&self, (w, h): (u32, u32)) -> (u32, u32) {
        let scaled = |n: u32| ((n * self.scale + 50) / 100).max(1);
        (scaled(w), scaled(h))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub english: bool,
    pub fps: [u32; 3],
    pub rate: usize,
    pub cursor: bool,
    pub disk: bool,
    pub limit_mb: usize,
    pub hotkey: bool,
    pub remember: bool,
    pub skip_new_confirmation: bool,
    pub position: Option<[i32; 4]>,
    pub mode: Mode,
    pub colors: usize,
    pub gif: GifSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            english: false,
            fps: [10, 16, 33],
            rate: 0,
            cursor: false,
            disk: false,
            limit_mb: 1024,
            hotkey: false,
            remember: false,
            skip_new_confirmation: false,
            position: None,
            mode: Mode::Quantize,
            colors: 128,
            gif: GifSettings::default(),
        }
    }
}

impl Settings {
    pub fn same_gif(&self, other: &Self) -> bool {
        self.mode == other.mode
            && self.mode.color_limit(self.colors) == other.mode.color_limit(other.colors)
            && self.gif.scale == other.gif.scale
            && self.gif.fps == other.gif.fps
            && self.gif.resize_filter() == other.gif.resize_filter()
    }

    fn path() -> PathBuf {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join("GifCamGPUI/settings.json")
    }
    pub fn load() -> Self {
        let mut s: Self = fs::read(Self::path())
            .ok()
            .and_then(|v| serde_json::from_slice(&v).ok())
            .unwrap_or_default();
        s.rate = s.rate.min(2);
        s.fps = s.fps.map(|n| n.clamp(1, 100));
        s.colors = s.colors.clamp(2, 256);
        s.limit_mb = s.limit_mb.clamp(16, 65536);
        s.gif.scale = s.gif.scale.clamp(10, 100);
        s.gif.fps = s.gif.fps.min(100);
        s
    }
    pub fn save(&self) -> Result<()> {
        let path = Self::path();
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
}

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
    pub cache: Arc<std::sync::OnceLock<crate::encode::Cached>>,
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
    for p in image.chunks_exact_mut(4) {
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
            cache: Arc::default(),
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
        let alpha = img.chunks_exact(4).any(|p| p[3] < 128);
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
