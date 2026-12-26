use super::{Handle, wide};
use crate::tr;
use std::sync::LazyLock;
use windows_sys::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
    UI::{
        Shell::{
            DefSubclassProc, GetWindowSubclass, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP,
            NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIN_SELECT, NOTIFYICON_VERSION_4,
            NOTIFYICONDATAW, RemoveWindowSubclass, SetWindowSubclass, Shell_NotifyIconW,
        },
        WindowsAndMessaging::*,
    },
};

#[derive(Clone, Copy)]
pub enum TrayAction {
    Reveal,
    ShowFull,
    Record,
    Select,
    Settings,
    Exit,
}

const MENU: [(Option<TrayAction>, &str, &str); 7] = [
    (
        Some(TrayAction::ShowFull),
        "显示完整窗口",
        "Show full window",
    ),
    (None, "", ""),
    (
        Some(TrayAction::Record),
        "开始 / 停止录制",
        "Start / stop recording",
    ),
    (Some(TrayAction::Select), "框选区域", "Select region"),
    (None, "", ""),
    (Some(TrayAction::Settings), "设置", "Settings"),
    (Some(TrayAction::Exit), "退出程序", "Exit application"),
];
const ICON_ID: u32 = 1;
const TRAY_MESSAGE: u32 = WM_APP + 0x471;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
static TASKBAR_CREATED: LazyLock<u32> =
    LazyLock::new(|| unsafe { RegisterWindowMessageW(windows_sys::w!("TaskbarCreated")) });

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    }
}

fn ensure_icon(hwnd: HWND) -> bool {
    let mut icon = icon_data(hwnd);
    icon.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
    icon.uCallbackMessage = TRAY_MESSAGE;
    let tip = wide("GifCam GPUI");
    icon.szTip[..tip.len()].copy_from_slice(&tip);
    unsafe {
        // 复用 build.rs 中编号为 1 的应用图标。LR_SHARED 的句柄由系统管理。
        icon.hIcon = LoadImageW(
            GetWindowLongPtrW(hwnd, GWLP_HINSTANCE) as HINSTANCE,
            ICON_ID as *const u16,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_SHARED,
        );
        if icon.hIcon.is_null() {
            return false;
        }
        // 复用同一个图标，资源管理器重启或图标丢失时才重新添加。
        if Shell_NotifyIconW(NIM_MODIFY, &icon) != 0 {
            return true;
        }
        if Shell_NotifyIconW(NIM_ADD, &icon) == 0 {
            return false;
        }
        icon.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        Shell_NotifyIconW(NIM_SETVERSION, &icon);
    }
    true
}

fn remove_icon(hwnd: HWND) {
    unsafe {
        RemoveWindowSubclass(hwnd, Some(tray_proc), ICON_ID as usize);
        Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd));
    }
}

impl Handle {
    pub fn install_tray(self) -> bool {
        let hwnd = self.raw();
        let mut data = 0;
        unsafe {
            if *TASKBAR_CREATED == 0
                || (GetWindowSubclass(hwnd, Some(tray_proc), ICON_ID as usize, &mut data) == 0
                    && SetWindowSubclass(hwnd, Some(tray_proc), ICON_ID as usize, 0) == 0)
            {
                return false;
            }
        }
        ensure_icon(hwnd)
    }

    // 从窗口子类数据取出菜单项，0 表示没有命令，避免菜单回调重入 GPUI。
    pub fn take_tray_action(self) -> Option<TrayAction> {
        let mut data = 0;
        unsafe {
            if GetWindowSubclass(self.raw(), Some(tray_proc), ICON_ID as usize, &mut data) == 0
                || data == 0
                || SetWindowSubclass(self.raw(), Some(tray_proc), ICON_ID as usize, 0) == 0
            {
                return None;
            }
        }
        if data == MENU.len() + 1 {
            return Some(TrayAction::Reveal);
        }
        MENU.get(data - 1)?.0
    }

    fn tray_menu(self, mut point: POINT) -> Option<usize> {
        let items = MENU.map(|(action, zh, en)| {
            (
                tr(zh, en),
                if action.is_some() {
                    MF_STRING
                } else {
                    MF_SEPARATOR
                },
            )
        });
        unsafe {
            if point.x == -1 && point.y == -1 {
                GetCursorPos(&mut point);
            }
            SetForegroundWindow(self.raw());
            let result =
                self.track_menu::<()>(items.into_iter(), None, None, point.x, point.y, None);
            PostMessageW(self.raw(), WM_NULL, 0, 0);
            result
        }
    }
}

unsafe extern "system" fn tray_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    let window = Handle(hwnd as isize);
    unsafe {
        if msg == WM_NCDESTROY {
            remove_icon(hwnd);
        } else if msg == *TASKBAR_CREATED {
            if !ensure_icon(hwnd) && !window.visible() {
                SetWindowSubclass(hwnd, Some(tray_proc), ICON_ID as usize, MENU.len() + 1);
            }
        } else if msg == TRAY_MESSAGE && window.enabled() {
            let event = lp as u32 & 0xffff;
            let selection = match event {
                NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP => Some(MENU.len()),
                WM_CONTEXTMENU => window.tray_menu(POINT {
                    x: wp as i16 as i32,
                    y: (wp >> 16) as i16 as i32,
                }),
                WM_RBUTTONUP if lp as u32 >> 16 == 0 => window.tray_menu(POINT { x: -1, y: -1 }),
                _ => None,
            };
            if let Some(index) = selection {
                SetWindowSubclass(hwnd, Some(tray_proc), ICON_ID as usize, index + 1);
            }
            return 0;
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}
