mod border;
mod picker;
mod player;
mod print_screen;
mod selection;
mod surface;
mod toast;
mod toolbar;
mod tray;
pub use border::SelectionBorder;
pub use player::VideoPlayer;
pub(crate) use surface::Surface;
pub(crate) use toast::{Toast, ToastMessage};
pub use toolbar::ToolbarTips;
pub use tray::TrayAction;

use anyhow::Result;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    ops::ControlFlow,
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::*,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

pub const TITLE: f32 = 36.;
pub const SIDE: f32 = 116.;
pub const EDGE: f32 = 5.;
pub const BUTTON_HEIGHT: f32 = 42.;
pub const GAP: f32 = 6.;
pub const TOOLBAR_WIDTH: f32 = 785.;
pub const TOOLBAR_HEIGHT: f32 = 142.;
pub const TOOLBAR_RADIUS: f32 = 16.;
const TOOLBAR_MARGIN: f32 = 24.;

// COM 必须在初始化它的工作线程上释放。
pub(crate) struct Com(std::marker::PhantomData<*mut ()>);

impl Com {
    pub fn init() -> Result<Self> {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        }
        Ok(Self(std::marker::PhantomData))
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe {
            windows::Win32::System::Com::CoUninitialize();
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Area {
    fn rect(r: RECT) -> Self {
        Self {
            x: r.left,
            y: r.top,
            w: r.right - r.left,
            h: r.bottom - r.top,
        }
    }
    pub fn array(self) -> [i32; 4] {
        [self.x, self.y, self.w, self.h]
    }
    fn capture(self, scale: f32) -> Self {
        let px = |n: f32| (n * scale).round() as i32;
        Self {
            x: self.x + px(EDGE),
            y: self.y + px(TITLE),
            w: self.w - px(EDGE) - px(SIDE),
            h: self.h - px(TITLE) - px(EDGE),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Layout {
    Frame,
    Toolbar,
    Panel,
}

#[derive(Clone, Copy, PartialEq)]
pub struct WindowShape {
    // 窗口区域以窗口左上角为原点，绘制和录制区以客户区为原点。
    client: Area,
    pub hole: Option<Area>,
    radius: i32,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Handle(isize);

#[derive(Clone, Copy, PartialEq)]
pub struct TargetWindow {
    hwnd: isize,
    pid: u32,
}

pub type MenuEntry<T> = (Option<T>, String, bool);

pub enum MenuAnchor {
    Sidebar(f32),
    Arrow(Area),
}

pub struct Submenu<T> {
    pub parent: T,
    pub items: Vec<MenuEntry<T>>,
}

impl TargetWindow {
    pub fn exists(self) -> bool {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(self.hwnd as HWND, &mut pid) != 0 && pid == self.pid }
    }

    // 窗口句柄和进程号都可能复用，额外核对进程创建时间，不按标题模糊匹配。
    pub fn process_started(self) -> Option<u64> {
        use windows_sys::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, self.pid);
            if process.is_null() {
                return None;
            }
            let [mut start, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
            let ok = GetProcessTimes(process, &mut start, &mut exit, &mut kernel, &mut user);
            CloseHandle(process);
            (ok != 0)
                .then_some((u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime))
        }
    }

    pub fn saved(self) -> crate::settings::SavedSelection {
        use crate::settings::SavedSelection;
        match self.process_started() {
            Some(started) if self.exists() => SavedSelection::Window {
                hwnd: self.hwnd,
                pid: self.pid,
                started,
            },
            _ => SavedSelection::Unselected,
        }
    }

    pub fn from_saved(hwnd: isize, pid: u32, started: u64) -> Option<Self> {
        let target = Self { hwnd, pid };
        (pid != std::process::id()
            && target.selectable()
            && target.process_started() == Some(started))
        .then_some(target)
    }

    pub fn hwnd(self) -> windows::Win32::Foundation::HWND {
        windows::Win32::Foundation::HWND(self.hwnd as _)
    }

    fn visible(self) -> bool {
        self.exists() && unsafe { IsWindowVisible(self.hwnd as HWND) != 0 }
    }

    fn minimized(self) -> bool {
        Handle(self.hwnd).minimized()
    }

    // 最小化窗口可以列出并还原，但不能用于悬停吸附或直接启动采集。
    fn selectable(self) -> bool {
        self.visible() && !self.cloaked()
    }

    pub fn available(self) -> bool {
        self.visible() && !self.minimized() && !self.cloaked()
    }

    pub fn restore_for_selection(self) -> bool {
        self.selectable()
            && (!self.minimized() || unsafe { ShowWindowAsync(self.hwnd as HWND, SW_RESTORE) != 0 })
    }

    pub fn menu_title(self, title: &str) -> String {
        let title = title.replace('&', "&&");
        if self.minimized() {
            format!("{} · {title}", crate::tr("已最小化", "Minimized"))
        } else {
            title
        }
    }

    // 切换虚拟桌面后窗口可能仍有 WS_VISIBLE，但已不在当前桌面显示。
    fn cloaked(self) -> bool {
        use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
        let mut hidden = 0u32;
        unsafe {
            let _ = DwmGetWindowAttribute(
                self.hwnd(),
                DWMWA_CLOAKED,
                (&raw mut hidden).cast(),
                size_of::<u32>() as u32,
            );
        }
        hidden != 0
    }

    pub fn title(self) -> String {
        let mut text = [0u16; 256];
        let n = unsafe { GetWindowTextW(self.hwnd as HWND, text.as_mut_ptr(), text.len() as i32) };
        String::from_utf16_lossy(&text[..n.max(0) as usize])
    }

    pub fn bounds(self) -> Area {
        use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
        let mut r = RECT::default();
        unsafe {
            if DwmGetWindowAttribute(
                self.hwnd(),
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut r).cast(),
                size_of::<RECT>() as u32,
            )
            .is_ok()
            {
                return Area::rect(r);
            }
        }
        Handle(self.hwnd).outer()
    }
}

unsafe extern "system" fn list_window(hwnd: HWND, data: LPARAM) -> i32 {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let target = TargetWindow {
            hwnd: hwnd as isize,
            pid,
        };
        if pid == 0
            || pid == std::process::id()
            || !target.visible()
            || hwnd == GetShellWindow()
            || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & (WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT)
                != 0
        {
            return 1;
        }
        if !target.cloaked() {
            // 无标题的应用也可以吸附，排除承载桌面图标和任务栏的系统窗口。
            let mut class = [0u16; 64];
            let len = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
            if matches!(
                String::from_utf16_lossy(&class[..len as usize]).as_str(),
                "WorkerW" | "Progman" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
            ) {
                return 1;
            }
            let windows = &mut *(data as *mut Vec<TargetWindow>);
            windows.push(target);
        }
    }
    1
}

pub enum DiscardChoice {
    Cancel,
    Discard,
    DiscardAndRemember,
}

impl Handle {
    pub fn new(w: &gpui::Window) -> Self {
        let RawWindowHandle::Win32(raw) = HasWindowHandle::window_handle(w).unwrap().as_raw()
        else {
            unreachable!()
        };
        Self(raw.hwnd.get())
    }
    fn raw(self) -> HWND {
        self.0 as HWND
    }
    pub fn setup(self) {
        unsafe {
            if GetWindowLongW(self.raw(), GWL_STYLE) as u32 & WS_THICKFRAME != 0 {
                SetWindowSubclass(self.raw(), Some(resize_edges), 1, 0);
            }
            SetWindowPos(
                self.raw(),
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE,
            );
        }
    }
    pub fn exclude(self, yes: bool) -> bool {
        unsafe {
            SetWindowDisplayAffinity(
                self.raw(),
                if yes {
                    WDA_EXCLUDEFROMCAPTURE
                } else {
                    WDA_NONE
                },
            ) != 0
        }
    }
    pub fn minimized(self) -> bool {
        unsafe { IsIconic(self.raw()) != 0 }
    }
    pub fn visible(self) -> bool {
        unsafe { IsWindowVisible(self.raw()) != 0 }
    }
    pub fn hide(self) {
        unsafe {
            ShowWindow(self.raw(), SW_HIDE);
        }
    }
    // 在 GPUI 更新回调之外同步还原，保证开始抓取前客户区已恢复正常坐标。
    pub fn reveal(self) {
        unsafe {
            if self.minimized() {
                ShowWindow(self.raw(), SW_RESTORE);
            } else if !self.visible() {
                ShowWindow(self.raw(), SW_SHOW);
            }
            SetForegroundWindow(self.raw());
        }
    }
    pub fn enabled(self) -> bool {
        unsafe { IsWindowEnabled(self.raw()) != 0 }
    }
    pub fn clipboard_sequence() -> u32 {
        clipboard_win::seq_num().map_or(0, u32::from)
    }
    pub fn copy_file(self, path: &std::path::Path, expected: Option<u32>) -> Result<bool> {
        let path = path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Invalid clipboard path"))?;
        let _open = clipboard_win::Clipboard::new_attempts_for(self.raw().cast(), 10)?;
        // 获得剪贴板独占访问后再核对，避免检查和写入之间覆盖其他程序的新内容。
        if expected.is_some_and(|sequence| sequence != Self::clipboard_sequence()) {
            return Ok(false);
        }
        clipboard_win::empty()?;
        clipboard_win::raw::set_file_list(&[path])?;
        Ok(true)
    }
    pub fn outer(self) -> Area {
        let mut r = RECT::default();
        unsafe {
            GetWindowRect(self.raw(), &mut r);
        }
        Area::rect(r)
    }
    pub fn screen(self) -> Area {
        Area::rect(self.monitor_info().rcMonitor)
    }
    fn work_area(self) -> Area {
        Area::rect(self.monitor_info().rcWork)
    }
    fn monitor_info(self) -> MONITORINFO {
        unsafe {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(
                MonitorFromWindow(self.raw(), MONITOR_DEFAULTTONEAREST),
                &mut info,
            );
            info
        }
    }
    // 坐标统一从 Win32 客户区换算，支持多显示器、负坐标和非整数缩放。
    fn client(self) -> Area {
        unsafe {
            let hwnd = self.raw();
            let mut rect = RECT::default();
            let mut p = POINT::default();
            GetClientRect(hwnd, &mut rect);
            ClientToScreen(hwnd, &mut p);
            Area {
                x: p.x,
                y: p.y,
                w: rect.right,
                h: rect.bottom,
            }
        }
    }
    pub fn area(self) -> Area {
        self.client()
            .capture(unsafe { GetDpiForWindow(self.raw()) } as f32 / 96.)
    }
    fn top_windows() -> Vec<TargetWindow> {
        let mut windows = Vec::<TargetWindow>::new();
        unsafe {
            EnumWindows(Some(list_window), (&raw mut windows) as LPARAM);
        }
        windows
    }
    pub fn window_list() -> Vec<(TargetWindow, String)> {
        Self::top_windows()
            .into_iter()
            .filter_map(|target| {
                let title: String = target.title().chars().take(80).collect();
                (!title.trim().is_empty()).then(|| (target, title.replace(['\t', '\r', '\n'], " ")))
            })
            .collect()
    }

    // 仅对独立悬浮条使用弹出式工具窗口，主窗口保留原来的样式和尺寸约束。
    pub fn setup_toolbar(self) {
        unsafe {
            let hwnd = self.raw();
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            SetWindowLongW(
                hwnd,
                GWL_STYLE,
                ((style & !WS_OVERLAPPEDWINDOW) | WS_POPUP) as i32,
            );
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            );
        }
    }

    pub fn restore_settings_position(self, [x, y]: [i32; 2]) {
        unsafe {
            let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0 {
                return;
            }
            let work = info.rcWork;
            // 跨屏后窗口大小可能随 DPI 改变，再按实际尺寸校正一次。
            for _ in 0..2 {
                let dpi = GetDpiForWindow(self.raw());
                let area = self.outer();
                SetWindowPos(
                    self.raw(),
                    null_mut(),
                    x.min(work.right - area.w).max(work.left),
                    y.min(work.bottom - area.h).max(work.top),
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                if GetDpiForWindow(self.raw()) == dpi {
                    break;
                }
            }
        }
    }

    pub fn arrange_toolbar(self, area: Area, position: Option<[i32; 2]>) {
        unsafe {
            let hwnd = self.raw();
            if self.minimized() {
                ShowWindow(hwnd, SW_RESTORE);
            }
            if IsZoomed(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            let rect = RECT {
                left: area.x,
                top: area.y,
                right: area.x + area.w,
                bottom: area.y + area.h,
            };
            let saved = position.and_then(|[x, y]| {
                let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL);
                (!monitor.is_null()).then_some((monitor, x, y))
            });
            let monitor = saved.map_or_else(
                || MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST),
                |(monitor, _, _)| monitor,
            );
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return;
            }
            let work = info.rcWork;
            for _ in 0..2 {
                let dpi = GetDpiForWindow(hwnd);
                let scale = dpi as f32 / 96.;
                let px = |n: f32| (n * scale).round() as i32;
                let width = work.right - work.left;
                let w = px(TOOLBAR_WIDTH).min((width - px(16.)).max(1));
                let h = px(TOOLBAR_HEIGHT);
                // 仅记住左上角，尺寸按当前 DPI 计算，工作区变化时保证按钮仍可见。
                let (x, y) = match saved {
                    Some((_, x, y)) => (x, y),
                    None => (work.left + (width - w) / 2, work.top + px(TOOLBAR_MARGIN)),
                };
                let x = x.min(work.right - w).max(work.left);
                let y = y.min(work.bottom - h).max(work.top);
                SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
                if GetDpiForWindow(hwnd) == dpi {
                    break;
                }
            }
        }
    }
    pub fn shape(self, last: &mut Option<WindowShape>, layout: Layout) {
        if self.minimized() {
            return;
        }
        let outer = self.outer();
        let mut client = self.client();
        if client.w <= 0 || client.h <= 0 {
            return;
        }
        client.x -= outer.x;
        client.y -= outer.y;
        let scale = unsafe { GetDpiForWindow(self.raw()) } as f32 / 96.;
        let hole = (layout == Layout::Frame).then(|| {
            Area {
                x: 0,
                y: 0,
                ..client
            }
            .capture(scale)
        });
        let radius = if layout == Layout::Toolbar {
            // 透明合成时由 GPUI 绘制抗锯齿圆角，系统区域只裁掉圆角以外的透明空白。
            let composed = unsafe {
                GetWindowLongW(self.raw(), GWL_EXSTYLE) as u32 & WS_EX_NOREDIRECTIONBITMAP != 0
            };
            let radius = (TOOLBAR_RADIUS * scale).round() as i32;
            if composed {
                // 保留完整的半透明边缘，避免系统二值裁切覆盖合成器的抗锯齿像素。
                0
            } else {
                radius
            }
        } else {
            0
        };
        let shape = WindowShape {
            client,
            hole,
            radius,
        };
        if *last != Some(shape) && set_region(self.raw(), shape) {
            *last = Some(shape);
        }
    }
    pub fn fit(self, area: Area) {
        unsafe {
            // 先同步还原，再按正常客户区计算偏移，避免系统用还原位置覆盖新选区。
            if self.minimized() {
                ShowWindow(self.raw(), SW_RESTORE);
            }
            if IsZoomed(self.raw()) != 0 {
                ShowWindow(self.raw(), SW_RESTORE);
            }
            // 跨屏移动可触发 DPI 变化，第二次根据实际边框校正。
            for _ in 0..2 {
                let outer = self.outer();
                let cur = self.area();
                if cur == area {
                    break;
                }
                SetWindowPos(
                    self.raw(),
                    HWND_TOPMOST,
                    outer.x + area.x - cur.x,
                    outer.y + area.y - cur.y,
                    outer.w + area.w - cur.w,
                    outer.h + area.h - cur.h,
                    SWP_NOACTIVATE,
                );
            }
        }
    }
    pub fn saved_region([x, y, w, h]: [i32; 4]) -> Option<Area> {
        let point = POINT {
            x: x.saturating_add(12),
            y: y.saturating_add(12),
        };
        ((8..=32768).contains(&w)
            && (8..=32768).contains(&h)
            && unsafe { !MonitorFromPoint(point, MONITOR_DEFAULTTONULL).is_null() })
        .then_some(Area { x, y, w, h })
    }
    pub fn menu<T: Copy + PartialEq>(
        self,
        items: &[MenuEntry<T>],
        anchor: MenuAnchor,
        radio: Option<T>,
        submenu: Option<&Submenu<T>>,
    ) -> Option<T> {
        let scale = unsafe { GetDpiForWindow(self.raw()) } as f32 / 96.;
        let (x, y, exclude) = match anchor {
            MenuAnchor::Sidebar(offset) => {
                let a = self.area();
                (
                    a.x + a.w + (8. * scale).round() as i32,
                    a.y + (offset * scale).round() as i32,
                    None,
                )
            }
            MenuAnchor::Arrow(arrow) => {
                let client = self.client();
                let gap = (2. * scale).round() as i32;
                let left = client.x + arrow.x;
                let top = client.y + arrow.y;
                let bottom = top + arrow.h + gap;
                (
                    left,
                    bottom,
                    Some(RECT {
                        left,
                        top: top - gap,
                        right: left + arrow.w,
                        bottom,
                    }),
                )
            }
        };
        let entries = items.iter().map(|(command, label, checked)| {
            let flags = if command.is_none() {
                MF_SEPARATOR
            } else if *checked {
                MF_CHECKED
            } else {
                MF_STRING
            };
            (label.as_str(), flags)
        });
        let child = submenu.and_then(|menu| {
            let pos = items.iter().position(|item| item.0 == Some(menu.parent))?;
            Some((pos, menu.items.as_slice()))
        });
        let index = self.track_menu(
            entries,
            radio.and_then(|selected| items.iter().position(|item| item.0 == Some(selected))),
            child,
            x,
            y,
            exclude,
        )?;
        if index < items.len() {
            items[index].0
        } else {
            submenu?.items.get(index - items.len())?.0
        }
    }

    pub fn input_menu(
        self,
        menu: gpui_base::input::NativeMenu,
        pos: gpui::Point<gpui::Pixels>,
    ) -> Option<Box<dyn gpui::Action>> {
        use gpui_base::input::NativeMenuItem;
        let client = self.client();
        let scale = unsafe { GetDpiForWindow(self.raw()) } as f32 / 96.;
        let entries = menu.items.iter().map(|item| match item {
            NativeMenuItem::Separator => ("", MF_SEPARATOR),
            NativeMenuItem::Action {
                label, disabled, ..
            } => (
                label.as_ref(),
                if *disabled { MF_GRAYED } else { MF_STRING },
            ),
        });
        let index = self.track_menu::<()>(
            entries,
            None,
            None,
            client.x + (f32::from(pos.x) * scale).round() as i32,
            client.y + (f32::from(pos.y) * scale).round() as i32,
            None,
        )?;
        match menu.items.into_iter().nth(index)? {
            NativeMenuItem::Action {
                action,
                disabled: false,
                ..
            } => Some(action),
            _ => None,
        }
    }

    fn track_menu<'a, T>(
        self,
        entries: impl ExactSizeIterator<Item = (&'a str, u32)>,
        radio: Option<usize>,
        submenu: Option<(usize, &[MenuEntry<T>])>,
        x: i32,
        y: i32,
        exclude: Option<RECT>,
    ) -> Option<usize> {
        unsafe {
            let m = CreatePopupMenu();
            if m.is_null() {
                return None;
            }
            let count = entries.len();
            for (index, (label, flags)) in entries.enumerate() {
                if let Some((pos, options)) = submenu
                    && index == pos
                {
                    // 子菜单与主菜单共用一组命令编号，由系统负责展开位置和取消操作。
                    let child = CreatePopupMenu();
                    if child.is_null() {
                        DestroyMenu(m);
                        return None;
                    }
                    if options.is_empty() {
                        AppendMenuW(
                            child,
                            MF_GRAYED,
                            0,
                            wide(crate::tr("没有可录制的窗口", "No windows available")).as_ptr(),
                        );
                    }
                    for (i, (_, title, selected)) in options.iter().enumerate() {
                        let id = count + i + 1;
                        AppendMenuW(child, MF_STRING, id, wide(title).as_ptr());
                        if *selected {
                            let id = id as u32;
                            CheckMenuRadioItem(child, id, id, id, MF_BYCOMMAND);
                        }
                    }
                    if AppendMenuW(m, MF_POPUP, child as usize, wide(label).as_ptr()) == 0 {
                        DestroyMenu(child);
                        DestroyMenu(m);
                        return None;
                    }
                    continue;
                }
                // Win32 保留 0 表示取消，命令编号只在弹出菜单期间使用。
                AppendMenuW(m, flags, index + 1, wide(label).as_ptr());
            }
            // 菜单每次重新创建，只给当前选中的项设置系统单选圆点。
            if let Some(index) = radio {
                let pos = index as u32;
                CheckMenuRadioItem(m, pos, pos, pos, MF_BYPOSITION);
            }
            // 屏幕下方空间不足时优先向上弹出，避免遮住触发菜单的箭头。
            let params = exclude.map(|rc| TPMPARAMS {
                cbSize: size_of::<TPMPARAMS>() as u32,
                rcExclude: rc,
            });
            let result = TrackPopupMenuEx(
                m,
                TPM_RETURNCMD
                    | TPM_RIGHTBUTTON
                    | TPM_NONOTIFY
                    | if params.is_some() { TPM_VERTICAL } else { 0 },
                x,
                y,
                self.raw(),
                params.as_ref().map_or(null(), std::ptr::from_ref),
            );
            if result == 0 {
                self.consume_menu_dismissal();
            }
            DestroyMenu(m);
            (result as usize).checked_sub(1)
        }
    }
    // Windows 退出菜单循环后可能把用来取消菜单的按下消息留给原窗口。
    // 在恢复 GPUI 交互前只取走这一条，保留键盘、移动和后续点击。
    fn consume_menu_dismissal(self) {
        let mut msg = MSG::default();
        for (first, last) in [
            (WM_LBUTTONDOWN, WM_RBUTTONDBLCLK),
            (WM_NCLBUTTONDOWN, WM_NCRBUTTONDBLCLK),
        ] {
            unsafe {
                if PeekMessageW(&mut msg, self.raw(), first, last, PM_NOREMOVE | PM_NOYIELD) == 0 {
                    continue;
                }
                if matches!(
                    msg.message,
                    WM_LBUTTONDOWN
                        | WM_RBUTTONDOWN
                        | WM_LBUTTONDBLCLK
                        | WM_RBUTTONDBLCLK
                        | WM_NCLBUTTONDOWN
                        | WM_NCRBUTTONDOWN
                        | WM_NCLBUTTONDBLCLK
                        | WM_NCRBUTTONDBLCLK
                ) {
                    let kind = msg.message;
                    PeekMessageW(&mut msg, self.raw(), kind, kind, PM_REMOVE | PM_NOYIELD);
                }
                break;
            }
        }
    }
    pub fn choose_close(self) -> Option<(crate::settings::CloseAction, bool)> {
        use crate::{settings::CloseAction, tr};
        use windows_sys::Win32::UI::Controls::{
            TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TDCBF_CANCEL_BUTTON,
            TDF_ALLOW_DIALOG_CANCELLATION, TDF_USE_COMMAND_LINKS, TaskDialogIndirect,
        };
        const TRAY: i32 = 101;
        const EXIT: i32 = 102;
        let title = wide("GifCam GPUI");
        let question = wide(tr(
            "关闭主窗口时如何处理？",
            "What should happen when you close the main window?",
        ));
        let tray = wide(tr(
            "隐藏到系统托盘\n保留当前录制，点击通知区域的图标还原窗口。",
            "Hide to system tray\nKeep the recording. Click the notification area icon to restore the window.",
        ));
        let exit = wide(tr("退出程序", "Exit application"));
        let remember = wide(tr("记住我的选择", "Remember my choice"));
        let buttons = [
            TASKDIALOG_BUTTON {
                nButtonID: TRAY,
                pszButtonText: tray.as_ptr(),
            },
            TASKDIALOG_BUTTON {
                nButtonID: EXIT,
                pszButtonText: exit.as_ptr(),
            },
        ];
        let config = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            hwndParent: self.raw(),
            dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_USE_COMMAND_LINKS,
            dwCommonButtons: TDCBF_CANCEL_BUTTON,
            pszWindowTitle: title.as_ptr(),
            pszMainInstruction: question.as_ptr(),
            pszVerificationText: remember.as_ptr(),
            cButtons: buttons.len() as u32,
            pButtons: buttons.as_ptr(),
            nDefaultButton: TRAY,
            ..Default::default()
        };
        let (mut selected, mut checked) = (0, 0);
        if unsafe { TaskDialogIndirect(&config, &mut selected, null_mut(), &mut checked) } < 0 {
            self.error(tr(
                "无法显示关闭选项，已保留当前窗口。",
                "Cannot show close options. The window was kept open.",
            ));
            return None;
        }
        let action = match selected {
            TRAY => CloseAction::Tray,
            EXIT => CloseAction::Exit,
            _ => return None,
        };
        Some((action, checked != 0))
    }
    pub fn confirm_discard(self, show_reminder: bool) -> DiscardChoice {
        use crate::tr;
        use windows_sys::Win32::UI::Controls::{
            TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TD_WARNING_ICON,
            TDF_ALLOW_DIALOG_CANCELLATION, TaskDialogIndirect,
        };

        let title = wide(tr("警告", "Warning"));
        let message = wide(tr("当前录制尚未保存。", "Your recording is unsaved."));
        let detail = wide(tr("放弃后无法恢复。", "Discarding it cannot be undone."));
        let cancel = wide(tr("取消", "Cancel"));
        let discard = wide(tr("放弃", "Discard"));
        let buttons = [
            TASKDIALOG_BUTTON {
                nButtonID: IDCANCEL,
                pszButtonText: cancel.as_ptr(),
            },
            TASKDIALOG_BUTTON {
                nButtonID: IDOK,
                pszButtonText: discard.as_ptr(),
            },
        ];
        let mut reminder = Reminder::default();
        let mut config = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            // 从托盘或最小化状态发起框选时，确认框独立显示，取消后维持原窗口状态。
            hwndParent: if self.visible() && !self.minimized() {
                self.raw()
            } else {
                null_mut()
            },
            dwFlags: TDF_ALLOW_DIALOG_CANCELLATION,
            pszWindowTitle: title.as_ptr(),
            Anonymous1: TASKDIALOGCONFIG_0 {
                pszMainIcon: TD_WARNING_ICON,
            },
            pszMainInstruction: message.as_ptr(),
            pszContent: detail.as_ptr(),
            cButtons: buttons.len() as u32,
            pButtons: buttons.as_ptr(),
            nDefaultButton: IDOK,
            ..Default::default()
        };
        if show_reminder {
            config.pfCallback = Some(reminder_callback);
            config.lpCallbackData = (&raw mut reminder) as isize;
        }
        let mut selected = 0;
        let result = unsafe { TaskDialogIndirect(&config, &mut selected, null_mut(), null_mut()) };
        if result < 0 {
            self.error(tr(
                "无法显示确认对话框，已保留当前录制。",
                "Cannot show confirmation. Your recording was kept.",
            ));
            return DiscardChoice::Cancel;
        }
        match selected {
            IDOK if reminder.checked => DiscardChoice::DiscardAndRemember,
            IDOK => DiscardChoice::Discard,
            _ => DiscardChoice::Cancel,
        }
    }
    pub fn error(self, text: &str) {
        let text = wide(text);
        std::thread::spawn(move || unsafe {
            MessageBoxW(
                self.raw(),
                text.as_ptr(),
                windows_sys::w!("GifCam GPUI"),
                MB_OK | MB_ICONERROR,
            );
        });
    }
    pub fn show(self, visible: bool) {
        unsafe {
            ShowWindowAsync(
                self.raw(),
                if visible {
                    if self.minimized() {
                        SW_RESTORE
                    } else {
                        SW_SHOW
                    }
                } else {
                    SW_HIDE
                },
            );
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[derive(Default)]
struct Reminder {
    checkbox: HWND,
    checked: bool,
}

// 系统任务对话框的按钮可能嵌套在不同容器中，按屏幕坐标取最左侧按钮。
unsafe extern "system" fn find_action_button(child: HWND, data: LPARAM) -> i32 {
    unsafe {
        let mut class = [0u16; 32];
        let len = GetClassNameW(child, class.as_mut_ptr(), class.len() as i32);
        if !"Button"
            .encode_utf16()
            .eq(class[..len as usize].iter().copied())
        {
            return 1;
        }
        let button = &mut *(data as *mut HWND);
        let mut current = RECT::default();
        let mut previous = RECT::default();
        if GetWindowRect(child, &mut current) != 0
            && current.bottom > current.top
            && (button.is_null()
                || (GetWindowRect(*button, &mut previous) != 0 && current.left < previous.left))
        {
            *button = child;
        }
    }
    1
}

// 系统自带的验证文字无法单独定位。等系统完成布局后，只在左侧空白处加入复选框。
unsafe extern "system" fn reminder_callback(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    _: LPARAM,
    data: isize,
) -> i32 {
    use windows_sys::Win32::UI::Controls::{
        BST_CHECKED, TDN_BUTTON_CLICKED, TDN_CREATED, WC_BUTTONW,
    };
    unsafe {
        let state = data as *mut Reminder;
        match msg as i32 {
            TDN_CREATED => {
                let mut button: HWND = null_mut();
                EnumChildWindows(hwnd, Some(find_action_button), (&raw mut button) as LPARAM);
                let mut rect = RECT::default();
                if button.is_null() || GetWindowRect(button, &mut rect) == 0 {
                    return 0;
                }
                let body = FindWindowExW(hwnd, null_mut(), windows_sys::w!("DirectUIHWND"), null());
                let parent = if body.is_null() { hwnd } else { body };
                let mut origin = POINT {
                    x: rect.left,
                    y: rect.top,
                };
                ScreenToClient(parent, &mut origin);
                let left = (13 * GetDpiForWindow(hwnd) as i32 + 48) / 96;
                let width = origin.x - 2 * left;
                if width <= 0 {
                    return 0;
                }
                let label = wide(crate::tr("不再提醒", "Don't ask again"));
                let checkbox = CreateWindowExW(
                    0,
                    WC_BUTTONW,
                    label.as_ptr(),
                    WS_CHILD | WS_TABSTOP | (BS_AUTOCHECKBOX | BS_VCENTER) as u32,
                    left,
                    origin.y,
                    width,
                    rect.bottom - rect.top,
                    parent,
                    104 as HMENU,
                    null_mut(),
                    null(),
                );
                if !checkbox.is_null() {
                    (*state).checkbox = checkbox;
                    let font = SendMessageW(button, WM_GETFONT, 0, 0);
                    SendMessageW(checkbox, WM_SETFONT, font as WPARAM, 0);
                    ShowWindow(checkbox, SW_SHOWNOACTIVATE);
                }
            }
            TDN_BUTTON_CLICKED if wp == IDOK as usize && !(*state).checkbox.is_null() => {
                (*state).checked =
                    SendMessageW((*state).checkbox, BM_GETCHECK, 0, 0) == BST_CHECKED as isize;
            }
            _ => {}
        }
    }
    0
}

// 窗口沿客户区裁剪后，系统原本位于外侧的缩放热区也会被裁掉。
unsafe extern "system" fn resize_edges(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    unsafe {
        if msg == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(resize_edges), id);
        } else if msg == WM_NCHITTEST && IsZoomed(hwnd) == 0 {
            let mut p = POINT {
                x: lp as i16 as i32,
                y: (lp >> 16) as i16 as i32,
            };
            let mut rect = RECT::default();
            if ScreenToClient(hwnd, &mut p) != 0 && GetClientRect(hwnd, &mut rect) != 0 {
                let edge = (4. * GetDpiForWindow(hwnd) as f32 / 96.).round() as i32;
                let right = rect.right - 1 - p.x;
                let bottom = rect.bottom - 1 - p.y;
                if p.x.min(right).min(p.y).min(bottom) < edge {
                    let corner = edge * 2;
                    let hit = match (p.x < corner, right < corner, p.y < corner, bottom < corner) {
                        (true, _, true, _) => HTTOPLEFT,
                        (_, true, true, _) => HTTOPRIGHT,
                        (true, _, _, true) => HTBOTTOMLEFT,
                        (_, true, _, true) => HTBOTTOMRIGHT,
                        (true, _, _, _) => HTLEFT,
                        (_, true, _, _) => HTRIGHT,
                        (_, _, true, _) => HTTOP,
                        _ => HTBOTTOM,
                    };
                    return hit as LRESULT;
                }
            }
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

fn set_region(hwnd: HWND, shape: WindowShape) -> bool {
    unsafe {
        let Area { x, y, w, h } = shape.client;
        let frame = if shape.radius > 0 {
            let diameter = shape.radius * 2;
            CreateRoundRectRgn(x, y, x + w + 1, y + h + 1, diameter, diameter)
        } else {
            CreateRectRgn(x, y, x + w, y + h)
        };
        if frame.is_null() {
            return false;
        }
        if let Some(a) = shape.hole {
            let hole = CreateRectRgn(x + a.x, y + a.y, x + a.x + a.w, y + a.y + a.h);
            let ok = !hole.is_null() && CombineRgn(frame, frame, hole, RGN_DIFF) != 0;
            if !hole.is_null() {
                DeleteObject(hole);
            }
            if !ok {
                DeleteObject(frame);
                return false;
            }
        }
        let ok = SetWindowRgn(hwnd, frame, 1) != 0;
        // SetWindowRgn 成功后区域归系统所有。
        if !ok {
            DeleteObject(frame);
        }
        ok
    }
}

pub fn shift() -> bool {
    unsafe { GetAsyncKeyState(VK_SHIFT as i32) < 0 }
}

// WM_SETCURSOR 由系统同步发送，需要在窗口过程中直接处理，阻止静态控件恢复箭头。
unsafe extern "system" fn selection_cursor(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    cursor: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCHITTEST => return HTCLIENT as LRESULT,
            WM_SETCURSOR => {
                SetCursor(cursor as HCURSOR);
                return 1;
            }
            // 遮罩由合成器或分层位图绘制，阻止静态控件覆盖它。
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                ValidateRect(hwnd, null());
                return 0;
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

fn desktop() -> Area {
    unsafe {
        Area {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

pub enum Selection {
    Region(Area, bool),
    Window(TargetWindow),
}

// 框选窗口获得焦点后再隐藏原窗口，快速连按的第二次按键始终有接收方。
pub fn select(
    shortcut: crate::shortcuts::Binding,
    pick: &AtomicBool,
    previous: Option<Handle>,
    current: Option<TargetWindow>,
) -> Result<Option<Selection>> {
    unsafe {
        let screen = desktop();
        let mut preview = selection::SelectionOverlay::new(screen)?;
        let overlay = preview.hwnd;
        let cross = LoadCursorW(null_mut(), IDC_CROSS);
        if cross.is_null()
            || SetWindowSubclass(overlay, Some(selection_cursor), 1, cross as usize) == 0
        {
            anyhow::bail!(
                "{}",
                crate::tr("无法设置框选光标", "Cannot set the selection cursor")
            );
        }
        let mut windows = selection::WindowAreas::new(screen);
        let mut pointer = POINT::default();
        if GetCursorPos(&mut pointer) != 0 {
            preview.update(windows.at(pointer))?;
        }
        ShowWindow(overlay, SW_SHOW);
        SetForegroundWindow(overlay);
        SetFocus(overlay);
        // 悬停时选区内部已透明，提前捕获鼠标，避免单击穿透到底下的应用。
        SetCapture(overlay);
        if let Some(previous) = previous {
            previous.show(false);
        }
        SetCursor(cross);
        let print_keys = print_screen::PrintKeys::default();
        print_keys.set(overlay, shortcut.local_print_screen());
        let timer = SetTimer(overlay, 1, 16, None);
        let mut start = None::<(POINT, Area)>;
        let mut dragging = false;
        let dpi = GetDpiForWindow(overlay);
        let threshold =
            |metric| windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(metric, dpi).max(1);
        let (drag_x, drag_y) = (threshold(SM_CXDRAG), threshold(SM_CYDRAG));
        let mut ret = Ok(None);
        let mut msg = MSG::default();
        let mut grid = None::<picker::Grid>;
        let mut wait_release = false;
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.hwnd != overlay && !grid.as_ref().is_some_and(|g| g.hwnd() == msg.hwnd) {
                DispatchMessageW(&msg);
                continue;
            }
            let mut p = msg.pt;
            // 两种模式共用同一遮罩、键盘焦点和鼠标捕获。全局按键由主线程转发一次。
            if pick.swap(false, Relaxed)
                || print_keys.key(msg.message, msg.wParam).is_some()
                || (!shortcut.global
                    && matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN)
                    && msg.wParam != VK_SNAPSHOT as usize
                    && msg.lParam & (1 << 30) == 0
                    && shortcut.matches_virtual_key(msg.wParam as u16))
            {
                start = None;
                dragging = false;
                GetCursorPos(&mut p);
                if grid.take().is_some() {
                    SetWindowSubclass(overlay, Some(selection_cursor), 1, cross as usize);
                    SetCursor(cross);
                    windows = selection::WindowAreas::new(screen);
                    preview.update(windows.at(p))?;
                    // 返回时若仍按着左键，等松开后再接受下一次框选。
                    wait_release = GetAsyncKeyState(VK_LBUTTON as i32) < 0;
                } else {
                    let arrow = LoadCursorW(null_mut(), IDC_ARROW);
                    SetWindowSubclass(overlay, Some(selection_cursor), 1, arrow as usize);
                    SetCursor(arrow);
                    preview.update(Area::default())?;
                    match picker::open(overlay, p, current)? {
                        ControlFlow::Continue(panel) => grid = Some(panel),
                        ControlFlow::Break(target) => {
                            ret = Ok(target.map(Selection::Window));
                            break;
                        }
                    }
                }
                continue;
            }
            match msg.message {
                WM_SYSKEYDOWN if matches!(msg.wParam as u16, VK_MENU | VK_SNAPSHOT) => continue,
                WM_RBUTTONDOWN | WM_CLOSE | WM_CANCELMODE | WM_KILLFOCUS | WM_SYSKEYDOWN => break,
                WM_TIMER
                    if GetForegroundWindow() != overlay
                        || GetAsyncKeyState(VK_ESCAPE as i32) < 0 =>
                {
                    break;
                }
                WM_KEYDOWN if msg.wParam == VK_ESCAPE as usize => break,
                _ => {}
            }
            if let Some(panel) = &mut grid {
                if let ControlFlow::Break(target) = panel.input(&msg)? {
                    ret = Ok(target.map(Selection::Window));
                    break;
                }
                continue;
            }
            match msg.message {
                WM_MOUSEMOVE | WM_LBUTTONUP | WM_TIMER if wait_release => {
                    wait_release = GetAsyncKeyState(VK_LBUTTON as i32) < 0;
                }
                WM_LBUTTONDOWN => {
                    wait_release = false;
                    start = Some((p, windows.at(p)));
                    SetCapture(overlay);
                }
                WM_MOUSEMOVE | WM_LBUTTONUP | WM_TIMER => {
                    // 拖动跨过透明选区时也按当前指针位置刷新，松键后结束捕获。
                    let tick = msg.message == WM_TIMER;
                    if tick && GetCursorPos(&mut p) == 0 {
                        continue;
                    }
                    let released = msg.message == WM_LBUTTONUP
                        || (tick && GetAsyncKeyState(VK_LBUTTON as i32) >= 0);
                    let Some((s, window)) = start else {
                        let area = windows.at(p);
                        if tick && !released {
                            start = Some((p, area));
                            SetCapture(overlay);
                        }
                        if let Err(err) = preview.update(area) {
                            ret = Err(err);
                            break;
                        }
                        continue;
                    };
                    // 按下时锁定窗口；一旦开始拖动，回到起点也不再切回整窗选择。
                    let (w, h) = ((s.x - p.x).abs(), (s.y - p.y).abs());
                    dragging |= w >= drag_x || h >= drag_y;
                    let a = if dragging {
                        Area {
                            x: s.x.min(p.x),
                            y: s.y.min(p.y),
                            w,
                            h,
                        }
                    } else {
                        window
                    };
                    if released {
                        if a.w >= 8 && a.h >= 8 {
                            ret = Ok(Some(Selection::Region(a, shift())));
                        }
                        break;
                    }
                    if let Err(err) = preview.update(a) {
                        ret = Err(err);
                        break;
                    }
                }
                _ => {
                    DispatchMessageW(&msg);
                }
            }
        }
        print_keys.set(overlay, 0);
        KillTimer(overlay, timer);
        ReleaseCapture();
        drop(grid);
        RemoveWindowSubclass(overlay, Some(selection_cursor), 1);
        ret
    }
}
