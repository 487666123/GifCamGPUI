use anyhow::{Result, ensure};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::ptr::{null, null_mut};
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
pub struct WindowShape {
    // 窗口区域以窗口左上角为原点，绘制和录制区以客户区为原点。
    client: Area,
    pub hole: Option<Area>,
}

#[derive(Clone, Copy)]
pub struct Handle(isize);

#[derive(Clone, Copy, PartialEq)]
pub struct TargetWindow {
    hwnd: isize,
    pid: u32,
}

pub type MenuEntry<T> = (Option<T>, String, bool);

pub struct Submenu<T> {
    pub parent: T,
    pub items: Vec<MenuEntry<T>>,
}

impl TargetWindow {
    pub fn hwnd(self) -> windows::Win32::Foundation::HWND {
        windows::Win32::Foundation::HWND(self.hwnd as _)
    }

    pub fn available(self) -> bool {
        let raw = self.hwnd as HWND;
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(raw, &mut pid);
            pid == self.pid && IsWindowVisible(raw) != 0 && IsIconic(raw) == 0
        }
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
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let target = TargetWindow {
            hwnd: hwnd as isize,
            pid,
        };
        if pid == 0
            || pid == std::process::id()
            || !target.available()
            || hwnd == GetShellWindow()
            || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0
        {
            return 1;
        }
        let mut hidden = 0u32;
        let _ = DwmGetWindowAttribute(
            target.hwnd(),
            DWMWA_CLOAKED,
            (&raw mut hidden).cast(),
            size_of::<u32>() as u32,
        );
        if hidden == 0 && GetWindowTextLengthW(hwnd) != 0 {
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
    pub fn enabled(self) -> bool {
        unsafe { IsWindowEnabled(self.raw()) != 0 }
    }
    pub fn outer(self) -> Area {
        let mut r = RECT::default();
        unsafe {
            GetWindowRect(self.raw(), &mut r);
        }
        Area::rect(r)
    }
    pub fn screen(self) -> Area {
        unsafe {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(
                MonitorFromWindow(self.raw(), MONITOR_DEFAULTTONEAREST),
                &mut info,
            );
            Area::rect(info.rcMonitor)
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
    pub fn window_list() -> Vec<(TargetWindow, String)> {
        let mut windows = Vec::<TargetWindow>::new();
        unsafe {
            EnumWindows(Some(list_window), (&raw mut windows) as LPARAM);
        }
        windows
            .into_iter()
            .filter_map(|target| {
                let title: String = target.title().chars().take(80).collect();
                (!title.trim().is_empty()).then(|| {
                    (
                        target,
                        title.replace('&', "&&").replace(['\t', '\r', '\n'], " "),
                    )
                })
            })
            .collect()
    }

    // 切换到紧凑面板时保持当前显示器，不把面板尺寸写回区域录制配置。
    pub fn panel(self, compact: bool) {
        unsafe {
            let hwnd = self.raw();
            SetWindowSubclass(hwnd, Some(resize_edges), 1, compact as usize);
            if !compact {
                return;
            }
            if IsZoomed(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            let outer = self.outer();
            let client = self.client();
            let scale = GetDpiForWindow(hwnd) as f32 / 96.;
            let w = (480. * scale).round() as i32 + outer.w - client.w;
            let h = (140. * scale).round() as i32 + outer.h - client.h;
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info);
            let work = info.rcWork;
            let x = outer.x.min(work.right - w).max(work.left);
            let y = outer.y.min(work.bottom - h).max(work.top);
            SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
        }
    }
    pub fn shape(self, last: &mut Option<WindowShape>, recording_window: bool) {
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
        let hole = recording_window.then(|| {
            let scale = unsafe { GetDpiForWindow(self.raw()) } as f32 / 96.;
            Area {
                x: 0,
                y: 0,
                ..client
            }
            .capture(scale)
        });
        let shape = WindowShape { client, hole };
        if *last != Some(shape) && set_region(self.raw(), shape) {
            *last = Some(shape);
        }
    }
    pub fn fit(self, area: Area) {
        unsafe {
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
    pub fn restore(self, [x, y, w, h]: [i32; 4]) {
        let point = POINT {
            x: x.saturating_add(12),
            y: y.saturating_add(12),
        };
        if (48..=32768).contains(&w)
            && (40..=32768).contains(&h)
            && unsafe { !MonitorFromPoint(point, MONITOR_DEFAULTTONULL).is_null() }
        {
            self.fit(Area { x, y, w, h });
        }
    }
    pub fn menu<T: Copy + PartialEq>(
        self,
        items: &[MenuEntry<T>],
        anchor: Option<f32>,
        radio: Option<T>,
        submenu: Option<&Submenu<T>>,
    ) -> Option<T> {
        let scale = unsafe { GetDpiForWindow(self.raw()) } as f32 / 96.;
        let (x, y) = if let Some(offset) = anchor {
            let a = self.area();
            (
                a.x + a.w + (8. * scale).round() as i32,
                a.y + (offset * scale).round() as i32,
            )
        } else {
            let client = self.client();
            (client.x + (8. * scale).round() as i32, client.y + client.h)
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
            let result = TrackPopupMenuEx(
                m,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                x,
                y,
                self.raw(),
                null(),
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
            hwndParent: self.raw(),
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
    compact: usize,
) -> LRESULT {
    unsafe {
        if msg == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(resize_edges), id);
        } else if compact != 0 {
            if msg == WM_SYSCOMMAND && matches!((wp as u32) & 0xfff0, SC_SIZE | SC_MAXIMIZE) {
                return 0;
            }
            if msg == WM_NCHITTEST {
                let hit = DefSubclassProc(hwnd, msg, wp, lp);
                return if (HTLEFT..=HTBOTTOMRIGHT).contains(&(hit as u32)) {
                    HTCLIENT as LRESULT
                } else {
                    hit
                };
            }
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
        // 按客户区设置直角外框，录制区单独镂空以允许鼠标穿透。
        let frame = CreateRectRgn(x, y, x + w, y + h);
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
        if msg == WM_SETCURSOR {
            SetCursor(cursor as HCURSOR);
            return 1;
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

// 选框使用独立线程的系统静态窗口，选区内镂空。关闭窗口即释放鼠标捕获。
pub fn select() -> Result<Option<(Area, bool)>> {
    unsafe {
        let (x, y, w, h) = (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        );
        use windows_sys::Win32::System::SystemServices::{SS_BLACKRECT, SS_NOTIFY};
        let overlay = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            windows_sys::w!("STATIC"),
            null(),
            WS_POPUP | SS_BLACKRECT | SS_NOTIFY,
            x,
            y,
            w,
            h,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        ensure!(
            !overlay.is_null(),
            "{}",
            crate::tr("不能创建选区窗口", "Cannot create selection window")
        );
        let cross = LoadCursorW(null_mut(), IDC_CROSS);
        if cross.is_null()
            || SetWindowSubclass(overlay, Some(selection_cursor), 1, cross as usize) == 0
        {
            DestroyWindow(overlay);
            anyhow::bail!(
                "{}",
                crate::tr("无法设置框选光标", "Cannot set the selection cursor")
            );
        }
        SetLayeredWindowAttributes(overlay, 0, 85, LWA_ALPHA);
        ShowWindow(overlay, SW_SHOW);
        SetForegroundWindow(overlay);
        SetFocus(overlay);
        SetCursor(cross);
        let timer = SetTimer(overlay, 1, 40, None);
        let mut start = None::<POINT>;
        let mut ret = None;
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            let mut p = POINT::default();
            GetCursorPos(&mut p);
            match msg.message {
                WM_RBUTTONDOWN | WM_CLOSE | WM_CANCELMODE | WM_KILLFOCUS | WM_SYSKEYDOWN => break,
                WM_TIMER
                    if GetForegroundWindow() != overlay
                        || GetAsyncKeyState(VK_ESCAPE as i32) < 0 =>
                {
                    break;
                }
                WM_TIMER => continue,
                WM_KEYDOWN if msg.wParam == VK_ESCAPE as usize => break,
                WM_LBUTTONDOWN => {
                    start = Some(p);
                    SetCapture(overlay);
                }
                WM_MOUSEMOVE | WM_LBUTTONUP if start.is_some() => {
                    let s = start.unwrap();
                    let a = Area {
                        x: s.x.min(p.x),
                        y: s.y.min(p.y),
                        w: (s.x - p.x).abs(),
                        h: (s.y - p.y).abs(),
                    };
                    if msg.message == WM_LBUTTONUP {
                        if a.w >= 8 && a.h >= 8 {
                            ret = Some((a, shift()));
                        }
                        break;
                    }
                    set_region(
                        overlay,
                        WindowShape {
                            client: Area { x: 0, y: 0, w, h },
                            hole: Some(Area {
                                x: a.x - x,
                                y: a.y - y,
                                ..a
                            }),
                        },
                    );
                }
                _ => {
                    DispatchMessageW(&msg);
                }
            }
        }
        KillTimer(overlay, timer);
        ReleaseCapture();
        RemoveWindowSubclass(overlay, Some(selection_cursor), 1);
        DestroyWindow(overlay);
        Ok(ret)
    }
}
