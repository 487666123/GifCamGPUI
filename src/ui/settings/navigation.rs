use super::{Customize, Dropdown, Field, Page, Slot};
use gpui::{Context, KeystrokeEvent, Window};

#[derive(Clone, Copy, PartialEq)]
enum Control {
    Number(Field),
    Select(Dropdown),
    Hardware,
    Shortcut(Slot),
    Global(Slot),
}

impl Page {
    pub(super) const ALL: [Self; 5] = [
        Self::General,
        Self::Gif,
        Self::Webp,
        Self::Mp4,
        Self::Shortcuts,
    ];

    // 控件顺序同时用于键盘导航、初始化和按页恢复默认值。
    fn controls(self) -> &'static [Control] {
        use Control::{Number, Select};
        use Field::*;
        match self {
            Self::General => &[
                Select(Dropdown::CloseAction),
                Select(Dropdown::Audio),
                Number(F1),
                Number(F2),
                Number(F3),
                Number(Width),
                Number(Height),
                Number(Memory),
            ],
            Self::Gif => &[
                Select(Dropdown::Palette),
                Number(Colors),
                Number(Scale),
                Select(Dropdown::Filter),
                Number(Upscale),
                Number(Fps),
            ],
            Self::Webp => &[
                Select(Dropdown::WebpMode),
                Number(WebpQuality),
                Number(WebpCompression),
                Number(WebpScale),
                Number(WebpFps),
            ],
            Self::Mp4 => &[
                Select(Dropdown::VideoPreset),
                Number(Mp4Bitrate),
                Number(Mp4Scale),
                Number(Mp4Fps),
                Select(Dropdown::Mp4Audio),
                Number(Mp4KeySeconds),
                Control::Hardware,
            ],
            Self::Shortcuts => &[
                Control::Shortcut(Slot::Record),
                Control::Global(Slot::Record),
                Control::Shortcut(Slot::Resume),
                Control::Global(Slot::Resume),
                Control::Shortcut(Slot::Select),
                Control::Global(Slot::Select),
                Control::Shortcut(Slot::Visibility),
                Control::Global(Slot::Visibility),
                Control::Shortcut(Slot::Border),
                Control::Global(Slot::Border),
                Control::Shortcut(Slot::New),
                Control::Global(Slot::New),
                Control::Shortcut(Slot::Save),
                Control::Global(Slot::Save),
                Control::Shortcut(Slot::Preview),
                Control::Global(Slot::Preview),
            ],
        }
    }

    pub(super) fn fields(self) -> impl Iterator<Item = Field> {
        self.controls().iter().filter_map(|c| match c {
            Control::Number(i) => Some(*i),
            _ => None,
        })
    }

    pub(super) fn shortcut_slots() -> impl Iterator<Item = Slot> {
        Self::Shortcuts.controls().iter().filter_map(|c| match c {
            Control::Shortcut(slot) => Some(*slot),
            _ => None,
        })
    }
}

impl Customize {
    fn focused(&self, w: &Window) -> Option<Control> {
        self.page
            .controls()
            .iter()
            .copied()
            .find(|control| match *control {
                Control::Number(field) => self.active == Some(field),
                Control::Select(kind) => self.dropdown_focus[kind as usize].is_focused(w),
                Control::Hardware => self.hardware_focus.is_focused(w),
                Control::Shortcut(slot) => self.shortcut_focus[slot as usize].is_focused(w),
                Control::Global(slot) => self.global_focus[slot as usize].is_focused(w),
            })
    }

    fn next_control(&self, reverse: bool, w: &mut Window, cx: &mut Context<Self>) {
        let order: Vec<_> = self
            .page
            .controls()
            .iter()
            .copied()
            .filter(|&c| c != Control::Number(Field::Colors) || self.mode.fixed_colors().is_none())
            .collect();
        let current = self.focused(w);
        let pos = order.iter().position(|&c| Some(c) == current);
        let len = order.len();
        let next = if reverse {
            (pos.unwrap_or(0) + len - 1) % len
        } else {
            (pos.unwrap_or(len - 1) + 1) % len
        };
        match order[next] {
            Control::Select(kind) => self.dropdown_focus[kind as usize].focus(w, cx),
            Control::Hardware => self.hardware_focus.focus(w, cx),
            Control::Number(i) => self.focus_number(i, w, cx),
            Control::Shortcut(slot) => self.shortcut_focus[slot as usize].focus(w, cx),
            Control::Global(slot) => self.global_focus[slot as usize].focus(w, cx),
        }
    }

    pub(super) fn key(&mut self, event: &KeystrokeEvent, w: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        // 拦截器没有按键重复标志，长按确认或取消不能继续操作下一层界面。
        if matches!(key, "enter" | "escape" | "space") && !self.held_actions.insert(key.to_owned())
        {
            cx.stop_propagation();
            w.prevent_default();
            return;
        }
        if let Some(slot) = self.capturing {
            self.end_capture();
            match key {
                "escape" => self.focus.focus(w, cx),
                "tab" => self.next_control(mods.shift, w, cx),
                _ => self.capture_key(slot, &event.keystroke, w, cx),
            }
            cx.stop_propagation();
            w.prevent_default();
            cx.notify();
            return;
        }
        if mods.control || mods.alt || mods.platform || (mods.shift && key != "tab") {
            return;
        }
        if let Some((kind, i)) = self.menu
            && key != "tab"
        {
            match key {
                "up" => self.menu = Some((kind, (i + kind.len() - 1) % kind.len())),
                "down" => self.menu = Some((kind, (i + 1) % kind.len())),
                "enter" | "space" => self.choose(kind, i, cx),
                "escape" => self.menu = None,
                _ => return,
            }
        } else {
            match (key, self.focused(w)) {
                ("enter" | "space", Some(Control::Shortcut(slot))) => {
                    self.start_capture(slot, w, cx)
                }
                ("enter" | "space", Some(Control::Global(slot))) => self.toggle_global(slot, w, cx),
                ("enter" | "space", Some(Control::Hardware)) => {
                    self.hardware_acceleration = !self.hardware_acceleration
                }
                ("enter" | "space" | "up" | "down", Some(Control::Select(kind))) => {
                    self.open_menu(kind, w, cx)
                }
                ("escape", _) => w.remove_window(),
                ("enter", _) => self.save(w, cx),
                ("tab", _) => {
                    self.menu = None;
                    self.next_control(mods.shift, w, cx);
                }
                ("up" | "down", Some(Control::Number(i))) => self.adjust(i, key == "up", w, cx),
                _ => return,
            }
        }
        cx.stop_propagation();
        w.prevent_default();
        cx.notify();
    }
}
