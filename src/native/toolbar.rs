use super::{Area, Handle, TOOLBAR_MARGIN, wide};
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{
        Controls::{
            TOOLTIPS_CLASSW, TTDT_INITIAL, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_DELTOOLW,
            TTM_SETDELAYTIME, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
        },
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{GetCapture, ReleaseCapture},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

// 原生提示可以显示在悬浮条外，避免被窗口的高度和圆角裁掉。
pub struct ToolbarTips {
    owner: Handle,
    buttons: HRGN,
    hwnd: HWND,
    excluded: bool,
    tools: Vec<(Area, String)>,
    // 提示控件由所属窗口销毁，注册期间保持文本指针有效。
    text: Vec<Vec<u16>>,
}

impl ToolbarTips {
    pub fn new(owner: Handle) -> Self {
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                TOOLTIPS_CLASSW,
                null_mut(),
                WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX,
                0,
                0,
                0,
                0,
                owner.raw(),
                null_mut(),
                null_mut(),
                null_mut(),
            );
            if !hwnd.is_null() {
                SendMessageW(hwnd, TTM_SETDELAYTIME, TTDT_INITIAL as usize, 350);
            }
            let buttons = CreateRectRgn(0, 0, 0, 0);
            if !buttons.is_null() {
                SetWindowSubclass(owner.raw(), Some(toolbar_proc), 1, buttons as usize);
            }
            Self {
                owner,
                buttons,
                hwnd,
                excluded: !hwnd.is_null() && Handle(hwnd as isize).exclude(true),
                tools: Vec::new(),
                text: Vec::new(),
            }
        }
    }

    pub fn update(&mut self, tools: Vec<(Area, String)>, recording: bool) {
        if self.tools == tools {
            return;
        }
        // 拖动和快捷键提示共用实际按钮边界，禁用的按钮也不触发拖动。
        if !self.buttons.is_null() {
            unsafe {
                SetRectRgn(self.buttons, 0, 0, 0, 0);
                for (a, _) in &tools {
                    let r = CreateRectRgn(a.x, a.y, a.x + a.w, a.y + a.h);
                    if !r.is_null() {
                        CombineRgn(self.buttons, self.buttons, r, RGN_OR);
                        DeleteObject(r);
                    }
                }
            }
        }
        self.tools = tools;
        if self.hwnd.is_null() {
            return;
        }
        let mut info = TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_SUBCLASS,
            hwnd: self.owner.raw(),
            ..Default::default()
        };
        unsafe {
            for id in 1..=self.text.len() {
                info.uId = id;
                SendMessageW(self.hwnd, TTM_DELTOOLW, 0, (&raw mut info) as LPARAM);
            }
            if recording && !self.excluded {
                self.text.clear();
                return;
            }
            self.text = self.tools.iter().map(|(_, label)| wide(label)).collect();
            for (index, (area, _)) in self.tools.iter().enumerate() {
                info.uId = index + 1;
                info.rect = RECT {
                    left: area.x,
                    top: area.y,
                    right: area.x + area.w,
                    bottom: area.y + area.h,
                };
                info.lpszText = self.text[index].as_mut_ptr();
                SendMessageW(self.hwnd, TTM_ADDTOOLW, 0, (&raw mut info) as LPARAM);
            }
        }
    }
}

impl Drop for ToolbarTips {
    fn drop(&mut self) {
        if !self.buttons.is_null() {
            unsafe {
                RemoveWindowSubclass(self.owner.raw(), Some(toolbar_proc), 1);
                DeleteObject(self.buttons);
            }
        }
    }
}

// 两个方向独立吸附，沿边拖动时另一轴仍可自由移动。
fn snap(rect: &mut RECT, work: RECT, scale: f32) {
    let px = |value: f32| (value * scale).round() as i32;
    let align = |pos: i32, start: i32, end: i32| {
        let space = (end - start).max(0);
        let center = start + space / 2;
        let inset = px(TOOLBAR_MARGIN).min(space / 2);
        let edge = if pos < center {
            start + inset
        } else {
            start + space - inset
        };
        let distance = (pos - center).abs();
        if distance <= px(10.) && distance <= (pos - edge).abs() {
            center
        } else if pos <= start + inset + px(16.) || pos >= end - inset - px(16.) {
            edge
        } else {
            pos
        }
    };
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let x = align(rect.left, work.left, work.right - width);
    let y = align(rect.top, work.top, work.bottom - height);
    *rect = RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    };
}

unsafe extern "system" fn toolbar_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    buttons: usize,
) -> LRESULT {
    unsafe {
        let draggable = |x, y| PtInRegion(buttons as HRGN, x, y) == 0;
        match msg {
            WM_SETCURSOR if wp == hwnd as usize && lp as u16 == HTCLIENT as u16 => {
                let mut p = POINT::default();
                if GetCursorPos(&mut p) != 0
                    && ScreenToClient(hwnd, &mut p) != 0
                    && draggable(p.x, p.y)
                {
                    SetCursor(LoadCursorW(null_mut(), IDC_HAND));
                    return 1;
                }
            }
            WM_LBUTTONDOWN if draggable(lp as i16 as i32, (lp >> 16) as i16 as i32) => {
                let dpi = GetDpiForWindow(hwnd).max(1) as usize;
                // 让 GPUI 先处理输入框外点击并捕获鼠标，拖动期间仅接管移动消息。
                let result = DefSubclassProc(hwnd, msg, wp, lp);
                if GetCapture() == hwnd {
                    SetWindowSubclass(hwnd, Some(drag_proc), dpi, lp as usize);
                }
                return result;
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(toolbar_proc), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

// 临时子类只在按住左键时存在。用按下时的客户区坐标和 DPI 计算绝对位置，
// 避免每次小幅移动都被吸附抵消，导致从默认位置拖不出来。
unsafe extern "system" fn drag_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    start_dpi: usize,
    anchor: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEMOVE if GetCapture() == hwnd => {
                let mut p = POINT::default();
                let mut rect = RECT::default();
                if GetCursorPos(&mut p) == 0 || GetWindowRect(hwnd, &mut rect) == 0 {
                    return 0;
                }
                let previous = (rect.left, rect.top);
                let dpi = GetDpiForWindow(hwnd) as f32;
                let offset = |n: usize| (n as i16 as f32 * dpi / start_dpi as f32).round() as i32;
                let x = p.x - offset(anchor);
                let y = p.y - offset(anchor >> 16);
                rect.right += x - rect.left;
                rect.bottom += y - rect.top;
                rect.left = x;
                rect.top = y;
                let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
                let mut info = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(monitor, &mut info) != 0 {
                    snap(&mut rect, info.rcWork, dpi / 96.);
                }
                if previous != (rect.left, rect.top) {
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        rect.left,
                        rect.top,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE,
                    );
                }
                return 0;
            }
            WM_LBUTTONUP | WM_CAPTURECHANGED | WM_CANCELMODE | WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(drag_proc), start_dpi);
                if msg != WM_LBUTTONUP && GetCapture() == hwnd {
                    ReleaseCapture();
                }
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}
