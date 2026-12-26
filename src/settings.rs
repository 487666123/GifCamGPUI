use crate::shortcuts::Shortcuts;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, path::PathBuf};

pub const MAX_FPS: u32 = 240;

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
    pub const MAX_FPS: u32 = 100;

    pub fn effective_fps(&self) -> u32 {
        if self.fps == 0 {
            Self::MAX_FPS
        } else {
            self.fps.min(Self::MAX_FPS)
        }
    }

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

impl WebpSettings {
    pub const MAX_SIDE: u32 = 16383;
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
pub enum VideoPreset {
    Fast,
    #[default]
    Balanced,
    Quality,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mp4Settings {
    pub preset: VideoPreset,
    pub hardware_acceleration: bool,
    pub bitrate_mbps: u32,
    pub scale: u32,
    pub fps: u32,
    pub key_seconds: u32,
    pub audio_kbps: u32,
}

impl Default for Mp4Settings {
    fn default() -> Self {
        Self {
            preset: VideoPreset::Balanced,
            hardware_acceleration: true,
            bitrate_mbps: 0,
            scale: 100,
            fps: 0,
            key_seconds: 2,
            audio_kbps: 128,
        }
    }
}

impl Mp4Settings {
    pub const AUDIO_RATES: [u32; 5] = [0, 96, 128, 160, 192];

    pub fn valid_size((w, h): (u32, u32)) -> bool {
        w.max(h) <= 3840 && w.min(h) <= 2160
    }

    // H.264 的 4:2:0 输入要求偶数宽高，极小画面补足一个宏块。
    pub fn size(&self, source: (u32, u32)) -> (u32, u32) {
        let (w, h) = scale_size(source, self.scale);
        (w.max(16).next_multiple_of(2), h.max(16).next_multiple_of(2))
    }
}

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum DefaultFormat {
    #[default]
    Gif,
    Webp,
    Mp4,
}

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum AudioSource {
    Off,
    #[default]
    System,
    Microphone,
    Both,
}

impl AudioSource {
    pub fn label(self, english: bool) -> &'static str {
        let (zh, en) = match self {
            Self::Off => ("关闭", "Off"),
            Self::System => ("系统声音", "System audio"),
            Self::Microphone => ("麦克风", "Microphone"),
            Self::Both => ("系统声音 + 麦克风", "System + microphone"),
        };
        if english { en } else { zh }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum CloseAction {
    #[default]
    Ask,
    #[serde(alias = "Minimize")]
    Tray,
    Exit,
}

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum SavedSelection {
    #[default]
    Region,
    Unselected,
    Window {
        hwnd: isize,
        pid: u32,
        started: u64,
    },
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub selection: SavedSelection,
    pub english: bool,
    pub fps: [u32; 3],
    pub rate: usize,
    pub custom_fps: Option<u32>,
    pub cursor: bool,
    pub audio: AudioSource,
    pub disk: bool,
    pub limit_mb: usize,
    pub auto_limit: bool,
    pub shortcuts: Shortcuts,
    pub close_action: CloseAction,
    pub border_only: bool,
    pub remember: bool,
    pub skip_new_confirmation: bool,
    pub skip_exit_confirmation: bool,
    pub position: Option<[i32; 4]>,
    pub toolbar_position: Option<[i32; 2]>,
    pub settings_position: Option<[i32; 2]>,
    pub default_format: DefaultFormat,
    pub auto_copy: bool,
    pub gif: GifSettings,
    pub webp: WebpSettings,
    pub mp4: Mp4Settings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            selection: SavedSelection::default(),
            english: false,
            fps: [10, 16, 33],
            rate: 0,
            custom_fps: None,
            cursor: false,
            audio: AudioSource::default(),
            disk: false,
            limit_mb: Self::automatic_limit_mb(),
            auto_limit: true,
            shortcuts: Shortcuts::default(),
            close_action: CloseAction::default(),
            border_only: false,
            remember: false,
            skip_new_confirmation: false,
            skip_exit_confirmation: false,
            position: None,
            toolbar_position: None,
            settings_position: None,
            default_format: DefaultFormat::Gif,
            auto_copy: false,
            gif: GifSettings::default(),
            webp: WebpSettings::default(),
            mp4: Mp4Settings::default(),
        }
    }
}

impl Settings {
    pub fn automatic_limit_mb() -> usize {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut memory = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if unsafe { GlobalMemoryStatusEx(&mut memory) } == 0 {
            return 1024;
        }
        // 物理内存的四分之一四舍五入到整数 GB，沿用设置页的 64 GB 上限。
        let gb = (memory.ullTotalPhys + (2_u64 << 30)) / (4_u64 << 30);
        gb.clamp(1, 64) as usize * 1024
    }

    pub fn capture_fps(&self) -> u32 {
        self.custom_fps.unwrap_or(self.fps[self.rate])
    }

    pub fn capped_fps(&self, limit: u32) -> u32 {
        let fps = self.capture_fps();
        if limit == 0 { fps } else { fps.min(limit) }
    }

    pub fn output_size(&self, source: (u32, u32)) -> (u32, u32) {
        match self.default_format {
            DefaultFormat::Gif => self.gif.size(source),
            DefaultFormat::Webp => scale_size(source, self.webp.scale),
            DefaultFormat::Mp4 => self.mp4.size(source),
        }
    }

    pub fn fits_output(&self, source: (u32, u32)) -> bool {
        let (w, h) = self.output_size(source);
        match self.default_format {
            DefaultFormat::Gif => crate::frames::valid_canvas(w, h),
            DefaultFormat::Webp => w.max(h) <= WebpSettings::MAX_SIDE,
            DefaultFormat::Mp4 => Mp4Settings::valid_size((w, h)),
        }
    }

    pub fn same_output(&self, other: &Self) -> bool {
        self.default_format == other.default_format
            && match self.default_format {
                DefaultFormat::Gif => self.same_gif(other),
                DefaultFormat::Mp4 => {
                    self.mp4 == other.mp4
                        && self.capped_fps(self.mp4.fps) == other.capped_fps(other.mp4.fps)
                }
                DefaultFormat::Webp => {
                    self.webp == other.webp
                        && self.capped_fps(self.webp.fps) == other.capped_fps(other.webp.fps)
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
        let legacy_global = data.remove("hotkey");
        let shortcuts = data.remove("shortcuts");
        // 旧配置没有自动标记，只把原默认值视为未调整。
        if !data.contains_key("auto_limit")
            && let Some(limit) = data.get("limit_mb")
        {
            data.insert("auto_limit".into(), (limit.as_u64() == Some(1024)).into());
        }
        let mut cfg: Self = serde_json::from_value(data.into())?;
        if cfg.auto_limit {
            cfg.limit_mb = Self::automatic_limit_mb();
        }
        if let Some(value) = shortcuts {
            cfg.shortcuts = Shortcuts::decode(value);
        } else if let Some(serde_json::Value::Bool(global)) = legacy_global {
            cfg.shortcuts.record.global = global;
        }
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
        s.fps = s.fps.map(|n| n.clamp(1, MAX_FPS));
        s.custom_fps = s.custom_fps.filter(|n| (1..=MAX_FPS).contains(n));
        s.gif.colors = s.gif.colors.clamp(2, 256);
        s.limit_mb = s.limit_mb.clamp(16, 65536);
        s.gif.scale = s.gif.scale.clamp(10, 100);
        s.gif.upscale = s.gif.upscale.clamp(100, 1000);
        s.gif.fps = s.gif.fps.min(GifSettings::MAX_FPS);
        s.webp.quality = s.webp.quality.min(100);
        s.webp.compression = s.webp.compression.min(6);
        s.webp.scale = s.webp.scale.clamp(10, 100);
        s.webp.fps = s.webp.fps.min(MAX_FPS);
        s.mp4.bitrate_mbps = s.mp4.bitrate_mbps.min(80);
        s.mp4.scale = s.mp4.scale.clamp(10, 100);
        s.mp4.fps = s.mp4.fps.min(MAX_FPS);
        s.mp4.key_seconds = s.mp4.key_seconds.clamp(1, 10);
        if !Mp4Settings::AUDIO_RATES.contains(&s.mp4.audio_kbps) {
            s.mp4.audio_kbps = Mp4Settings::default().audio_kbps;
        }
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
