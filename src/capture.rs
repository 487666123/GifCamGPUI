mod window;

use crate::{
    encode,
    frames::{Film, FrameWriter, memory},
    native::{Area, Handle, Surface, TargetWindow},
    settings::Settings,
};
use anyhow::{Context, Result, ensure};
use futures::channel::oneshot;
use std::{
    ptr::null_mut,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering::Relaxed},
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
        ensure!(
            a.w > 0 && a.h > 0,
            "{}",
            crate::tr("请扩大录制区域", "Enlarge the capture area")
        );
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

pub struct Recording {
    pub source: CaptureSource,
    previous: Duration,
    first: Arc<OnceLock<Instant>>,
    pub count: Arc<AtomicUsize>,
    pub level: crate::audio::Level,
    pub displayed_level: f32,
    stop: mpsc::Sender<()>,
    stopped_at: Option<Duration>,
}

impl Recording {
    // 帧数和时长都累计已有录制。等待采集首帧和两段之间的停顿不计时。
    pub fn elapsed(&self) -> Duration {
        self.stopped_at.unwrap_or_else(|| {
            self.previous + self.first.get().map_or(Duration::ZERO, Instant::elapsed)
        })
    }

    pub fn stopping(&self) -> bool {
        self.stopped_at.is_some()
    }

    pub fn start(
        source: CaptureSource,
        cfg: Settings,
        mut film: Film,
        cache: encode::FrameCache,
    ) -> Result<(Self, RecordingResult)> {
        let (stop, rx) = mpsc::channel();
        let (tx, result) = oneshot::channel();
        let count = Arc::new(AtomicUsize::new(film.len()));
        let meter = count.clone();
        let level = crate::audio::Level::default();
        let audio_level = level.clone();
        let offset = film.duration_ms();
        let first = Arc::new(OnceLock::new());
        let capture_start = first.clone();
        thread::Builder::new()
            .name("capture".into())
            .spawn(move || {
                let sound = crate::audio::Capture::start(cfg.audio, &audio_level);
                let res = record(source, &cfg, &mut film, &meter, rx, cache, &capture_start);
                let duration = film.duration_ms().saturating_sub(offset);
                film.has_recording |= duration > 0;
                let audio = sound.finish(
                    capture_start.get().copied(),
                    offset,
                    duration,
                    &mut film.audio,
                );
                let res = res.and(audio);
                let _ = tx.send((film, res));
            })?;
        let recording = Self {
            source,
            previous: Duration::from_millis(offset),
            first,
            count,
            level,
            displayed_level: 0.,
            stop,
            stopped_at: None,
        };
        Ok((recording, result))
    }
    pub fn stop(&mut self) {
        if !self.stopping() {
            self.stopped_at = Some(self.elapsed());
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
    count: &AtomicUsize,
    rx: mpsc::Receiver<()>,
    cache: encode::FrameCache,
    first: &OnceLock<Instant>,
) -> Result<()> {
    let period = Duration::from_secs_f64(1. / cfg.capture_fps() as f64);
    let _timer = (cfg.capture_fps() > 60
        && unsafe { windows::Win32::Media::timeBeginPeriod(1) } == 0)
        .then(|| CaptureTimer);
    let mut surface = Surface::default();
    let mut window = match source {
        CaptureSource::Window(target) => Some((
            target,
            window::WindowCapture::start(target, cfg.cursor)
                .context(crate::tr("无法启动窗口录制", "Cannot start window capture"))?,
        )),
        _ => None,
    };
    let mut encoder = encode::PreEncoder::new(film, cache.clone());
    let mut used = memory(film);
    let mut writer = FrameWriter::new(cfg.disk, film.last())?;
    let mut next = Instant::now();
    let waiting_since = next;
    let mut last_ms = 0;
    let mut base = film.last().map_or(0, |f| f.ms);
    loop {
        let now = Instant::now();
        let (w, h, buf) = if let Some((target, capture)) = &mut window {
            if !target.available() {
                break;
            }
            let Some(sample) = capture.grab()? else {
                ensure!(
                    first.get().is_some() || waiting_since.elapsed() < Duration::from_secs(5),
                    "{}",
                    crate::tr(
                        "未收到窗口画面，请还原或重新选择窗口。",
                        "No frames received. Restore or reselect the window."
                    )
                );
                if !matches!(
                    rx.recv_timeout(if first.get().is_some() {
                        period
                    } else {
                        Duration::from_millis(5)
                    }),
                    Err(RecvTimeoutError::Timeout)
                ) {
                    break;
                }
                next = Instant::now();
                continue;
            };
            sample
        } else {
            let a = match source {
                CaptureSource::Frame(hwnd) if hwnd.minimized() => break,
                CaptureSource::Frame(hwnd) => hwnd.area(),
                CaptureSource::Screen(area) => area,
                CaptureSource::Window(_) => unreachable!(),
            };
            (a.w, a.h, surface.grab(a, cfg.cursor)?)
        };
        // 先把整段经过时间换算成毫秒，再求差，避免每帧截断导致音画逐渐错位。
        let elapsed = now.duration_since(*first.get_or_init(|| now)).as_millis() as u64;
        if let Some(s) = film.shots.last_mut() {
            s.ms = base + elapsed - last_ms;
        }
        if let Some(shot) =
            writer.store((w as u32, h as u32), buf, period.as_millis() as u64, false)?
        {
            used += shot.memory();
            cache.resize(cfg, used);
            ensure!(
                cfg.disk || used <= cfg.limit_mb * 1048576,
                "{} MB: {}",
                cfg.limit_mb,
                crate::tr(
                    "已达到帧内存上限，录制已停止。可以保存已有内容，或切换到硬盘缓存后续录。",
                    "Recording stopped at the frame memory limit. Save now or switch to disk storage to continue."
                )
            );
            encoder.warm(film, cfg);
            film.shots.push(shot);
            count.store(film.len(), Relaxed);
            last_ms = elapsed;
            base = 0;
        }
        next += period;
        let end = Instant::now();
        if next < end {
            next = end;
        }
        match rx.recv_timeout(next.saturating_duration_since(end)) {
            Err(RecvTimeoutError::Timeout) => {}
            _ => break,
        }
    }
    if let Some(start) = first.get()
        && let Some(s) = film.shots.last_mut()
    {
        s.ms = base
            + (start.elapsed().as_millis() as u64 - last_ms).max(period.as_millis().min(10) as u64);
    }
    encoder.warm(film, cfg);
    Ok(())
}
