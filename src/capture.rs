mod window;

use crate::{
    encode,
    frames::{Film, Shot, memory},
    native::{Area, Handle, TargetWindow},
    settings::Settings,
};
use anyhow::{Context, Result, ensure};
use image::RgbaImage;
use std::{
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};

#[derive(Clone, Copy, PartialEq)]
pub enum CaptureMode {
    Region,
    FullScreen,
    Window(TargetWindow),
}

// 直接让 GDI 写入自顶向下的 DIB，尺寸不变时复用设备上下文与位图。
#[derive(Default)]
struct Surface {
    screen: HDC,
    dc: HDC,
    bitmap: HBITMAP,
    original: HGDIOBJ,
    ptr: *mut u8,
    w: i32,
    h: i32,
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if !self.original.is_null() {
                SelectObject(self.dc, self.original);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
            if !self.screen.is_null() {
                ReleaseDC(null_mut(), self.screen);
            }
        }
    }
}

impl Surface {
    fn new(w: i32, h: i32) -> Result<Self> {
        ensure!(
            w > 0 && h > 0 && w <= 65535 && h <= 65535 && (w as i64 * h as i64) <= 100_000_000,
            "{}",
            crate::tr("录制区域尺寸无效", "Invalid capture dimensions")
        );
        let mut s = Self {
            w,
            h,
            ..Default::default()
        };
        unsafe {
            s.screen = GetDC(null_mut());
            ensure!(
                !s.screen.is_null(),
                "{}",
                crate::tr("无法访问屏幕", "Cannot access the screen")
            );
            s.dc = CreateCompatibleDC(s.screen);
            ensure!(
                !s.dc.is_null(),
                "{}",
                crate::tr("无法创建设备上下文", "Cannot create a device context")
            );
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut ptr = null_mut();
            s.bitmap = CreateDIBSection(s.screen, &info, DIB_RGB_COLORS, &mut ptr, null_mut(), 0);
            ensure!(
                !s.bitmap.is_null() && !ptr.is_null(),
                "{}",
                crate::tr("分配录制缓冲区失败", "Cannot allocate capture buffer")
            );
            s.original = SelectObject(s.dc, s.bitmap);
            ensure!(
                !s.original.is_null(),
                "{}",
                crate::tr("选择录制位图失败", "Cannot select capture bitmap")
            );
            s.ptr = ptr.cast();
        }
        Ok(s)
    }
    fn grab(&mut self, a: Area, cursor: bool) -> Result<&[u8]> {
        ensure!(
            a.w > 0 && a.h > 0,
            "{}",
            crate::tr("请扩大录制区域", "Enlarge the capture area")
        );
        if self.w != a.w || self.h != a.h {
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
            GdiFlush();
            let buf = std::slice::from_raw_parts_mut(self.ptr, a.w as usize * a.h as usize * 4);
            // BI_RGB 不保证第四个字节有效，统一为不透明再比较。
            for p in buf.as_chunks_mut::<4>().0 {
                p[3] = 255;
            }
            Ok(buf)
        }
    }
}

pub struct Recording {
    pub started: Instant,
    pub count: Arc<AtomicUsize>,
    stop: mpsc::Sender<()>,
    pub result: mpsc::Receiver<(Film, Result<()>)>,
}

impl Recording {
    pub fn start(
        hwnd: Handle,
        mode: CaptureMode,
        cfg: Settings,
        mut film: Film,
        cache: encode::FrameCache,
    ) -> Result<Self> {
        let (stop, rx) = mpsc::channel();
        let (tx, result) = mpsc::channel();
        let count = Arc::new(AtomicUsize::new(film.len()));
        let meter = count.clone();
        let started = Instant::now();
        thread::Builder::new()
            .name("capture".into())
            .spawn(move || {
                let res = record(hwnd, mode, &cfg, &mut film, &meter, rx, cache);
                let _ = tx.send((film, res));
            })?;
        Ok(Self {
            started,
            count,
            stop,
            result,
        })
    }
    pub fn stop(&mut self) {
        let _ = self.stop.send(());
    }
}

fn record(
    hwnd: Handle,
    mode: CaptureMode,
    cfg: &Settings,
    film: &mut Film,
    count: &AtomicUsize,
    rx: mpsc::Receiver<()>,
    cache: encode::FrameCache,
) -> Result<()> {
    let period = Duration::from_secs_f64(1. / cfg.fps[cfg.rate] as f64);
    let mut surface = Surface::default();
    let screen = (mode == CaptureMode::FullScreen).then(|| hwnd.screen());
    let mut window = match mode {
        CaptureMode::Window(target) => Some((
            target,
            window::WindowCapture::start(target, cfg.cursor)
                .context(crate::tr("无法启动窗口录制", "Cannot start window capture"))?,
        )),
        _ => None,
    };
    let mut encoder = encode::PreEncoder::new(film, cache.clone());
    let mut used = memory(film);
    let mut previous = film.last().map(Shot::pixels).transpose()?;
    let mut next = Instant::now();
    let mut last = next;
    let mut received = false;
    let mut base = film.last().map_or(0, |f| f.ms);
    loop {
        if hwnd.minimized() && mode == CaptureMode::Region {
            break;
        }
        let now = Instant::now();
        let (w, h, buf) = if let Some((target, capture)) = &mut window {
            if !target.available() {
                break;
            }
            let Some(sample) = capture.grab()? else {
                ensure!(
                    received || last.elapsed() < Duration::from_secs(5),
                    "{}",
                    crate::tr(
                        "未收到窗口画面，请还原或重新选择窗口。",
                        "No frames received. Restore or reselect the window."
                    )
                );
                if !matches!(
                    rx.recv_timeout(if received {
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
            let a = screen.unwrap_or_else(|| hwnd.area());
            (a.w, a.h, surface.grab(a, cfg.cursor)?)
        };
        received = true;
        if let Some(s) = film.last_mut() {
            s.ms = base + now.duration_since(last).as_millis() as u64;
        }
        if !previous
            .as_ref()
            .is_some_and(|p| p.width() == w as u32 && p.as_raw() == buf)
        {
            used += buf.len();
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
            let image = RgbaImage::from_raw(w as u32, h as u32, buf.to_vec())
                .context(crate::tr("像素大小不匹配", "Pixel buffer size mismatch"))?;
            let image = Arc::new(image);
            let shot = Shot::new(image.clone(), period.as_millis() as u64, cfg.disk, false)?;
            previous = Some(image);
            encoder.warm(film, cfg);
            film.push(shot);
            count.store(film.len(), Relaxed);
            last = now;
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
    if received && let Some(s) = film.last_mut() {
        s.ms = base + last.elapsed().as_millis().max(10) as u64;
    }
    encoder.warm(film, cfg);
    Ok(())
}
