use super::wgc::{Capture, Target};
use crate::{
    native::{Area, Surface},
    settings::Settings,
};
use anyhow::Result;
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::POINT,
    Graphics::Gdi::{
        GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint,
    },
    System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
};

// 选区左上角可能是负坐标。只有整个选区都在同一显示器上才能裁剪其纹理。
fn monitor(a: Area, fps: u32) -> Option<(HMONITOR, Area)> {
    let handle = unsafe { MonitorFromPoint(POINT { x: a.x, y: a.y }, MONITOR_DEFAULTTONULL) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if handle.is_invalid() || !unsafe { GetMonitorInfoW(handle, &mut info) }.as_bool() {
        return None;
    }
    let r = info.rcMonitor;
    if a.x < r.left
        || a.y < r.top
        || a.x.checked_add(a.w)? > r.right
        || a.y.checked_add(a.h)? > r.bottom
    {
        return None;
    }
    let bounds = Area {
        x: r.left,
        y: r.top,
        w: r.right - r.left,
        h: r.bottom - r.top,
    };
    // 小选区低帧率时，避免常驻整张显示器的帧池。
    (a == bounds || fps >= 60 || i64::from(a.w) * i64::from(a.h) >= 1280 * 720)
        .then_some((handle, bounds))
}

// WGC 的 SystemRelativeTime 与性能计数器同源，单位为 100 纳秒。
fn timestamp() -> windows::core::Result<i64> {
    let (mut counter, mut frequency) = (0, 0);
    unsafe {
        QueryPerformanceFrequency(&mut frequency)?;
        QueryPerformanceCounter(&mut counter)?;
    }
    Ok((i128::from(counter) * 10_000_000 / i128::from(frequency)) as i64)
}

#[derive(Default)]
pub(super) struct ScreenCapture {
    gdi: Surface,
    region: Option<Area>,
    moved_at: Option<Instant>,
    monitor: Option<(HMONITOR, Area)>,
    capture: Option<Capture>,
    last_sample: Option<Instant>,
    gdi_time: i64,
}

impl ScreenCapture {
    pub(super) fn grab(&mut self, region: Area, cfg: &Settings) -> Result<Option<&[u8]>> {
        // 移动或缩放录制框时用同步抓取，避免把旧帧中的边框裁进新选区。
        if self.region.replace(region).is_some_and(|old| old != region) {
            self.moved_at = Some(Instant::now());
        }
        let current = if self
            .moved_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(200))
        {
            None
        } else {
            monitor(region, cfg.capture_fps())
        };
        if self.monitor != current {
            self.capture = None;
            self.monitor = current;
            self.last_sample = None;
            self.gdi_time = 0;
            if let Some((handle, bounds)) = current {
                // WGC 和 GDI 均沿用启动录制前设置的 WDA_EXCLUDEFROMCAPTURE。
                self.capture = Capture::start(
                    Target::Monitor {
                        handle,
                        bounds,
                        region,
                    },
                    cfg.cursor,
                    cfg.capture_fps(),
                )
                .ok();
            }
        }

        if let Some(capture) = &mut self.capture {
            match capture.grab(self.gdi_time) {
                Ok(Some(_)) => {
                    self.last_sample = Some(Instant::now());
                    self.gdi_time = 0;
                    return Ok(self.capture.as_ref().map(Capture::pixels));
                }
                Ok(None) => {
                    // 首帧直接用 GDI 补齐。静止时定期兜底，避免高帧率空轮询反复拷贝整屏。
                    if self
                        .last_sample
                        .is_some_and(|t| t.elapsed() < Duration::from_millis(100))
                    {
                        return Ok(None);
                    }
                }
                // 设备丢失或系统不支持时，同一显示器上不逐帧重试初始化。
                Err(_) => self.capture = None,
            }
        }
        let pixels = self.gdi.grab(region, cfg.cursor)?;
        if self.capture.is_some() {
            self.last_sample = Some(Instant::now());
            // 丢弃晚于 GDI 到达、但实际采样更早的异步帧。
            match timestamp() {
                Ok(time) => self.gdi_time = time,
                Err(_) => self.capture = None,
            }
        }
        Ok(Some(pixels))
    }
}
