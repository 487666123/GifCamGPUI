use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager,
    hotkey::{Code, HotKey, Modifiers},
};
use gpui::Keystroke;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub key: HotKey,
    pub global: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shortcuts {
    pub record: Binding,
    pub resume: Binding,
    pub visibility: Binding,
    pub select: Binding,
    pub border: Binding,
    pub new_recording: Binding,
    pub save: Binding,
    pub preview: Binding,
}

impl Default for Shortcuts {
    fn default() -> Self {
        let ctrl = |code, global| Binding {
            key: HotKey::new(Some(Modifiers::CONTROL), code),
            global,
        };
        Self {
            record: ctrl(Code::KeyR, true),
            resume: Binding {
                key: HotKey::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::KeyR),
                global: true,
            },
            visibility: Binding {
                key: HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyG),
                global: true,
            },
            select: ctrl(Code::KeyD, true),
            border: ctrl(Code::KeyB, false),
            new_recording: ctrl(Code::KeyN, false),
            save: ctrl(Code::KeyS, false),
            preview: ctrl(Code::KeyP, false),
        }
    }
}

impl Binding {
    // Ctrl、Alt、Shift 的八种组合各占一位，前台窗口只接收已绑定的截图键。
    pub fn local_print_screen(self) -> u8 {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_SHIFT};
        if self.global || self.key.key != Code::PrintScreen {
            return 0;
        }
        let mut index = 0;
        for (flag, bit) in [
            (Modifiers::ALT, MOD_ALT),
            (Modifiers::CONTROL, MOD_CONTROL),
            (Modifiers::SHIFT, MOD_SHIFT),
        ] {
            if self.key.mods.contains(flag) {
                index |= bit;
            }
        }
        1 << index
    }

    // 框选遮罩在独立的 Win32 线程上，没有 GPUI 的键盘事件。
    pub fn matches_virtual_key(self, vk: u16) -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
        let key = match vk {
            VK_SPACE => Code::Space,
            VK_RETURN => Code::Enter,
            VK_BACK => Code::Backspace,
            VK_PRIOR => Code::PageUp,
            VK_NEXT => Code::PageDown,
            VK_HOME => Code::Home,
            VK_END => Code::End,
            VK_UP => Code::ArrowUp,
            VK_DOWN => Code::ArrowDown,
            VK_LEFT => Code::ArrowLeft,
            VK_RIGHT => Code::ArrowRight,
            VK_INSERT => Code::Insert,
            VK_DELETE => Code::Delete,
            VK_APPS => Code::ContextMenu,
            VK_BROWSER_BACK => Code::BrowserBack,
            VK_BROWSER_FORWARD => Code::BrowserForward,
            _ => {
                let name = if (VK_F1..=VK_F24).contains(&vk) {
                    format!("F{}", vk - VK_F1 + 1)
                } else {
                    let ch = unsafe { MapVirtualKeyW(vk.into(), MAPVK_VK_TO_CHAR) };
                    let Some(ch) = char::from_u32(ch).filter(|c| !c.is_control()) else {
                        return false;
                    };
                    ch.to_string()
                };
                let Ok(key) = name.parse::<HotKey>() else {
                    return false;
                };
                key.key
            }
        };
        let mut mods = Modifiers::empty();
        for (key, flag) in [
            (VK_CONTROL, Modifiers::CONTROL),
            (VK_MENU, Modifiers::ALT),
            (VK_SHIFT, Modifiers::SHIFT),
        ] {
            mods.set(flag, unsafe { GetKeyState(key as i32) < 0 });
        }
        self.key.matches(mods, key)
    }

    pub fn name(self) -> String {
        let mut label = String::new();
        for (flag, text) in [
            (Modifiers::CONTROL, "Ctrl+"),
            (Modifiers::ALT, "Alt+"),
            (Modifiers::SHIFT, "Shift+"),
        ] {
            if self.key.mods.contains(flag) {
                label.push_str(text);
            }
        }
        if self.key.key == Code::PrintScreen {
            label.push_str("PrtSc");
            return label;
        }
        let code = self.key.key.to_string();
        label.push_str(code.trim_start_matches("Key").trim_start_matches("Digit"));
        label
    }

    pub fn valid(self) -> bool {
        let mods = self.key.mods;
        let key = self.key.key;
        // 按键范围由快捷键库决定，只排除与界面操作冲突的组合。
        !(mods.contains(Modifiers::META)
            || matches!(key, Code::Escape | Code::Tab)
            || (mods.is_empty() && matches!(key, Code::Space | Code::F1 | Code::F2 | Code::F3))
            || (mods == Modifiers::CONTROL
                && matches!(
                    key,
                    Code::KeyO | Code::KeyF | Code::KeyW | Code::KeyC | Code::KeyU
                ))
            || (mods == Modifiers::ALT && key == Code::F4))
    }
}

impl Shortcuts {
    fn bindings_mut(&mut self) -> [&mut Binding; 8] {
        [
            &mut self.record,
            &mut self.resume,
            &mut self.visibility,
            &mut self.select,
            &mut self.border,
            &mut self.new_recording,
            &mut self.save,
            &mut self.preview,
        ]
    }

    fn bindings(mut self) -> [Binding; 8] {
        self.bindings_mut().map(|binding| *binding)
    }

    pub fn local_print_screen(self) -> u8 {
        let mask = self
            .bindings()
            .into_iter()
            .fold(0, |mask, binding| mask | binding.local_print_screen());
        // 截图键没有常规按下事件，Shift + 新建也要在前台窗口注册。
        if self.new_recording.key.key == Code::PrintScreen
            && let Some(key) = self.disk_new_key()
        {
            mask | Binding { key, global: false }.local_print_screen()
        } else {
            mask
        }
    }

    pub fn disk_new_key(self) -> Option<HotKey> {
        // 显式配置优先；新建本身含 Shift 时仍执行普通新建。
        let key = self.new_recording.key;
        let shifted = HotKey::new(Some(key.mods | Modifiers::SHIFT), key.key);
        (!self.bindings().iter().any(|b| b.key == shifted)).then_some(shifted)
    }

    pub fn conflict(self, binding: Binding) -> bool {
        self.bindings()
            .iter()
            .filter(|b| b.key == binding.key)
            .count()
            > 1
    }

    pub fn has_conflicts(self) -> bool {
        self.bindings().into_iter().any(|b| self.conflict(b))
    }

    pub fn valid(self) -> bool {
        !self.has_conflicts() && self.bindings().into_iter().all(Binding::valid)
    }

    pub fn decode(mut value: serde_json::Value) -> Self {
        // 先保留全部合法键位（包括互换过的组合），再为缺失、损坏、重复的项补位。
        let mut keys = Self::default();
        let mut used = Vec::new();
        let mut missing = Vec::new();
        let mut new_key = keys.new_recording.key;
        for (name, slot) in [
            ("record", &mut keys.record),
            ("resume", &mut keys.resume),
            ("visibility", &mut keys.visibility),
            ("select", &mut keys.select),
            ("border", &mut keys.border),
            ("new_recording", &mut keys.new_recording),
            ("save", &mut keys.save),
            ("preview", &mut keys.preview),
        ] {
            let raw = value.get_mut(name).map(serde_json::Value::take);
            let candidate = raw.and_then(|v| serde_json::from_value::<Binding>(v).ok());
            if let Some(binding) = candidate.filter(|b| b.valid() && !used.contains(&b.key)) {
                if name == "new_recording" {
                    new_key = binding.key;
                }
                *slot = binding;
                used.push(binding.key);
            } else {
                missing.push(slot);
            }
        }
        // 保留 Shift + 新建。备用键仅在应用内生效，避免抢占其他程序的快捷键。
        used.push(HotKey::new(
            Some(new_key.mods | Modifiers::SHIFT),
            new_key.key,
        ));
        for slot in missing {
            if used.contains(&slot.key) {
                let mods = Some(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT);
                for code in [
                    Code::KeyB,
                    Code::KeyT,
                    Code::KeyG,
                    Code::KeyY,
                    Code::KeyJ,
                    Code::KeyL,
                    Code::KeyM,
                    Code::KeyI,
                    Code::KeyK,
                    Code::KeyH,
                ] {
                    let key = HotKey::new(mods, code);
                    if !used.contains(&key) {
                        *slot = Binding { key, global: false };
                        break;
                    }
                }
            }
            used.push(slot.key);
        }
        keys
    }

    fn global_keys(self) -> impl Iterator<Item = Binding> {
        self.bindings().into_iter().filter(|b| b.global)
    }
}

// 录入和主窗口匹配共用转换逻辑。GPUI 会将 Shift 加数字或标点转换成符号。
pub fn from_stroke(stroke: &Keystroke) -> Option<HotKey> {
    let m = stroke.modifiers;
    if m.platform || m.function {
        return None;
    }
    let mut mods = Modifiers::empty();
    mods.set(Modifiers::CONTROL, m.control);
    mods.set(Modifiers::ALT, m.alt);
    mods.set(Modifiers::SHIFT, m.shift);
    let key = stroke.key.as_str();
    let code = match key {
        "menu" => Code::ContextMenu,
        "back" => Code::BrowserBack,
        "forward" => Code::BrowserForward,
        _ => {
            let shifted = ")!@#$%^&*(~_+{}|:\"<>?";
            let plain = "0123456789`-=[]\\;',./";
            let key = if key.len() == 1
                && let Some(n) = shifted.find(key)
            {
                mods.insert(Modifiers::SHIFT);
                &plain[n..n + 1]
            } else {
                key
            };
            key.parse::<HotKey>().ok()?.key
        }
    };
    Some(HotKey::new(Some(mods), code))
}

#[derive(Default)]
pub struct GlobalKeys {
    manager: Option<GlobalHotKeyManager>,
    active: Vec<HotKey>,
}

impl GlobalKeys {
    pub fn suspend(&mut self) {
        if let Some(manager) = &self.manager {
            let _ = manager.unregister_all(&self.active);
        }
        self.active.clear();
    }

    // 先注册新增按键；失败时撤销本轮注册，保留之前可用的组合。
    fn apply(&mut self, shortcuts: Shortcuts) -> Result<(), Binding> {
        let wanted: Vec<_> = shortcuts.global_keys().map(|b| b.key).collect();
        if self.active == wanted {
            return Ok(());
        }
        let mut added = Vec::new();
        for binding in shortcuts
            .global_keys()
            .filter(|b| !self.active.contains(&b.key))
        {
            if self.manager.is_none() {
                self.manager = GlobalHotKeyManager::new().ok();
            }
            let manager = self.manager.as_ref().ok_or(binding)?;
            if manager.register(binding.key).is_err() {
                let _ = manager.unregister_all(&added);
                return Err(binding);
            }
            added.push(binding.key);
        }
        if let Some(manager) = &self.manager {
            for old in self.active.iter().filter(|key| !wanted.contains(key)) {
                let _ = manager.unregister(*old);
            }
        }
        self.active = wanted;
        // 清掉设置窗口打开、关闭和交换绑定时积压的旧事件。
        while GlobalHotKeyEvent::receiver().try_recv().is_ok() {}
        Ok(())
    }

    pub fn enabled(&self) -> bool {
        !self.active.is_empty()
    }

    // 只拒绝新设且注册失败的组合，原有键位临时被占用时仍允许保存其他设置。
    pub fn apply_changes(
        &mut self,
        previous: Shortcuts,
        mut shortcuts: Shortcuts,
        status: &mut String,
    ) -> Result<(), Binding> {
        let mut unavailable = Vec::new();
        while let Err(binding) = self.apply(shortcuts) {
            for (item, old) in shortcuts
                .bindings_mut()
                .into_iter()
                .zip(previous.bindings())
            {
                if *item == binding {
                    if old != binding {
                        return Err(binding);
                    }
                    item.global = false;
                }
            }
            unavailable.push(binding.name());
        }
        if !unavailable.is_empty() {
            *status = format!(
                "{}: {}",
                crate::tr(
                    "全局快捷键暂时不可用",
                    "Global shortcuts temporarily unavailable"
                ),
                unavailable.join(", ")
            );
        }
        Ok(())
    }

    pub fn restore(&mut self, shortcuts: Shortcuts, status: &mut String) {
        let _ = self.apply_changes(shortcuts, shortcuts, status);
    }

    // 注册状态只影响本次按键派发，不写回用户选择。
    pub fn effective(&self, mut shortcuts: Shortcuts) -> Shortcuts {
        for item in shortcuts.bindings_mut() {
            item.global &= self.active.contains(&item.key);
        }
        shortcuts
    }
}
