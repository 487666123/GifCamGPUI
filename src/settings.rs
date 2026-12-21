use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, path::PathBuf};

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

#[derive(Clone, PartialEq, Serialize, Deserialize)]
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
    pub fn load() -> Result<Self> {
        let path = Self::path();
        let bytes = match fs::read(&path) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let mut s: Self = serde_json::from_slice(&bytes)?;
        s.rate = s.rate.min(2);
        s.fps = s.fps.map(|n| n.clamp(1, 100));
        s.colors = s.colors.clamp(2, 256);
        s.limit_mb = s.limit_mb.clamp(16, 65536);
        s.gif.scale = s.gif.scale.clamp(10, 100);
        s.gif.fps = s.gif.fps.min(100);
        Ok(s)
    }
    pub fn save(&self) -> Result<()> {
        let path = Self::path();
        let dir = path.parent().context("settings.json")?;
        fs::create_dir_all(dir)?;
        // 只在确实要写入时备份损坏的配置，读取或备份失败时保留原文件。
        match fs::read(&path) {
            Ok(data) if serde_json::from_slice::<Self>(&data).is_err() => {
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
