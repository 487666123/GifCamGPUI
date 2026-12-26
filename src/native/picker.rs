use super::{
    Area, Handle, Surface, TOOLBAR_RADIUS, TargetWindow, WindowShape, set_region, surface::ui_font,
    wide,
};
use crate::tr;
use anyhow::{Context, Result, ensure};
use std::{
    ops::ControlFlow,
    ptr::{null, null_mut},
};
use tiny_skia::{FillRule, Paint, PathBuilder, PixmapMut, Transform};
use windows::Win32::{Foundation as win, Graphics::Dwm::*};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::*,
        Shell::{DefSubclassProc, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

// 每页只注册可见的窗口。画面由桌面合成器更新，不启动录制或读取像素。
struct Thumbnail(isize);

impl Drop for Thumbnail {
    fn drop(&mut self) {
        unsafe {
            let _ = DwmUnregisterThumbnail(self.0);
        }
    }
}

impl Thumbnail {
    fn register(panel: HWND, target: TargetWindow) -> Option<Self> {
        unsafe {
            DwmRegisterThumbnail(win::HWND(panel), target.hwnd())
                .ok()
                .map(Self)
        }
    }

    fn fit(&self, rect: RECT, previous: &mut (i32, i32)) -> Result<()> {
        let size = unsafe { DwmQueryThumbnailSourceSize(self.0)? };
        ensure!(size.cx > 0 && size.cy > 0);
        if *previous == (size.cx, size.cy) {
            return Ok(());
        }
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        let scale = (w as f32 / size.cx as f32).min(h as f32 / size.cy as f32);
        let width = (size.cx as f32 * scale).round().max(1.) as i32;
        let height = (size.cy as f32 * scale).round().max(1.) as i32;
        let left = rect.left + (w - width) / 2;
        let top = rect.top + (h - height) / 2;
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_VISIBLE | DWM_TNP_RECTDESTINATION | DWM_TNP_OPACITY,
            opacity: 255,
            fVisible: true.into(),
            rcDestination: win::RECT {
                left,
                top,
                right: left + width,
                bottom: top + height,
            },
            ..Default::default()
        };
        unsafe {
            DwmUpdateThumbnailProperties(self.0, &props)?;
        }
        *previous = (size.cx, size.cy);
        Ok(())
    }
}

struct Tile {
    target: TargetWindow,
    rect: RECT,
    image: RECT,
    thumb: Option<Thumbnail>,
    size: (i32, i32),
    available: bool,
    minimized: bool,
    icon: HICON,
}

impl Tile {
    fn refresh(&mut self, panel: HWND) -> bool {
        let before = (self.available, self.minimized, self.thumb.is_some());
        let available = self.target.selectable();
        let minimized = available && self.target.minimized();
        if !available {
            self.thumb = None;
        } else if !self.available || minimized != self.minimized {
            // 最小化时尝试使用 DWM 缓存的最后一帧，恢复后重新连接实时画面。
            self.thumb = Thumbnail::register(panel, self.target);
            self.size = (0, 0);
        }
        self.available = available;
        self.minimized = minimized;
        if let Some(thumb) = &self.thumb
            && thumb.fit(self.image, &mut self.size).is_err()
        {
            self.thumb = None;
        }
        if available && self.thumb.is_none() && self.icon.is_null() {
            self.icon = window_icon(self.target);
        }
        before != (self.available, self.minimized, self.thumb.is_some())
    }
}

// 图标归目标窗口或系统所有。限制跨进程等待，避免无响应的应用阻塞选择器。
fn window_icon(target: TargetWindow) -> HICON {
    unsafe {
        let hwnd = target.hwnd().0;
        let mut icon = 0;
        if SendMessageTimeoutW(
            hwnd,
            WM_GETICON,
            ICON_BIG as usize,
            0,
            SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
            30,
            &mut icon,
        ) != 0
            && icon != 0
        {
            return icon as HICON;
        }
        for kind in [GCLP_HICON, GCLP_HICONSM] {
            let icon = GetClassLongPtrW(hwnd, kind);
            if icon != 0 {
                return icon as HICON;
            }
        }
        LoadIconW(null_mut(), IDI_APPLICATION)
    }
}

// 使用普通顶层窗口承载 DWM 缩略图，保留原框选遮罩和键盘焦点。
struct Panel(HWND);

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

unsafe extern "system" fn panel_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    source: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut paint);
                let r = paint.rcPaint;
                BitBlt(
                    dc,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    source as HDC,
                    r.left,
                    r.top,
                    SRCCOPY,
                );
                EndPaint(hwnd, &paint);
                0
            }
            _ => DefSubclassProc(hwnd, msg, wp, lp),
        }
    }
}

fn inset(r: RECT, pad: i32) -> RECT {
    RECT {
        left: r.left + pad,
        top: r.top + pad,
        right: r.right - pad,
        bottom: r.bottom - pad,
    }
}

// 面板显示前只取一次其下方的桌面，在小图上做高斯近似模糊。
// Windows 10 也能使用；后续悬停和翻页复用底图，DWM 实时缩略图保持清晰。
fn frost(area: Area, scale: f32, original: &mut Surface) -> Result<Surface> {
    let Area { x, y, w, h } = area;
    let bg = Surface::new(w, h)?;
    let step = (5. * scale).round() as i32;
    let (sw, sh) = (w / step, h / step);
    let mut small = Surface::new(sw, sh)?;
    unsafe {
        // 等待框选蓝线移除，避免快速来回切换时把旧选框带入底图。
        let _ = DwmFlush();
        ensure!(
            BitBlt(
                original.dc,
                0,
                0,
                w,
                h,
                original.screen,
                x,
                y,
                SRCCOPY | CAPTUREBLT
            ) != 0
        );
        SetStretchBltMode(small.dc, HALFTONE);
        SetBrushOrgEx(small.dc, 0, 0, null_mut());
        ensure!(StretchBlt(small.dc, 0, 0, sw, sh, original.dc, 0, 0, w, h, SRCCOPY) != 0);
    }
    let sample = image::RgbaImage::from_raw(sw as u32, sh as u32, small.bytes_mut().to_vec())
        .context("Invalid backdrop dimensions")?;
    let blurred = image::imageops::fast_blur(&sample, 2.2);
    for (dst, src) in small
        .bytes_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(blurred.pixels())
    {
        // 浅色磨砂保留桌面的明暗和色块，控制最暗处的文字对比度。DIB 为 BGRA。
        for c in 0..3 {
            dst[c] = ([166, 162, 158][c] + u16::from(src[c]) * 35 / 100) as u8;
        }
        dst[3] = 255;
    }
    unsafe {
        SetStretchBltMode(bg.dc, HALFTONE);
        SetBrushOrgEx(bg.dc, 0, 0, null_mut());
        ensure!(StretchBlt(bg.dc, 0, 0, w, h, small.dc, 0, 0, sw, sh, SRCCOPY) != 0);
    }
    Ok(bg)
}

// 外黑内白各占两个物理像素，两层描边共用圆心，外沿与下方桌面混合。
fn outline(bg: &mut Surface, original: &mut Surface, scale: f32) {
    let (w, h) = bg.size();
    let radius = (TOOLBAR_RADIUS * scale).round() as i32;
    let stroke = 2;
    let band = stroke * 2;
    let desktop = original.bytes_mut().as_chunks::<4>().0;
    let pixels = bg.bytes_mut().as_chunks_mut::<4>().0;
    for y in 0..h {
        let dy = y.min(h - 1 - y);
        let span = if dy < band {
            w
        } else if dy < radius {
            radius
        } else {
            band
        };
        for x in (0..span).chain((w - span).max(span)..w) {
            let dx = x.min(w - 1 - x);
            let dist = |d: i32| ((radius - d) as f32 - 0.5).max(0.);
            let edge = radius as f32 + 0.5 - dist(dx).hypot(dist(dy));
            let outer = edge.clamp(0., 1.);
            let white = (edge - stroke as f32).clamp(0., 1.);
            let inner = (edge - band as f32).clamp(0., 1.);
            let i = (y * w + x) as usize;
            for c in 0..3 {
                pixels[i][c] = (desktop[i][c] as f32 * (1. - outer)
                    + 255. * (white - inner)
                    + pixels[i][c] as f32 * inner)
                    .round() as u8;
            }
        }
    }
}

// 预览卡片和高亮框共用抗锯齿路径，内外圆弧采用同一圆心。
fn rounded(canvas: &mut PixmapMut<'_>, rect: RECT, radius: f32, color: u32) {
    let (l, t, r, b) = (
        rect.left as f32,
        rect.top as f32,
        rect.right as f32,
        rect.bottom as f32,
    );
    let d = radius.min((r - l) * 0.5).min((b - t) * 0.5);
    let k = d * 0.44771525;
    let mut path = PathBuilder::new();
    path.move_to(l + d, t);
    path.line_to(r - d, t);
    path.cubic_to(r - k, t, r, t + k, r, t + d);
    path.line_to(r, b - d);
    path.cubic_to(r, b - k, r - k, b, r - d, b);
    path.line_to(l + d, b);
    path.cubic_to(l + k, b, l, b - k, l, b - d);
    path.line_to(l, t + d);
    path.cubic_to(l, t + k, l + k, t, l + d, t);
    path.close();
    let mut paint = Paint::default();
    paint.set_color_rgba8(color as u8, (color >> 8) as u8, (color >> 16) as u8, 255);
    canvas.fill_path(
        &path.finish().unwrap(),
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

pub(super) struct Grid {
    windows: Vec<(TargetWindow, String)>,
    current: Option<usize>,
    selected: usize,
    cols: usize,
    capacity: usize,
    scale: f32,
    tiles: Vec<Tile>,
    pressed: Option<Option<usize>>,
    wheel: i32,
    backdrop: Surface,
    // 先释放缩略图，再销毁使用缓冲区的窗口。
    panel: Panel,
    buffer: Surface,
}

impl Grid {
    pub fn hwnd(&self) -> HWND {
        self.panel.0
    }
    fn px(&self, value: f32) -> i32 {
        (value * self.scale).round() as i32
    }

    fn start(&self) -> usize {
        self.selected / self.capacity * self.capacity
    }

    fn load_page(&mut self) {
        self.tiles.clear();
        let gap = self.px(12.);
        let (cw, ch) = (self.px(256.), self.px(182.));
        for (i, &(target, _)) in self
            .windows
            .iter()
            .skip(self.start())
            .take(self.capacity)
            .enumerate()
        {
            let left = self.px(16.) + (i % self.cols) as i32 * (cw + gap);
            let top = self.px(48.) + (i / self.cols) as i32 * (ch + gap);
            let rect = RECT {
                left,
                top,
                right: left + cw,
                bottom: top + ch,
            };
            let mut image = inset(rect, self.px(8.));
            image.bottom = rect.bottom - self.px(34.);
            let mut tile = Tile {
                target,
                rect,
                image,
                thumb: None,
                size: (0, 0),
                available: false,
                minimized: false,
                icon: null_mut(),
            };
            tile.refresh(self.panel.0);
            self.tiles.push(tile);
        }
    }

    fn hit(&self, mut point: POINT) -> Option<usize> {
        unsafe {
            ScreenToClient(self.panel.0, &mut point);
            self.tiles
                .iter()
                .position(|t| t.available && PtInRect(&t.rect, point) != 0)
                .map(|slot| self.start() + slot)
        }
    }

    fn draw(&mut self) -> Result<()> {
        let dc = self.buffer.dc;
        let (w, h) = self.buffer.size();
        let rgb = |hex: u32| hex.swap_bytes() >> 8;
        let label = |text: &str, mut r: RECT, align: u32, color: u32| unsafe {
            SetTextColor(dc, rgb(color));
            DrawTextW(
                dc,
                wide(text).as_ptr(),
                -1,
                &mut r,
                DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS | align,
            );
        };
        unsafe {
            BitBlt(dc, 0, 0, w, h, self.backdrop.dc, 0, 0, SRCCOPY);
            let start = self.start();
            let px = |n: f32| (n * self.scale).round() as i32;
            let mut canvas = PixmapMut::from_bytes(self.buffer.bytes_mut(), w as u32, h as u32)
                .context("Invalid tile buffer")?;
            for (slot, tile) in self.tiles.iter().enumerate() {
                let idx = start + slot;
                let active = idx == self.selected && tile.available;
                let pad = if active { px(2.) } else { 1 };
                let radius = px(10.) as f32;
                rounded(
                    &mut canvas,
                    tile.rect,
                    radius,
                    if active { 0x2776dc } else { 0xbbc8d8 },
                );
                rounded(
                    &mut canvas,
                    inset(tile.rect, pad),
                    radius - pad as f32,
                    if active { 0xe2efff } else { 0xffffff },
                );
                rounded(&mut canvas, tile.image, px(3.) as f32, 0xeff3f8);
                if self.current == Some(idx) && tile.available {
                    let dot = RECT {
                        left: tile.image.left,
                        top: tile.image.bottom + px(14.),
                        right: tile.image.left + px(7.),
                        bottom: tile.image.bottom + px(21.),
                    };
                    rounded(&mut canvas, dot, px(4.) as f32, 0x2776dc);
                }
            }
            // 在不透明底图上按目标 DPI 直接绘制 ClearType 字形，避免灰度模式下的点阵字。
            let font = ui_font(self.px(13.))?;
            let old = SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT as i32);
            let header = RECT {
                left: self.px(18.),
                top: 0,
                right: w - self.px(18.),
                bottom: self.px(48.),
            };
            label(
                tr("选择录制窗口", "Choose a window"),
                header,
                DT_LEFT,
                0x18263b,
            );
            let pages = self.windows.len().div_ceil(self.capacity);
            let hint = if pages > 1 {
                format!(
                    "{}   {} / {pages}",
                    tr("滚轮翻页", "Scroll"),
                    self.selected / self.capacity + 1
                )
            } else {
                tr("Esc 取消", "Esc to cancel").to_owned()
            };
            label(&hint, header, DT_RIGHT, 0x354762);
            for (slot, tile) in self.tiles.iter().enumerate() {
                let idx = self.start() + slot;
                let rect = tile.rect;
                if tile.thumb.is_none() {
                    if tile.available {
                        let side = self.px(40.);
                        let x = (tile.image.left + tile.image.right - side) / 2;
                        let y = (tile.image.top + tile.image.bottom - side) / 2;
                        DrawIconEx(dc, x, y, tile.icon, side, side, 0, null_mut(), DI_NORMAL);
                    } else {
                        label(
                            tr("窗口已不可用", "Window unavailable"),
                            tile.image,
                            DT_CENTER,
                            0x607088,
                        );
                    }
                }
                let mut title = RECT {
                    left: tile.image.left,
                    right: tile.image.right,
                    top: tile.image.bottom,
                    bottom: rect.bottom,
                };
                if self.current == Some(idx) && tile.available {
                    title.left += self.px(14.);
                }
                if tile.minimized {
                    let status = RECT {
                        left: title.right - self.px(78.),
                        ..title
                    };
                    label(tr("已最小化", "Minimized"), status, DT_RIGHT, 0x526783);
                    title.right = status.left - self.px(4.);
                }
                label(
                    &self.windows[idx].1,
                    title,
                    DT_LEFT,
                    if tile.available { 0x18263b } else { 0x74849a },
                );
            }
            SelectObject(dc, old);
            DeleteObject(font);
            InvalidateRect(self.panel.0, null(), 0);
            UpdateWindow(self.panel.0);
        }
        Ok(())
    }

    fn show(&mut self) -> Result<()> {
        self.load_page();
        self.draw()?;
        unsafe {
            ShowWindow(self.panel.0, SW_SHOWNOACTIVATE);
            UpdateWindow(self.panel.0);
            // 定时器只检查窗口是否关闭、最小化或改变尺寸，画面刷新独立于此间隔。
            ensure!(SetTimer(self.panel.0, 1, 300, None) != 0);
        }
        Ok(())
    }

    pub fn input(&mut self, msg: &MSG) -> Result<ControlFlow<Option<TargetWindow>>> {
        unsafe {
            let old = self.selected;
            let mut delta = 0isize;
            let mut confirm = false;
            match msg.message {
                WM_DISPLAYCHANGE => return Ok(ControlFlow::Break(None)),
                WM_TIMER if msg.hwnd == self.hwnd() => {
                    let mut changed = false;
                    for tile in &mut self.tiles {
                        changed |= tile.refresh(self.panel.0);
                    }
                    if changed {
                        self.draw()?;
                    }
                }
                WM_TIMER => return Ok(ControlFlow::Continue(())),
                WM_MOUSEMOVE => {
                    let hit = self.hit(msg.pt);
                    if let Some(index) = hit {
                        self.selected = index;
                    }
                    SetCursor(LoadCursorW(
                        null_mut(),
                        if hit.is_some() { IDC_HAND } else { IDC_ARROW },
                    ));
                }
                WM_LBUTTONDOWN => self.pressed = Some(self.hit(msg.pt)),
                WM_LBUTTONUP => {
                    let Some(start) = self.pressed.take() else {
                        return Ok(ControlFlow::Continue(()));
                    };
                    if start != self.hit(msg.pt) {
                        return Ok(ControlFlow::Continue(()));
                    }
                    if let Some(index) = start {
                        self.selected = index;
                        confirm = true;
                    } else {
                        let mut point = msg.pt;
                        ScreenToClient(self.hwnd(), &mut point);
                        let region = CreateRectRgn(0, 0, 0, 0);
                        if !region.is_null() {
                            let outside = GetWindowRgn(self.hwnd(), region) != 0
                                && PtInRegion(region, point.x, point.y) == 0;
                            DeleteObject(region);
                            if outside {
                                return Ok(ControlFlow::Break(None));
                            }
                        }
                    }
                }
                WM_MOUSEWHEEL => {
                    self.wheel += (msg.wParam >> 16) as i16 as i32;
                    let steps = self.wheel / WHEEL_DELTA as i32;
                    self.wheel %= WHEEL_DELTA as i32;
                    if steps != 0 {
                        let page = (self.selected / self.capacity)
                            .saturating_add_signed(-steps as isize)
                            .min((self.windows.len() - 1) / self.capacity);
                        if page != self.selected / self.capacity {
                            self.selected = page * self.capacity;
                        }
                    }
                }
                WM_KEYDOWN => match msg.wParam as u16 {
                    VK_RETURN => confirm = true,
                    VK_LEFT => delta = -1,
                    VK_RIGHT => delta = 1,
                    VK_UP => delta = -(self.cols as isize),
                    VK_DOWN => delta = self.cols as isize,
                    VK_PRIOR => delta = -(self.capacity as isize),
                    VK_NEXT => delta = self.capacity as isize,
                    _ => return Ok(ControlFlow::Continue(())),
                },
                _ => {
                    DispatchMessageW(msg);
                }
            }
            self.selected = self
                .selected
                .saturating_add_signed(delta)
                .min(self.windows.len() - 1);
            if confirm {
                let target = self.windows[self.selected].0;
                if target.selectable() {
                    return Ok(ControlFlow::Break(Some(target)));
                }
            }
            if old != self.selected {
                if old / self.capacity != self.selected / self.capacity {
                    self.load_page();
                    if msg.message == WM_MOUSEWHEEL
                        && let Some(index) = self.hit(msg.pt)
                    {
                        self.selected = index;
                    }
                }
                self.draw()?;
            }
        }
        Ok(ControlFlow::Continue(()))
    }
}

pub(super) fn open(
    overlay: HWND,
    cursor: POINT,
    current: Option<TargetWindow>,
) -> Result<ControlFlow<Option<TargetWindow>, Grid>> {
    let windows = Handle::window_list();
    ensure!(
        !windows.is_empty(),
        "{}",
        tr(
            "没有可录制的窗口，请先打开目标窗口。",
            "Open a window to capture first."
        )
    );
    let radio = windows
        .iter()
        .position(|(target, _)| Some(*target) == current);
    let mut grid = match create(overlay, cursor, windows.len(), radio) {
        Ok(grid) => grid,
        Err(_) => {
            // 无法创建预览面板时仍可用系统菜单选择窗口。
            unsafe {
                ReleaseCapture();
            }
            let titles: Vec<_> = windows
                .iter()
                .map(|(target, title)| target.menu_title(title))
                .collect();
            let entries = titles.iter().map(|title| (title.as_str(), MF_STRING));
            let index = Handle(overlay as isize)
                .track_menu::<()>(entries, radio, None, cursor.x, cursor.y, None);
            return Ok(ControlFlow::Break(
                index
                    .and_then(|i| windows.get(i))
                    .filter(|(target, _)| target.selectable())
                    .map(|(target, _)| *target),
            ));
        }
    };
    grid.windows = windows;
    grid.show()?;
    Ok(ControlFlow::Continue(grid))
}

fn create(overlay: HWND, cursor: POINT, count: usize, current: Option<usize>) -> Result<Grid> {
    unsafe {
        // 在指针所在屏幕创建隐藏面板，以该屏幕的实际 DPI 和工作区排版。
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            windows_sys::w!("STATIC"),
            null(),
            WS_POPUP,
            cursor.x,
            cursor.y,
            1,
            1,
            overlay,
            null_mut(),
            null_mut(),
            null(),
        );
        ensure!(!hwnd.is_null());
        let panel = Panel(hwnd);
        let work = Handle(hwnd as isize).work_area();
        let scale = (GetDpiForWindow(hwnd).max(96) as f32 / 96.)
            .min(work.w as f32 / 320.)
            .min(work.h as f32 / 280.);
        ensure!(scale >= 0.5);
        let px = |v: f32| (v * scale).round() as i32;
        let (cw, ch, gap) = (px(256.), px(182.), px(12.));
        let max_cols = ((work.w - px(60.)) / (cw + gap)).clamp(1, 4) as usize;
        let max_rows = ((work.h - px(96.)) / (ch + gap)).clamp(1, 3) as usize;
        let rows = count.div_ceil(max_cols).min(max_rows);
        let cols = count.div_ceil(rows).min(max_cols);
        let w = 2 * px(16.) + (cw + gap) * cols as i32 - gap;
        let h = px(48.) + px(16.) + (ch + gap) * rows as i32 - gap;
        let mut buffer = Surface::new(w, h)?;
        ensure!(
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                work.x + (work.w - w) / 2,
                work.y + (work.h - h) / 2,
                w,
                h,
                SWP_NOACTIVATE
            ) != 0
        );
        ensure!(set_region(
            hwnd,
            WindowShape {
                client: Area { x: 0, y: 0, w, h },
                radius: (px(TOOLBAR_RADIUS) - 4).max(1),
                hole: None,
            }
        ));
        let mut backdrop = match frost(Handle(hwnd as isize).outer(), scale, &mut buffer) {
            Ok(bg) => bg,
            Err(_) => {
                let mut bg = Surface::new(w, h)?;
                bg.bytes_mut()
                    .as_chunks_mut::<4>()
                    .0
                    .fill([250, 245, 241, 255]);
                buffer
                    .bytes_mut()
                    .as_chunks_mut::<4>()
                    .0
                    .fill([0, 0, 0, 255]);
                bg
            }
        };
        outline(&mut backdrop, &mut buffer, scale);
        ensure!(SetWindowSubclass(hwnd, Some(panel_proc), 1, buffer.dc as usize) != 0);
        Ok(Grid {
            windows: Vec::new(),
            current,
            selected: current.unwrap_or(0),
            cols,
            capacity: cols * rows,
            scale,
            tiles: Vec::new(),
            pressed: None,
            wheel: 0,
            backdrop,
            panel,
            buffer,
        })
    }
}
