use super::Handle;
use futures::{StreamExt, channel::mpsc};
use gpui::{App, Keystroke, Modifiers, Window};
use std::cell::Cell;
use windows_sys::Win32::{
    Foundation::*,
    UI::{
        Input::KeyboardAndMouse::*,
        Shell::{DefSubclassProc, GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

const BASE: usize = 0x4730;

// Windows 的截图键可能只有抬起消息，GPUI 也没有这个键的名称映射。
// 仅在对应窗口位于前台时临时注册，失焦立即释放。全局绑定仍由全局快捷键库管理。
#[derive(Default)]
pub(super) struct PrintKeys {
    wanted: Cell<u8>,
    registered: Cell<u8>,
}

impl PrintKeys {
    pub(super) fn set(&self, hwnd: HWND, mask: u8) {
        if self.wanted.replace(mask) != mask {
            self.activate(hwnd, unsafe { GetForegroundWindow() == hwnd });
        }
    }

    fn activate(&self, hwnd: HWND, active: bool) {
        let wanted = if active { self.wanted.get() } else { 0 };
        let mut registered = self.registered.get();
        for mods in 0..8 {
            let bit = 1 << mods;
            if (registered ^ wanted) & bit == 0 {
                continue;
            }
            let id = (BASE + mods) as i32;
            unsafe {
                if wanted & bit == 0 {
                    UnregisterHotKey(hwnd, id);
                    registered &= !bit;
                } else if RegisterHotKey(hwnd, id, MOD_NOREPEAT | mods as u32, VK_SNAPSHOT.into())
                    != 0
                {
                    registered |= bit;
                }
            }
        }
        self.registered.set(registered);
    }

    pub(super) fn key(&self, msg: u32, wp: WPARAM) -> Option<u32> {
        if msg == WM_HOTKEY && (BASE..BASE + 8).contains(&wp) {
            let mods = wp - BASE;
            return (self.registered.get() & (1 << mods) != 0).then_some(mods as u32);
        }
        // 注册失败时仍接受系统送到当前窗口的按键抬起消息，已注册的组合避免重复触发。
        if !matches!(msg, WM_KEYUP | WM_SYSKEYUP) || wp != VK_SNAPSHOT as usize {
            return None;
        }
        let mut mods = 0;
        for (key, flag) in [
            (VK_MENU, MOD_ALT),
            (VK_CONTROL, MOD_CONTROL),
            (VK_SHIFT, MOD_SHIFT),
        ] {
            if unsafe { GetKeyState(key.into()) } < 0 {
                mods |= flag;
            }
        }
        (self.wanted.get() & !self.registered.get() & (1 << mods) != 0).then_some(mods)
    }
}

struct Input {
    keys: PrintKeys,
    tx: mpsc::UnboundedSender<u32>,
}

impl Handle {
    pub fn print_screen(self, mask: u8, w: &Window, cx: &App) {
        let hwnd = self.raw();
        let mut data = 0;
        unsafe {
            if GetWindowSubclass(hwnd, Some(input_proc), BASE, &mut data) == 0 {
                if mask == 0 {
                    return;
                }
                let (tx, mut rx) = mpsc::unbounded();
                let input = Box::new(Input {
                    keys: PrintKeys::default(),
                    tx,
                });
                data = Box::into_raw(input) as usize;
                if SetWindowSubclass(hwnd, Some(input_proc), BASE, data) == 0 {
                    drop(Box::from_raw(data as *mut Input));
                    return;
                }
                // 回到 GPUI 的事件循环派发，避免在窗口过程里重入界面更新。
                w.spawn(cx, async move |cx| {
                    while let Some(mods) = rx.next().await {
                        let key = Keystroke {
                            key: "printscreen".into(),
                            key_char: None,
                            modifiers: Modifiers {
                                control: mods & MOD_CONTROL != 0,
                                alt: mods & MOD_ALT != 0,
                                shift: mods & MOD_SHIFT != 0,
                                ..Default::default()
                            },
                        };
                        if cx
                            .update(|w, cx| {
                                if w.is_window_active() {
                                    w.dispatch_keystroke(key, cx);
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
            }
            (&*(data as *const Input)).keys.set(hwnd, mask);
        }
    }
}

unsafe extern "system" fn input_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    unsafe {
        let input = &*(data as *const Input);
        if msg == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(input_proc), id);
            input.keys.activate(hwnd, false);
            drop(Box::from_raw(data as *mut Input));
        } else if msg == WM_ACTIVATE {
            input.keys.activate(hwnd, wp as u16 != WA_INACTIVE as u16);
        } else if let Some(mods) = input.keys.key(msg, wp) {
            if GetForegroundWindow() == hwnd && IsWindowEnabled(hwnd) != 0 {
                let _ = input.tx.unbounded_send(mods);
            }
            return 0;
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}
