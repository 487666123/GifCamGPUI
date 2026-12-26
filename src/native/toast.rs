use super::{Area, Handle, Surface};
use crate::tr;
use anyhow::{Result, ensure};
use std::{
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, PixmapMut, Stroke, Transform};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
};

const MOTION: Duration = Duration::from_millis(100);
const HOLD: Duration = Duration::from_secs(2);
const FRAME: Duration = Duration::from_millis(8);
// 间距按物理像素计算，入场也不覆盖任务栏。
const TASKBAR_GAP: i32 = 30;
const SHADOW_PAD: i32 = 4;
const RISE: f32 = 8.;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ToastMessage {
    Recorded,
    Saved,
    Copied,
    Failed,
    EncodingFailed,
    Skipped,
}

impl ToastMessage {
    pub fn text(self) -> &'static str {
        match self {
            Self::Recorded => tr("录制完成", "Recording complete"),
            Self::Saved => tr("保存成功", "File saved"),
            Self::Copied => tr("已复制到剪贴板", "Copied to clipboard"),
            Self::Failed => tr("复制失败，请重试", "Copy failed. Try again."),
            Self::EncodingFailed => tr("生成失败，未复制", "Encoding failed. Nothing copied."),
            Self::Skipped => tr(
                "剪贴板已更新，已跳过复制",
                "Clipboard changed. Copy skipped.",
            ),
        }
    }
}

// 整张卡片只绘制一次，动画帧只改变窗口位置和整体透明度。
pub(crate) struct Toast {
    hwnd: HWND,
    surface: Surface,
    bounds: Area,
    work: Area,
    message: ToastMessage,
    motion: bool,
    start_opacity: f32,
    start_offset: f32,
    enter: Instant,
    leave: Instant,
}

impl Drop for Toast {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }
}

impl Toast {
    pub fn play_chime() {
        use windows::{
            Win32::Media::Audio::{
                PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT, SND_NOSTOP, SND_SYSTEM,
            },
            core::PCWSTR,
        };
        // 静态 WAV 在异步播放期间始终有效。连续复制时让当前提示音播完，避免反复重启起音。
        static WAV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/copied.wav"));
        unsafe {
            let _ = PlaySoundW(
                PCWSTR(WAV.as_ptr().cast()),
                None,
                SND_MEMORY | SND_ASYNC | SND_NODEFAULT | SND_NOSTOP | SND_SYSTEM,
            );
        }
    }

    pub fn new(owner: Handle, message: ToastMessage) -> Result<Self> {
        let work = owner.work_area();
        let dpi = unsafe { GetDpiForWindow(owner.raw()) };
        let scale = dpi.max(96) as f32 / 96.;
        let mut motion = 1i32;
        unsafe {
            SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut motion).cast(), 0);
        }
        let surface = draw(message, scale)?;
        let (w, h) = surface.size();
        let bounds = Area {
            x: work.x + (work.w - w) / 2,
            // 从卡片底边计量，透明的阴影留白不计入间距。
            y: work.y + work.h - TASKBAR_GAP - h + SHADOW_PAD,
            w,
            h,
        };
        // 分层窗口配合 WS_EX_TRANSPARENT 让所有像素均穿透，显示时不激活窗口。
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST,
                windows_sys::w!("STATIC"),
                null(),
                WS_POPUP | WS_DISABLED,
                bounds.x,
                bounds.y,
                w,
                h,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        ensure!(!hwnd.is_null(), "{}", std::io::Error::last_os_error());
        let _ = Handle(hwnd as isize).exclude(true);
        let enter = Instant::now();
        let card = Self {
            hwnd,
            surface,
            bounds,
            work,
            message,
            motion: motion != 0,
            start_opacity: 0.,
            start_offset: RISE,
            enter,
            leave: enter + MOTION + HOLD,
        };
        card.present(0., RISE, 0)?;
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        Ok(card)
    }

    pub fn extend(&mut self, owner: Handle, message: ToastMessage) -> bool {
        let now = Instant::now();
        if self.message != message || self.work != owner.work_area() || now >= self.leave + MOTION {
            return false;
        }
        if now >= self.leave {
            // 淡出中再次收到同一条消息，从当前位置平滑回到停留状态。
            (self.start_opacity, self.start_offset) = self.exit_frame(now);
            self.enter = now;
        }
        self.leave = (self.enter + MOTION).max(now) + HOLD;
        true
    }

    fn exit_frame(&self, now: Instant) -> (f32, f32) {
        let t = (now - self.leave).as_secs_f32() / MOTION.as_secs_f32();
        (1. - t * t * (3. - 2. * t), -6. * t * t)
    }

    fn present(&self, opacity: f32, offset: f32, lift: i32) -> Result<()> {
        let mut bounds = self.bounds;
        bounds.y -= lift;
        if self.motion {
            bounds.y += offset.round() as i32;
        }
        self.surface
            .present_alpha(self.hwnd, bounds, (opacity * 255.).round() as u8)
    }

    // 按实际经过时间计算进度。入场快速上移后减速，退场轻微上移并加速淡出。
    pub fn advance(&self, lift: &mut i32) -> Option<Duration> {
        let now = Instant::now();
        if now >= self.leave + MOTION {
            return None;
        }
        let (opacity, offset, next) = if now < self.enter + MOTION {
            let t = (now - self.enter).as_secs_f32() / MOTION.as_secs_f32();
            let remaining = (1. - t).powi(3);
            (
                1. - (1. - self.start_opacity) * remaining,
                self.start_offset * remaining,
                FRAME.min(self.enter + MOTION - now),
            )
        } else if now < self.leave {
            (1., 0., self.leave - now)
        } else {
            let (alpha, dy) = self.exit_frame(now);
            (alpha, dy, FRAME.min(self.leave + MOTION - now))
        };
        self.present(opacity, offset, *lift).ok()?;
        *lift += self.bounds.h + 4;
        Some(next)
    }
}

fn draw(message: ToastMessage, scale: f32) -> Result<Surface> {
    let px = |value: f32| (value * scale).round() as i32;
    let text: Vec<u16> = message.text().encode_utf16().collect();
    // 在白底上渲染深色字形，按通道保留 ClearType 边缘。卡片圆角和动画透明度单独处理。
    let mut mask = Surface::new(px(384.), px(48.))?;
    mask.bytes_mut().fill(255);
    let mut size = SIZE::default();
    unsafe {
        let font = super::surface::ui_font(px(14.))?;
        let old = SelectObject(mask.dc, font);
        SetTextColor(mask.dc, 0x3b2618);
        SetBkMode(mask.dc, TRANSPARENT as i32);
        let len = text.len() as i32;
        let ok = GetTextExtentPoint32W(mask.dc, text.as_ptr(), len, &mut size) != 0
            && TextOutW(mask.dc, 0, 0, text.as_ptr(), len) != 0;
        SelectObject(mask.dc, old);
        DeleteObject(font);
        ensure!(ok, "{}", std::io::Error::last_os_error());
    }
    let (stride, rows) = mask.size();
    ensure!(size.cx <= stride && size.cy <= rows, "{}", message.text());
    let (w, h) = (size.cx + px(66.) + 2 * SHADOW_PAD, rows + 2 * SHADOW_PAD);
    let mut surface = Surface::new(w, h)?;
    let pixels = surface.bytes_mut();
    draw_background(pixels, w, h, scale);
    let glyphs = mask.bytes_mut();
    let (left, top) = (SHADOW_PAD + px(48.), (h - size.cy) / 2);
    for y in 0..size.cy {
        for x in 0..size.cx {
            let src = ((y * stride + x) * 4) as usize;
            let start = (((y + top) * w + x + left) * 4) as usize;
            for c in 0..3 {
                pixels[start + c] =
                    ((u16::from(pixels[start + c]) * u16::from(glyphs[src + c]) + 127) / 255) as u8;
            }
        }
    }
    if let Some(mut canvas) = PixmapMut::from_bytes(pixels, w as u32, h as u32) {
        draw_symbol(
            &mut canvas,
            message,
            scale,
            SHADOW_PAD as f32 + 28. * scale,
            h as f32 / 2.,
        );
    }
    Ok(surface)
}

fn draw_background(pixels: &mut [u8], w: i32, h: i32, scale: f32) {
    // 分层位图使用预乘 BGRA。光源在正上方，内边沿着圆角从顶面过渡到侧面和底面。
    const OUTER: [f32; 3] = [198., 179., 164.];
    const TOP: [f32; 3] = [255., 255., 255.];
    const SIDE: [f32; 3] = [255., 252., 249.];
    const BOTTOM: [f32; 3] = [246., 238., 232.];
    const FACE_TOP: [f32; 3] = [255., 253., 251.];
    const FACE_BOTTOM: [f32; 3] = [250., 245., 241.];
    let radius = 13. * scale;
    let outline = 1.;
    let half_w = (w - 2 * SHADOW_PAD) as f32 * 0.5;
    let half_h = (h - 2 * SHADOW_PAD) as f32 * 0.5;
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    for (row, line) in pixels.chunks_exact_mut(w as usize * 4).enumerate() {
        let y = row as f32 + 0.5 - h as f32 * 0.5;
        let dy = y.abs() - half_h + radius;
        let vertical = (0.5 + y / (2. * half_h)).clamp(0., 1.);
        let end = if y < 0. { TOP } else { BOTTOM };
        for (col, pixel) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = col as f32 + 0.5 - w as f32 * 0.5;
            let dx = x.abs() - half_w + radius;
            let arc = dx.max(0.).hypot(dy.max(0.));
            let edge = arc + dx.max(dy).min(0.) - radius;
            let coverage = |inset: f32| (0.5 - edge - inset).clamp(0., 1.);
            let (outer, inner, face) = (coverage(0.), coverage(outline), coverage(outline + 1.));
            let light = dy.max(0.) / arc.max(1.);
            for c in 0..3 {
                let rim = mix(SIDE[c], end[c], light);
                let fill = mix(FACE_TOP[c], FACE_BOTTOM[c], vertical);
                pixel[c] =
                    (OUTER[c] * (outer - inner) + rim * (inner - face) + fill * face).round() as u8;
            }
            // 外侧只留几像素的淡黑色阴影，越靠近下沿越明显。
            let shadow =
                (6. + 24. * vertical) * (1. - edge / SHADOW_PAD as f32).clamp(0., 1.).powi(2);
            pixel[3] = mix(shadow, 255., outer).round() as u8;
        }
    }
}

fn draw_symbol(canvas: &mut PixmapMut<'_>, message: ToastMessage, scale: f32, x: f32, y: f32) {
    let transform = Transform::from_row(scale, 0., 0., scale, x, y);
    let mut paint = Paint::default();
    // 分层位图使用 BGRA 顺序。
    let [b, g, r] = match message {
        ToastMessage::Recorded | ToastMessage::Copied | ToastMessage::Saved => [96, 143, 15],
        ToastMessage::Skipped => [220, 118, 39],
        _ => [75, 55, 208],
    };
    paint.set_color_rgba8(b, g, r, 255);
    let circle = PathBuilder::from_circle(0., 0., 10.).unwrap();
    canvas.fill_path(&circle, &paint, FillRule::Winding, transform, None);
    paint.set_color_rgba8(255, 255, 255, 255);
    let mut symbol = PathBuilder::new();
    match message {
        ToastMessage::Recorded | ToastMessage::Copied | ToastMessage::Saved => {
            symbol.move_to(-4.3, 0.);
            symbol.line_to(-1.2, 3.1);
            symbol.line_to(4.5, -3.);
        }
        ToastMessage::Skipped => {
            symbol.move_to(-4., 0.);
            symbol.line_to(4., 0.);
        }
        _ => {
            symbol.move_to(0., -4.5);
            symbol.line_to(0., 1.);
            symbol.move_to(0., 4.);
            symbol.line_to(0., 4.2);
        }
    }
    let stroke = Stroke {
        width: 2.,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    canvas.stroke_path(&symbol.finish().unwrap(), &paint, &stroke, transform, None);
}
