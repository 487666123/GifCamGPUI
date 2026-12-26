use super::{Area, Handle, Surface, TargetWindow};
use anyhow::{Result, ensure};
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
    rc::Rc,
};
use tiny_skia::{LineCap, Paint, PathBuilder, PixmapMut, Stroke, Transform};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::SystemServices::{MK_CONTROL, SS_NOTIFY},
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::*,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

// 边线在录制区外，始终为两个物理像素，只有操作热区随 DPI 缩放。
pub(super) const WIDTH: i32 = 2;
pub(super) const BLUE: [u8; 4] = [255, 119, 22, 255];
// 与蓝色边框同色，约 8% 不透明度，分层窗口使用预乘 BGRA。
const EDIT_FILL: [u8; 4] = [20, 9, 2, 20];
const RED: [u8; 4] = [68, 38, 255, 255];
const STYLE: u32 = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_LAYERED;

// 每轴 -1 表示起边，1 表示终边，0 表示不缩放；两轴都为 0 时平移。
type Direction = (i32, i32);

fn padding(grip: i32) -> i32 {
    (grip * 8).max(WIDTH)
}

#[derive(Clone, Copy, PartialEq)]
struct CloseButton {
    x: i32,
    y: i32,
    radius: i32,
    hover: bool,
}

impl CloseButton {
    fn contains(self, p: POINT) -> bool {
        (p.x - self.x).abs() <= self.radius
            && (p.y - self.y).abs() <= self.radius
            && (p.x - self.x).pow(2) + (p.y - self.y).pow(2) <= self.radius.pow(2)
    }

    fn nearest(a: Area, grip: i32) -> Option<Self> {
        let mut p = POINT::default();
        if grip == 0 || unsafe { GetCursorPos(&mut p) } == 0 {
            return None;
        }
        let (cx, cy) = (a.x + a.w / 2, a.y + a.h / 2);
        let radius = grip * 5 / 2;
        let internal = (a.x..a.x + a.w).contains(&p.x) && (a.y..a.y + a.h).contains(&p.y);
        // 框内的按钮向中心收进，短边较小时最多移到中线。
        let offset = |length: i32| {
            if internal {
                -(grip * 5).min(length / 2)
            } else {
                grip * 5
            }
        };
        let (dx, dy) = (offset(a.w), offset(a.h));
        // 比较到四条边的有向距离，跳过落在屏幕外的中心点。
        let (_, x, y) = [
            (p.y - a.y, cx, a.y - dy),
            (p.x - a.x, a.x - dx, cy),
            (a.x + a.w - 1 - p.x, a.x + a.w + dx, cy),
            (a.y + a.h - 1 - p.y, cx, a.y + a.h + dy),
        ]
        .into_iter()
        .filter(|&(_, x, y)| {
            let monitor = unsafe {
                windows_sys::Win32::Graphics::Gdi::MonitorFromPoint(
                    POINT { x, y },
                    windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTONULL,
                )
            };
            !monitor.is_null()
        })
        .min_by_key(|&(distance, _, _)| distance)?;
        let mut button = Self {
            x,
            y,
            radius,
            hover: false,
        };
        button.hover = button.contains(p);
        Some(button)
    }
}

fn set_cursor(direction: Direction) {
    let cursor = match direction {
        (0, 0) => IDC_SIZEALL,
        (_, 0) => IDC_SIZEWE,
        (0, _) => IDC_SIZENS,
        (x, y) if x == y => IDC_SIZENWSE,
        _ => IDC_SIZENESW,
    };
    unsafe {
        SetCursor(LoadCursorW(null_mut(), cursor));
    }
}

#[derive(Clone, Copy)]
struct Drag {
    start: POINT,
    area: Area,
    hit: Direction,
}

impl Drag {
    fn moved(self, p: POINT) -> (Area, Direction) {
        let a = self.area;
        let (dx, dy) = (p.x - self.start.x, p.y - self.start.y);
        let screen = super::desktop();
        let axis = |pos: i32, len: i32, delta: i32, side: i32, min: i32, max: i32| {
            if self.hit == (0, 0) {
                return ((pos + delta).min(max - len).max(min), len, 0);
            }
            if side == 0 {
                return (pos, len, 0);
            }
            // 始终从按下时的两端计算，跨过固定边后只翻转当前轴，保留抓取偏移。
            let (fixed, moving) = if side < 0 {
                (pos + len, pos)
            } else {
                (pos, pos + len)
            };
            let end = (moving + delta).clamp(min, max);
            let left = end < fixed || (end == fixed && side < 0);
            if (left && fixed - min >= 8) || max - fixed < 8 {
                let start = end.min(fixed - 8);
                (start, fixed - start, -1)
            } else {
                (fixed, (end - fixed).max(8), 1)
            }
        };
        let (x, w, horizontal) = axis(a.x, a.w, dx, self.hit.0, screen.x, screen.x + screen.w);
        let (y, h, vertical) = axis(a.y, a.h, dy, self.hit.1, screen.y, screen.y + screen.h);
        (Area { x, y, w, h }, (horizontal, vertical))
    }
}

struct Input {
    area: Cell<Area>,
    following: bool,
    resized: Cell<bool>,
    grip: Cell<i32>,
    drag: Cell<Option<Drag>>,
    released: Cell<Option<POINT>>,
    close: Cell<Option<CloseButton>>,
    pressed: Cell<bool>,
    closed: Cell<bool>,
}

impl Input {
    // 指定窗口只需一圈纯色边线。用系统窗口区域挖空内部，缩放时无需生成整窗位图。
    fn fit_target(&self, hwnd: HWND, area: Area) -> bool {
        if area.w <= 0 || area.h <= 0 {
            return false;
        }
        let old = self.area.get();
        if (area.w, area.h) == (old.w, old.h) {
            return area == old || self.move_to(hwnd, area).is_ok();
        }
        let (w, h) = (area.w + WIDTH * 2, area.h + WIDTH * 2);
        let shape = super::WindowShape {
            client: Area { x: 0, y: 0, w, h },
            hole: Some(Area {
                x: WIDTH,
                y: WIDTH,
                w: area.w,
                h: area.h,
            }),
            radius: WIDTH * 2,
        };
        if !super::set_region(hwnd, shape) {
            return false;
        }
        unsafe {
            if SetWindowPos(
                hwnd,
                null_mut(),
                area.x - WIDTH,
                area.y - WIDTH,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOCOPYBITS,
            ) == 0
            {
                return false;
            }
            RedrawWindow(hwnd, null(), null_mut(), RDW_INVALIDATE | RDW_UPDATENOW);
        }
        self.area.set(area);
        self.resized.set(true);
        true
    }

    fn move_to(&self, hwnd: HWND, area: Area) -> Result<()> {
        let pad = padding(self.grip.get());
        unsafe {
            ensure!(
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    area.x - pad,
                    area.y - pad,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE
                ) != 0,
                "{}",
                std::io::Error::last_os_error()
            );
        }
        self.area.set(area);
        Ok(())
    }

    fn hit(&self, p: POINT) -> Direction {
        let a = self.area.get();
        let grip = self.grip.get();
        let x = p.x - a.x;
        let y = p.y - a.y;
        // 框内默认平移。小选区隐藏手柄后，只在边线和外侧保留缩放热区。
        let inside = if show_handles(a, grip) { grip } else { 0 };
        let dx = x.min(a.w - 1 - x);
        let dy = y.min(a.h - 1 - y);
        // 四角不绘制手柄，仍保留沿相邻两边延伸的对角缩放热区。
        let reach = (35. * handle_scale(grip)).ceil() as i32 - WIDTH / 2;
        let corner = inside > 0 && dx.min(dy) < inside && dx.max(dy) < reach;
        let edge = |pos: i32, len: i32, distance: i32| {
            if !corner && distance >= inside {
                0
            } else if pos < len / 2 {
                -1
            } else {
                1
            }
        };
        (edge(x, a.w, dx), edge(y, a.h, dy))
    }
}

pub struct SelectionBorder {
    hwnd: HWND,
    close_hwnd: HWND,
    input: Rc<Input>,
    recording: bool,
    buffer: Surface,
    hook: HWINEVENTHOOK,
}

#[derive(Clone)]
struct Follow {
    hook: HWINEVENTHOOK,
    target: TargetWindow,
    hwnd: HWND,
    input: Rc<Input>,
}

// 同一时刻只有一个待机框。进程外事件在注册线程的消息循环中回调。
thread_local! {
    static FOLLOW: RefCell<Option<Follow>> = const { RefCell::new(None) };
}

fn inside(bounds: Area) -> Area {
    Area {
        x: bounds.x + WIDTH,
        y: bounds.y + WIDTH,
        w: bounds.w - 2 * WIDTH,
        h: bounds.h - 2 * WIDTH,
    }
}

unsafe extern "system" fn location_changed(
    hook: HWINEVENTHOOK,
    _: u32,
    source: HWND,
    object: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    if object != OBJID_WINDOW || child != CHILDID_SELF as i32 {
        return;
    }
    let Some(follow) = FOLLOW.with_borrow(Clone::clone) else {
        return;
    };
    if follow.hook != hook || follow.target.hwnd().0 != source || !follow.target.available() {
        return;
    }
    let area = inside(follow.target.bounds());
    follow.input.fit_target(follow.hwnd, area);
}

impl SelectionBorder {
    // 窗口待机框始终穿透，画在可见边界内侧，最大化时四边也不会落在屏幕外。
    pub fn follow(
        slot: &mut Option<Self>,
        target: TargetWindow,
        toolbar: Handle,
        editable: bool,
    ) -> bool {
        let had_border = slot.is_some();
        let bounds = if target.available() && !target.cloaked() {
            target.bounds()
        } else {
            Area::default()
        };
        let area = inside(bounds);
        if area.w <= 0 || area.h <= 0 {
            *slot = None;
        } else {
            if let Some(border) = slot {
                if !border.input.fit_target(border.hwnd, area) {
                    *slot = None;
                }
            } else {
                *slot = Self::create(area, false, toolbar, true);
                if let Some(border) = slot {
                    border.hook = unsafe {
                        SetWinEventHook(
                            EVENT_OBJECT_LOCATIONCHANGE,
                            EVENT_OBJECT_LOCATIONCHANGE,
                            null_mut(),
                            Some(location_changed),
                            target.pid,
                            0,
                            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                        )
                    };
                    if !border.hook.is_null() {
                        FOLLOW.set(Some(Follow {
                            hook: border.hook,
                            target,
                            hwnd: border.hwnd,
                            input: border.input.clone(),
                        }));
                    }
                }
            }
            if let Some(border) = slot {
                // 紧贴目标的层级，其他窗口遮挡目标时也同时遮挡蓝框。
                unsafe {
                    let above = GetWindow(target.hwnd().0, GW_HWNDPREV);
                    if above != border.hwnd {
                        SetWindowPos(
                            border.hwnd,
                            above,
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                        );
                    }
                }
                border.update_window_close(bounds, editable);
            }
        }
        // 即使事件回调已完成缩放，悬浮条也需要刷新一次尺寸。
        slot.as_ref()
            .is_some_and(|b| b.input.resized.replace(false))
            || had_border != slot.is_some()
    }

    // 窗口模式的蓝框保持穿透，只有独立的圆形按钮接收鼠标。
    fn update_window_close(&mut self, bounds: Area, editable: bool) {
        let grip = self.active_grip(editable);
        let button = CloseButton::nearest(bounds, grip);
        unsafe {
            if self.input.pressed.get() && grip > 0 && GetCapture() == self.close_hwnd {
                return;
            }
            self.input.pressed.set(false);
            let Some(button) = button else {
                if self.input.close.take().is_some() {
                    if GetCapture() == self.close_hwnd {
                        ReleaseCapture();
                    }
                    ShowWindow(self.close_hwnd, SW_HIDE);
                }
                return;
            };
            if self.close_hwnd.is_null() {
                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                    windows_sys::w!("STATIC"),
                    null(),
                    WS_POPUP | SS_NOTIFY,
                    button.x,
                    button.y,
                    1,
                    1,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null(),
                );
                if hwnd.is_null() {
                    return;
                }
                if SetWindowSubclass(hwnd, Some(border_proc), 2, Rc::as_ptr(&self.input) as usize)
                    == 0
                {
                    DestroyWindow(hwnd);
                    return;
                }
                self.close_hwnd = hwnd;
            }
            let changed = self.input.close.get() != Some(button);
            if changed {
                let half = grip * 3;
                let side = half * 2;
                let Ok(mut surface) = Surface::new(side, side) else {
                    return;
                };
                let pixels = surface.bytes_mut();
                pixels.fill(0);
                let Some(mut canvas) = PixmapMut::from_bytes(pixels, side as u32, side as u32)
                else {
                    return;
                };
                draw_close(&mut canvas, button, half as f32, half as f32, grip);
                let rect = Area {
                    x: button.x - half,
                    y: button.y - half,
                    w: side,
                    h: side,
                };
                if surface.present(self.close_hwnd, rect).is_err() {
                    return;
                }
                self.input.close.set(Some(button));
            }
            let above = GetWindow(self.hwnd, GW_HWNDPREV);
            if above != self.close_hwnd {
                SetWindowPos(
                    self.close_hwnd,
                    above,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            } else if IsWindowVisible(self.close_hwnd) == 0 {
                ShowWindow(self.close_hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }

    pub fn new(area: Area, recording: bool, toolbar: Handle) -> Option<Self> {
        Self::create(area, recording, toolbar, false)
    }

    fn create(area: Area, recording: bool, toolbar: Handle, following: bool) -> Option<Self> {
        unsafe {
            let hwnd = CreateWindowExW(
                STYLE | WS_EX_TRANSPARENT,
                windows_sys::w!("STATIC"),
                null(),
                WS_POPUP | SS_NOTIFY,
                area.x,
                area.y,
                area.w,
                area.h,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            if hwnd.is_null() {
                return None;
            }
            let mut border = Self {
                hwnd,
                close_hwnd: null_mut(),
                input: Rc::new(Input {
                    area: Cell::new(if following { Area::default() } else { area }),
                    following,
                    resized: Cell::new(false),
                    grip: Cell::new(0),
                    drag: Cell::new(None),
                    released: Cell::new(None),
                    close: Cell::new(None),
                    pressed: Cell::new(false),
                    closed: Cell::new(false),
                }),
                recording,
                buffer: Surface::default(),
                hook: null_mut(),
            };
            // 子类通过 Cell 传递拖动起止点。销毁窗口前撤销子类，随后再释放状态。
            if SetWindowSubclass(
                hwnd,
                Some(border_proc),
                1,
                Rc::as_ptr(&border.input) as usize,
            ) == 0
            {
                return None;
            }
            if following {
                if SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) == 0
                    || !border.input.fit_target(hwnd, area)
                {
                    return None;
                }
            } else {
                border.paint(area, 0, recording).ok()?;
            }
            if SetWindowPos(
                hwnd,
                toolbar.raw(),
                0,
                0,
                0,
                0,
                SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            ) == 0
            {
                return None;
            }
            Some(border)
        }
    }

    pub fn area(&self) -> Area {
        self.input.area.get()
    }

    pub fn dragging(&self) -> bool {
        self.input.drag.get().is_some()
    }

    pub fn close_requested(&self) -> bool {
        self.input.closed.replace(false)
    }

    fn active_grip(&self, editable: bool) -> i32 {
        if editable && (self.dragging() || unsafe { GetAsyncKeyState(VK_CONTROL as i32) < 0 }) {
            (unsafe { GetDpiForWindow(self.hwnd) } as i32 * 6 / 96).max(WIDTH)
        } else {
            0
        }
    }

    fn release(&self) {
        self.input.pressed.set(false);
        self.input.drag.set(None);
        self.input.released.set(None);
        unsafe {
            if GetCapture() == self.hwnd {
                ReleaseCapture();
            }
        }
    }

    pub fn update(&mut self, recording: bool, editable: bool) -> Result<()> {
        let editable = editable && !recording;
        let old_grip = self.input.grip.get();
        let mut area = self.area();
        if let Some(drag) = self.input.drag.get() {
            let released = self.input.released.get();
            let finished = !editable
                || released.is_some()
                || unsafe { GetAsyncKeyState(VK_LBUTTON as i32) >= 0 };
            let mut p = released.unwrap_or_default();
            if released.is_some() || unsafe { GetCursorPos(&mut p) } != 0 {
                let (updated, direction) = drag.moved(p);
                area = updated;
                if !finished {
                    set_cursor(direction);
                }
            }
            if finished {
                self.release();
            }
        }
        // 拖动开始后由鼠标左键维持调整模式，处理完抬键坐标再决定是否恢复穿透。
        let grip = self.active_grip(editable);
        if self.input.pressed.get() && (grip == 0 || unsafe { GetCapture() } != self.hwnd) {
            self.release();
        }
        let close = if self.dragging() {
            None
        } else if self.input.pressed.get() {
            self.input.close.get()
        } else {
            CloseButton::nearest(area, grip)
        };
        let changed = self.input.close.get() != close;
        if changed || grip != old_grip || recording != self.recording || area != self.area() {
            if changed {
                self.input.close.set(close);
                self.redraw(area, grip, recording)?;
            } else {
                self.paint(area, grip, recording)?;
            }
            if recording && old_grip > 0 {
                // 等待桌面合成器移除浅蓝底色和手柄，再交由 GDI 抓取首帧。
                unsafe {
                    windows::Win32::Graphics::Dwm::DwmFlush()?;
                }
            }
        }
        Ok(())
    }

    fn paint(&mut self, area: Area, grip: i32, recording: bool) -> Result<()> {
        let prev = self.area();
        if grip == self.input.grip.get()
            && self.input.close.get().is_none()
            && recording == self.recording
            && area != prev
            && (area.w, area.h) == (prev.w, prev.h)
        {
            // 平移不改变位图，直接复用系统已合成的窗口内容。
            return self.input.move_to(self.hwnd, area);
        }
        self.redraw(area, grip, recording)
    }

    fn redraw(&mut self, area: Area, grip: i32, recording: bool) -> Result<()> {
        let pad = padding(grip);
        let bounds = Area {
            x: area.x - pad,
            y: area.y - pad,
            w: area.w + pad * 2,
            h: area.h + pad * 2,
        };
        let (w, h) = self.buffer.size();
        if w < bounds.w || h < bounds.h {
            let capacity = |n: i32| if grip == 0 { n } else { (n + 127) & !127 };
            self.buffer = Surface::new(capacity(bounds.w), capacity(bounds.h))?;
        }
        draw(
            &mut self.buffer,
            area,
            grip,
            recording,
            if grip > 0 {
                self.input.close.get()
            } else {
                None
            },
        );
        self.buffer.present(self.hwnd, bounds)?;
        if (grip == 0) != (self.input.grip.get() == 0) {
            unsafe {
                let style = GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32;
                let style = if grip == 0 {
                    style | WS_EX_TRANSPARENT
                } else {
                    style & !WS_EX_TRANSPARENT
                };
                SetWindowLongW(self.hwnd, GWL_EXSTYLE, style as i32);
            }
        }
        self.input.area.set(area);
        self.input.grip.set(grip);
        self.recording = recording;
        if grip == 0 {
            self.buffer = Surface::default();
        }
        Ok(())
    }
}

impl Drop for SelectionBorder {
    fn drop(&mut self) {
        if !self.hook.is_null() {
            FOLLOW.set(None);
            unsafe {
                UnhookWinEvent(self.hook);
            }
        }
        self.release();
        unsafe {
            if !self.close_hwnd.is_null() {
                RemoveWindowSubclass(self.close_hwnd, Some(border_proc), 2);
                DestroyWindow(self.close_hwnd);
            }
            RemoveWindowSubclass(self.hwnd, Some(border_proc), 1);
            DestroyWindow(self.hwnd);
        }
    }
}

// 短边不足 120 个逻辑像素时直接隐藏整组手柄，保留框内拖动空间。
fn show_handles(area: Area, grip: i32) -> bool {
    area.w.min(area.h) >= grip * 20
}

// 手柄只跟随屏幕 DPI 缩放。
fn handle_scale(grip: i32) -> f32 {
    grip as f32 / 6.
}

fn draw(surface: &mut Surface, area: Area, grip: i32, recording: bool, close: Option<CloseButton>) {
    let (stride, rows) = surface.size();
    let stride = stride as usize;
    let bytes = surface.bytes_mut();
    let pixels = bytes.as_chunks_mut::<4>().0;
    let pad = padding(grip) as usize;
    let (w, h) = (area.w as usize, area.h as usize);
    let color = if recording { RED } else { BLUE };
    let left = pad - WIDTH as usize;
    let right = pad + w + WIDTH as usize;
    // 框内浅蓝表示可拖动，框外缩放热区只保留接收鼠标所需的最低透明度。
    let fill = if grip > 0 { EDIT_FILL } else { [0; 4] };
    // 关闭按钮周围完全透明，只有原有的窄边缩放热区接收鼠标。
    let margin = pad - grip.max(WIDTH) as usize;
    for y in 0..h + 2 * pad {
        let row = &mut pixels[y * stride..y * stride + w + 2 * pad];
        if y < margin || y >= h + 2 * pad - margin {
            row.fill([0; 4]);
            continue;
        }
        row[..margin].fill([0; 4]);
        row[right..].fill([0; 4]);
        if y < left || y >= h + 2 * pad - left {
            row[margin..w + 2 * pad - margin].fill([1; 4]);
            continue;
        }
        row[margin..left].fill([1; 4]);
        row[right..w + 2 * pad - margin].fill([1; 4]);
        if y < pad || y >= pad + h {
            row[left..right].fill(color);
        } else {
            row[left..pad].fill(color);
            row[pad..pad + w].fill(fill);
            row[pad + w..right].fill(color);
        }
    }
    // 只在外沿收圆，录制范围内的像素保持透明，避免红线进入成品。
    let radius = WIDTH as usize * 2;
    for y in 0..radius {
        for x in 0..radius {
            let distance = |n: usize| (radius - n) as f32 - 0.5;
            let coverage = (radius as f32 + 0.5 - distance(x).hypot(distance(y))).clamp(0., 1.);
            if coverage < 1. {
                let mut pixel = color.map(|v| (v as f32 * coverage).round() as u8);
                if grip > 0 {
                    pixel[3] = pixel[3].max(1);
                }
                for row in [left + y, h + 2 * pad - left - 1 - y] {
                    for col in [left + x, right - 1 - x] {
                        pixels[row * stride + col] = pixel;
                    }
                }
            }
        }
    }
    if grip > 0
        && let Some(mut canvas) = PixmapMut::from_bytes(bytes, stride as u32, rows as u32)
    {
        if show_handles(area, grip) {
            draw_handles(&mut canvas, area, grip);
        }
        if let Some(button) = close {
            let x = (button.x - area.x + padding(grip)) as f32;
            let y = (button.y - area.y + padding(grip)) as f32;
            draw_close(&mut canvas, button, x, y, grip);
        }
    }
}

fn draw_handles(canvas: &mut PixmapMut<'_>, area: Area, grip: i32) {
    // 直接在预乘 BGRA 位图上抗锯齿绘制，颜色分量按位图的字节顺序传入。
    let mut blue = Paint::default();
    blue.set_color_rgba8(BLUE[0], BLUE[1], BLUE[2], BLUE[3]);
    let mut white = Paint::default();
    white.set_color_rgba8(255, 255, 255, 255);
    let transform = Transform::identity();
    let (w, h) = (area.w as f32, area.h as f32);
    let pad = padding(grip) as f32;
    let (cx, cy) = (pad + w / 2., pad + h / 2.);
    let edge = pad - WIDTH as f32 / 2.;
    let right = cx * 2. - edge;
    let bottom = cy * 2. - edge;
    // 两端圆帽合计一个线宽，中心线取三个线宽，含白边的外轮廓为 4:1。
    let scale = handle_scale(grip);
    let thickness = 8. * scale;
    let mut bars = PathBuilder::new();
    let half = thickness * 1.5;
    for y in [edge, bottom] {
        bars.move_to(cx - half, y);
        bars.line_to(cx + half, y);
    }
    for x in [edge, right] {
        bars.move_to(x, cy - half);
        bars.line_to(x, cy + half);
    }
    let bars = bars.finish().unwrap();
    for (paint, inset) in [(&white, 0.), (&blue, scale.max(1.))] {
        let stroke = Stroke {
            width: thickness - 2. * inset,
            line_cap: LineCap::Round,
            ..Default::default()
        };
        canvas.stroke_path(&bars, paint, &stroke, transform, None);
    }
}

fn draw_close(canvas: &mut PixmapMut<'_>, button: CloseButton, x: f32, y: f32, grip: i32) {
    let scale = handle_scale(grip);
    let r = button.radius as f32;
    let mut paint = Paint::default();
    let fill = if button.hover {
        [79, 49, 228, 255]
    } else {
        [55, 41, 29, 248]
    };
    // 深色圆底、细白边和圆头叉号，悬停时变红。
    for (radius, [b, g, red, a]) in [
        (r + scale, [18, 12, 8, 52]),
        (r, [255; 4]),
        (r - 1.5 * scale, fill),
    ] {
        paint.set_color_rgba8(b, g, red, a);
        canvas.fill_path(
            &PathBuilder::from_circle(x, y, radius).unwrap(),
            &paint,
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
    let d = 4.5 * scale;
    let mut path = PathBuilder::new();
    path.move_to(x - d, y - d);
    path.line_to(x + d, y + d);
    path.move_to(x - d, y + d);
    path.line_to(x + d, y - d);
    paint.set_color_rgba8(255, 255, 255, 255);
    let stroke = Stroke {
        width: 2.2 * scale,
        line_cap: LineCap::Round,
        ..Default::default()
    };
    canvas.stroke_path(
        &path.finish().unwrap(),
        &paint,
        &stroke,
        Transform::identity(),
        None,
    );
}

unsafe extern "system" fn border_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    unsafe {
        let input = &*(data as *const Input);
        if msg == WM_MOUSEACTIVATE {
            return MA_NOACTIVATE as LRESULT;
        }
        let button_only = id == 2;
        if input.following && !button_only {
            match msg {
                WM_ERASEBKGND => return 1,
                WM_PAINT => {
                    let mut paint = PAINTSTRUCT::default();
                    let dc = BeginPaint(hwnd, &mut paint);
                    if !dc.is_null() {
                        SetDCBrushColor(dc, u32::from_le_bytes([BLUE[2], BLUE[1], BLUE[0], 0]));
                        FillRect(dc, &paint.rcPaint, GetStockObject(DC_BRUSH));
                    }
                    EndPaint(hwnd, &paint);
                    return 0;
                }
                _ => {}
            }
        }
        let interactive = button_only || input.grip.get() != 0;
        if msg == WM_NCHITTEST {
            return if !interactive {
                HTTRANSPARENT as LRESULT
            } else {
                HTCLIENT as LRESULT
            };
        }
        if interactive && matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONUP) {
            // 使用消息生成时的屏幕坐标，避免把松开后的鼠标位移算进选区。
            let pos = GetMessagePos();
            let p = POINT {
                x: pos as i16 as i32,
                y: (pos >> 16) as i16 as i32,
            };
            let on_close = input.close.get().is_some_and(|button| button.contains(p));
            if msg == WM_LBUTTONUP && input.pressed.replace(false) {
                input.closed.set(on_close && wp & MK_CONTROL as usize != 0);
                if GetCapture() == hwnd {
                    ReleaseCapture();
                }
            } else if msg == WM_LBUTTONDOWN && wp & MK_CONTROL as usize != 0 && on_close {
                input.pressed.set(true);
                SetCapture(hwnd);
            } else if !button_only && msg == WM_LBUTTONDOWN && wp & MK_CONTROL as usize != 0 {
                if input.close.get().is_some_and(|b| {
                    (b.x - p.x).abs() <= b.radius + 2 && (b.y - p.y).abs() <= b.radius + 2
                }) {
                    return 0;
                }
                input.released.set(None);
                input.drag.set(Some(Drag {
                    start: p,
                    area: input.area.get(),
                    hit: input.hit(p),
                }));
                SetCapture(hwnd);
            } else if msg == WM_LBUTTONUP && input.drag.get().is_some() {
                input.released.set(Some(p));
                if GetCapture() == hwnd {
                    ReleaseCapture();
                }
            }
            return 0;
        }
        if interactive && msg == WM_SETCURSOR {
            let mut p = POINT::default();
            if GetCursorPos(&mut p) != 0 {
                if button_only || input.close.get().is_some_and(|button| button.contains(p)) {
                    SetCursor(LoadCursorW(null_mut(), IDC_HAND));
                    return 1;
                }
                set_cursor(
                    input
                        .drag
                        .get()
                        .map_or_else(|| input.hit(p), |drag| drag.moved(p).1),
                );
                return 1;
            }
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}
