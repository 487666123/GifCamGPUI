mod screen;
mod wgc;

use crate::{
    encode,
    frames::{Film, FrameWriter, capture_canvas, dimensions, memory},
    native::{Area, Handle, Surface, TargetWindow},
    settings::Settings,
};
use anyhow::{Context, Result, ensure};
use futures::channel::oneshot;
use std::{
    ptr::null_mut,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};

#[derive(Clone, Copy, PartialEq)]
pub enum CaptureMode {
    Unselected,
    Region,
    FullScreen,
    Window(TargetWindow),
}

// 普通录制框跟随主窗口移动；独立选区和全屏使用录制开始时的屏幕坐标。
#[derive(Clone, Copy)]
pub enum CaptureSource {
    Frame(Handle),
    Screen(Area),
    Window(TargetWindow),
}

impl Surface {
    fn grab(&mut self, a: Area, cursor: bool) -> Result<&[u8]> {
        if self.size() != (a.w, a.h) {
            *self = Self::new(a.w, a.h)?;
        }
        unsafe {
            ensure!(
                BitBlt(
                    self.dc,
                    0,
                    0,
                    a.w,
                    a.h,
                    self.screen,
                    a.x,
                    a.y,
                    SRCCOPY | CAPTUREBLT
                ) != 0,
                "{}",
                crate::tr("屏幕采集失败", "Screen capture failed")
            );
            if cursor {
                let mut cur = CURSORINFO {
                    cbSize: size_of::<CURSORINFO>() as u32,
                    ..Default::default()
                };
                let mut icon = ICONINFO::default();
                if GetCursorInfo(&mut cur) != 0
                    && cur.flags == CURSOR_SHOWING
                    && GetIconInfo(cur.hCursor, &mut icon) != 0
                {
                    DrawIconEx(
                        self.dc,
                        cur.ptScreenPos.x - a.x - icon.xHotspot as i32,
                        cur.ptScreenPos.y - a.y - icon.yHotspot as i32,
                        cur.hCursor,
                        0,
                        0,
                        0,
                        null_mut(),
                        DI_NORMAL,
                    );
                    if !icon.hbmColor.is_null() {
                        DeleteObject(icon.hbmColor);
                    }
                    if !icon.hbmMask.is_null() {
                        DeleteObject(icon.hbmMask);
                    }
                }
            }
            let buf = self.bytes_mut();
            // BI_RGB 不保证第四个字节有效，统一为不透明再比较。
            for p in buf.as_chunks_mut::<4>().0 {
                p[3] = 255;
            }
            Ok(buf)
        }
    }
}

pub type RecordingResult = oneshot::Receiver<(Film, Result<()>)>;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum StartMode {
    Fresh,
    Append,
}

struct Stop {
    at: Instant,
    clipboard: u32,
}

impl Stop {
    fn now() -> Self {
        Self {
            at: Instant::now(),
            clipboard: Handle::clipboard_sequence(),
        }
    }
}

struct CaptureProgress {
    first: OnceLock<Instant>,
    stopped: OnceLock<Stop>,
    count: AtomicUsize,
    cache_bytes: Arc<AtomicU64>,
}

pub struct Recording {
    pub source: CaptureSource,
    mode: StartMode,
    previous: Duration,
    progress: Arc<CaptureProgress>,
    pub level: crate::audio::Level,
    pub displayed_level: f32,
    stop: mpsc::Sender<()>,
}

impl Recording {
    pub fn count(&self) -> usize {
        self.progress.count.load(Relaxed)
    }

    pub fn cache_bytes(&self) -> u64 {
        self.progress.cache_bytes.load(Relaxed)
    }

    pub fn replacing_previous(&self) -> bool {
        self.mode == StartMode::Fresh && self.count() != 0
    }

    // 帧数和时长都累计已有录制。等待采集首帧和两段之间的停顿不计时。
    pub fn elapsed(&self) -> Duration {
        self.previous
            + self.progress.first.get().map_or(Duration::ZERO, |start| {
                self.progress
                    .stopped
                    .get()
                    .map_or_else(Instant::now, |stop| stop.at)
                    .saturating_duration_since(*start)
            })
    }

    pub fn stopping(&self) -> bool {
        self.progress.stopped.get().is_some()
    }

    pub fn clipboard_at_stop(&self) -> Option<u32> {
        self.progress.stopped.get().map(|stop| stop.clipboard)
    }

    pub fn start(
        source: CaptureSource,
        mode: StartMode,
        cfg: Settings,
        mut film: Film,
        cache: encode::FrameCache,
    ) -> Result<(Self, RecordingResult)> {
        let (stop, rx) = mpsc::channel();
        let (tx, result) = oneshot::channel();
        let progress = Arc::new(CaptureProgress {
            first: OnceLock::new(),
            stopped: OnceLock::new(),
            count: AtomicUsize::new(film.len()),
            cache_bytes: Arc::new(AtomicU64::new(film.cache_bytes)),
        });
        let meter = progress.clone();
        let level = crate::audio::Level::default();
        let audio_level = level.clone();
        let offset = film.duration_ms();
        thread::Builder::new()
            .name("capture".into())
            .spawn(move || {
                let sound =
                    crate::audio::Capture::start(cfg.audio, &audio_level, &meter.cache_bytes);
                let res = record(source, &cfg, &mut film, &meter, rx, cache);
                let duration = film.duration_ms().saturating_sub(offset);
                film.has_recording |= duration > 0;
                let audio = sound.finish(
                    meter.first.get().copied(),
                    offset,
                    duration,
                    &mut film.audio,
                    &mut film.cache_bytes,
                );
                let res = match (res, audio) {
                    (Err(video), Err(audio)) => Err(anyhow::anyhow!("{video:#}\n{audio:#}")),
                    (Err(e), _) | (_, Err(e)) => Err(e),
                    _ => Ok(()),
                };
                let _ = tx.send((film, res));
            })?;
        let recording = Self {
            source,
            mode,
            previous: Duration::from_millis(offset),
            progress,
            level,
            displayed_level: 0.,
            stop,
        };
        Ok((recording, result))
    }
    pub fn stop(&mut self) {
        if self.progress.stopped.set(Stop::now()).is_ok() {
            let _ = self.stop.send(());
        }
    }
}

// 高帧率下缩短 Windows 定时器粒度，离开采集循环时立即释放。
struct CaptureTimer;

impl Drop for CaptureTimer {
    fn drop(&mut self) {
        unsafe {
            windows::Win32::Media::timeEndPeriod(1);
        }
    }
}

fn record(
    source: CaptureSource,
    cfg: &Settings,
    film: &mut Film,
    progress: &CaptureProgress,
    rx: mpsc::Receiver<()>,
    cache: encode::FrameCache,
) -> Result<()> {
    let period = Duration::from_secs_f64(1. / cfg.capture_fps() as f64);
    let _timer = (cfg.capture_fps() >= 60
        && unsafe { windows::Win32::Media::timeBeginPeriod(1) } == 0)
        .then(|| CaptureTimer);
    let mut encoder = encode::PreEncoder::new(film, cache.clone());
    let mut used = memory(film);
    let mut writer = FrameWriter::new(cfg.disk, film.last())?;
    let mut last_ms = 0;
    let mut base = film.last().map_or(0, |f| f.ms);
    let result = capture_loop(
        source,
        cfg,
        rx,
        period,
        dimensions(film),
        &progress.stopped,
        |now, size, buf| {
            if progress.stopped.get().is_some_and(|stop| now >= stop.at) {
                return Ok(());
            }
            let shot = writer.store(size, buf, period.as_millis() as u64, false)?;
            if let Some(shot) = &shot {
                used += shot.memory();
                ensure!(
                    cfg.disk || used <= cfg.limit_mb * 1048576,
                    "{} MB: {}",
                    cfg.limit_mb,
                    crate::tr(
                        "已达到帧内存上限，录制已停止。可以保存已有内容，或切换到硬盘缓存后续录。",
                        "Recording stopped at the frame memory limit. Save now or switch to disk storage to continue."
                    )
                );
                cache.resize(cfg, used);
            }
            // 写入成功才启动本段计时。收到相同画面仍需计时，没收到画面则不动原片。
            let start = *progress.first.get_or_init(|| now);
            if let Some(shot) = shot {
                // 按累计毫秒求差，避免逐帧截断造成音画错位。
                let elapsed = now.duration_since(start).as_millis() as u64;
                if let Some(s) = film.shots.last_mut() {
                    s.ms = base + elapsed - last_ms;
                }
                encoder.warm(film, cfg);
                let bytes = film.push(shot);
                progress.cache_bytes.fetch_add(bytes, Relaxed);
                progress.count.store(film.len(), Relaxed);
                last_ms = elapsed;
                base = 0;
            }
            Ok(())
        },
    );
    // 无论正常停录还是超限、捕获异常，都为已接收的末帧补齐时长。
    if let Some(start) = progress.first.get()
        && let Some(s) = film.shots.last_mut()
    {
        // 压缩、写盘或释放捕获会话可能耗时，按用户按下停止的时刻截断音视频。
        let end = progress.stopped.get_or_init(Stop::now).at;
        let elapsed = end.saturating_duration_since(*start).as_millis() as u64;
        s.ms = base
            + elapsed
                .saturating_sub(last_ms)
                .max(period.as_millis().min(10) as u64);
        encoder.warm(film, cfg);
    }
    result
}

fn capture_loop(
    source: CaptureSource,
    cfg: &Settings,
    rx: mpsc::Receiver<()>,
    period: Duration,
    mut canvas: (u32, u32),
    stopped_at: &OnceLock<Stop>,
    mut accept: impl FnMut(Instant, (u32, u32), &[u8]) -> Result<()>,
) -> Result<()> {
    let mut screen = screen::ScreenCapture::default();
    let mut window = None;
    let mut next = Instant::now();
    let mut since = next;
    let mut waiting = false;
    let stopped = || !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty));
    while !stopped() {
        if let CaptureSource::Window(target) = source {
            if window.is_some() && !target.available() {
                break;
            }
            if window.is_none() {
                window = Some(
                    wgc::Capture::start(wgc::Target::Window(target), cfg.cursor, cfg.capture_fps())
                        .context(crate::tr("无法启动窗口录制", "Cannot start window capture"))?,
                );
                since = Instant::now();
                next = since;
                waiting = true;
            }
            let capture = window.as_mut().context("WGC session")?;
            if let Some((w, h)) = capture.grab(0)? {
                if stopped() {
                    break;
                }
                canvas = capture_canvas(cfg, canvas, w, h)?;
                since = Instant::now();
                waiting = false;
                accept(since, (w as u32, h as u32), capture.pixels())?;
            } else if waiting {
                ensure!(
                    since.elapsed() < Duration::from_secs(5),
                    "{}",
                    crate::tr(
                        "未收到窗口画面，请还原或重新选择窗口。",
                        "No frames received. Restore or reselect the window."
                    )
                );
            } else if since.elapsed() >= Duration::from_secs(10) {
                // 静止窗口可能没有更新。先释放旧会话，再要求新会话提供首帧；
                // 即使像素完全相同也视为正常，绝不按去重后的帧数判断停帧。
                window = None;
                continue;
            }
        } else {
            let a = match source {
                CaptureSource::Frame(hwnd) if hwnd.minimized() => break,
                CaptureSource::Frame(hwnd) => hwnd.area(),
                CaptureSource::Screen(area) => area,
                CaptureSource::Window(_) => unreachable!(),
            };
            let size = capture_canvas(cfg, canvas, a.w, a.h)?;
            if let Some(buf) = screen.grab(a, cfg)? {
                if stopped() {
                    break;
                }
                canvas = size;
                accept(Instant::now(), (a.w as u32, a.h as u32), buf)?;
            }
        }
        next += if waiting {
            Duration::from_millis(5)
        } else {
            period
        };
        let end = Instant::now();
        if next < end {
            next = end;
        }
        match rx.recv_timeout(next.saturating_duration_since(end)) {
            Err(RecvTimeoutError::Timeout) => {}
            _ => break,
        }
    }
    // 自动停录也在释放显存、收尾音频前记下时间和剪贴板序号。
    stopped_at.get_or_init(Stop::now);
    Ok(())
}
