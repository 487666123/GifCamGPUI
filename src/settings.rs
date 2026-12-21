use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, path::PathBuf};

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub enum Mode {
    #[default]
    Quantize,
    Nearest,
    Fixed,
    Gray,
    Mono,
    Windows,
}

impl Mode {
    pub fn fixed_colors(self) -> Option<usize> {
        match self {
            Self::Fixed => Some(256),
            Self::Mono => Some(2),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub enum ScaleFilter {
    Nearest,
    #[default]
    Triangle,
    CatmullRom,
    Lanczos3,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GifSettings {
    pub mode: Mode,
    pub colors: usize,
    pub scale: u32,
    pub upscale: u32,
    pub fps: u32,
    pub filter: ScaleFilter,
}

impl Default for GifSettings {
    fn default() -> Self {
        Self {
            mode: Mode::Quantize,
            colors: 256,
            scale: 100,
            upscale: 100,
            fps: 0,
            filter: ScaleFilter::default(),
        }
    }
}

impl GifSettings {
    pub fn color_limit(&self) -> usize {
        self.mode.fixed_colors().unwrap_or(self.colors)
    }

    // 只有缩小时使用所选算法，放大固定用最近邻。
    pub fn resize_filter(&self) -> Option<image::imageops::FilterType> {
        use image::imageops::FilterType;
        (self.scale < 100).then_some(match self.filter {
            ScaleFilter::Nearest => FilterType::Nearest,
            ScaleFilter::Triangle => FilterType::Triangle,
            ScaleFilter::CatmullRom => FilterType::CatmullRom,
            ScaleFilter::Lanczos3 => FilterType::Lanczos3,
        })
    }

    pub fn scaled_size(&self, source: (u32, u32)) -> (u32, u32) {
        scale_size(source, self.scale)
    }

    pub fn size(&self, source: (u32, u32)) -> (u32, u32) {
        scale_size(self.scaled_size(source), self.upscale)
    }
}

pub fn scale_size((w, h): (u32, u32), percent: u32) -> (u32, u32) {
    let scaled = |n: u32| ((n * percent + 50) / 100).max(1);
    (scaled(w), scaled(h))
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebpSettings {
    pub quality: u32,
    pub compression: u32,
    pub scale: u32,
    pub fps: u32,
    pub lossless: bool,
}

impl Default for WebpSettings {
    fn default() -> Self {
        Self {
            quality: 80,
            compression: 2,
            scale: 100,
            fps: 0,
            lossless: false,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum DefaultFormat {
    #[default]
    Gif,
    Webp,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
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
    pub skip_exit_confirmation: bool,
    pub position: Option<[i32; 4]>,
    pub default_format: DefaultFormat,
    pub gif: GifSettings,
    pub webp: WebpSettings,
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
            skip_exit_confirmation: false,
            position: None,
            default_format: DefaultFormat::Gif,
            gif: GifSettings::default(),
            webp: WebpSettings::default(),
        }
    }
}

impl Settings {
    pub fn webp_fps(&self) -> u32 {
        let fps = self.fps[self.rate];
        if self.webp.fps == 0 {
            fps
        } else {
            fps.min(self.webp.fps)
        }
    }

    pub fn output_size(&self, source: (u32, u32)) -> (u32, u32) {
        match self.default_format {
            DefaultFormat::Gif => self.gif.size(source),
            DefaultFormat::Webp => scale_size(source, self.webp.scale),
        }
    }

    pub fn same_output(&self, other: &Self) -> bool {
        self.default_format == other.default_format
            && match self.default_format {
                DefaultFormat::Gif => self.same_gif(other),
                DefaultFormat::Webp => {
                    self.webp == other.webp && self.webp_fps() == other.webp_fps()
                }
            }
    }

    pub fn same_gif(&self, other: &Self) -> bool {
        self.gif.mode == other.gif.mode
            && self.gif.color_limit() == other.gif.color_limit()
            && self.gif.scale == other.gif.scale
            && self.gif.upscale == other.gif.upscale
            && self.gif.fps == other.gif.fps
            && self.gif.resize_filter() == other.gif.resize_filter()
    }

    fn path() -> PathBuf {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join("GifCamGPUI/settings.json")
    }
    fn decode(bytes: &[u8]) -> Result<Self> {
        // 旧版仅自定义模式读取顶层 colors，其他模式可能残留未使用的颜色数。
        let mut data: serde_json::Map<_, _> = serde_json::from_slice(bytes)?;
        let mode = data.remove("mode");
        let colors = data.remove("colors");
        let mut cfg: Self = serde_json::from_value(data.into())?;
        if let Some(mode) = mode {
            match mode.as_str() {
                Some("Twenty") => cfg.gif.colors = 20,
                Some("Custom") => {
                    cfg.gif.colors = colors
                        .map(serde_json::from_value)
                        .transpose()?
                        .unwrap_or(128);
                }
                _ => cfg.gif.mode = serde_json::from_value(mode)?,
            }
        }
        Ok(cfg)
    }

    pub fn load() -> Result<Self> {
        let path = Self::path();
        let bytes = match fs::read(&path) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let mut s = Self::decode(&bytes)?;
        s.rate = s.rate.min(2);
        s.fps = s.fps.map(|n| n.clamp(1, 100));
        s.gif.colors = s.gif.colors.clamp(2, 256);
        s.limit_mb = s.limit_mb.clamp(16, 65536);
        s.gif.scale = s.gif.scale.clamp(10, 100);
        s.gif.upscale = s.gif.upscale.clamp(100, 1000);
        s.gif.fps = s.gif.fps.min(100);
        s.webp.quality = s.webp.quality.min(100);
        s.webp.compression = s.webp.compression.min(6);
        s.webp.scale = s.webp.scale.clamp(10, 100);
        s.webp.fps = s.webp.fps.min(100);
        Ok(s)
    }
    pub fn save(&self) -> Result<()> {
        let path = Self::path();
        let dir = path.parent().context("settings.json")?;
        fs::create_dir_all(dir)?;
        // 只在确实要写入时备份损坏的配置，读取或备份失败时保留原文件。
        match fs::read(&path) {
            Ok(data) if Self::decode(&data).is_err() => {
                let mut backup = tempfile::Builder::new()
                    .prefix("settings-invalid-")
                    .suffix(".json")
                    .tempfile_in(dir)?;
                backup.write_all(&data)?;
                backup.as_file().sync_all()?;
                backup.keep()?;
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(&serde_json::to_vec_pretty(self)?)?;
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        Ok(())
    }
}
