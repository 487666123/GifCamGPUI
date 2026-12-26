use super::{ACCENT, Customize, INK, LINE, MUTED};
use crate::{
    icons::Icon,
    shortcuts::{Binding, from_stroke},
};
use gpui::{prelude::*, *};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Slot {
    Record,
    Resume,
    Select,
    Visibility,
    Border,
    New,
    Save,
    Preview,
}

impl Customize {
    fn binding_mut(&mut self, slot: Slot) -> &mut Binding {
        match slot {
            Slot::Record => &mut self.shortcuts.record,
            Slot::Resume => &mut self.shortcuts.resume,
            Slot::Select => &mut self.shortcuts.select,
            Slot::Visibility => &mut self.shortcuts.visibility,
            Slot::Border => &mut self.shortcuts.border,
            Slot::New => &mut self.shortcuts.new_recording,
            Slot::Save => &mut self.shortcuts.save,
            Slot::Preview => &mut self.shortcuts.preview,
        }
    }

    pub(super) fn start_capture(&mut self, slot: Slot, w: &mut Window, cx: &mut Context<Self>) {
        self.shortcut_focus[slot as usize].focus(w, cx);
        self.capturing = Some(slot);
        self.shortcut_error = None;
        cx.notify();
    }

    pub(super) fn end_capture(&mut self) {
        if self.capturing.take().is_some() {
            self.shortcut_error = None;
        }
    }

    pub(super) fn toggle_global(&mut self, slot: Slot, w: &mut Window, cx: &mut Context<Self>) {
        self.global_focus[slot as usize].focus(w, cx);
        self.capturing = None;
        self.shortcut_error = None;
        let binding = self.binding_mut(slot);
        binding.global = !binding.global;
        cx.notify();
    }

    pub(super) fn capture_key(
        &mut self,
        slot: Slot,
        stroke: &Keystroke,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 允许暂时重复以便交换键位，保存前统一检查冲突。
        if let Some(key) = from_stroke(stroke)
            && (Binding { key, global: false }).valid()
        {
            self.binding_mut(slot).key = key;
            self.focus.focus(w, cx);
        } else {
            self.capturing = Some(slot);
            self.shortcut_error = Some(
                self.label(
                    "该按键已保留或不支持，请换一个组合。按 Esc 取消。",
                    "Reserved or unsupported key. Try another or press Esc.",
                )
                .into(),
            );
        }
    }

    fn shortcut_row(&self, slot: Slot, cx: &mut Context<Self>) -> Div {
        let (binding, icon, title) = match slot {
            Slot::Record => (
                self.shortcuts.record,
                Icon::Record,
                self.label("重新录制 / 停止", "Record new / stop"),
            ),
            Slot::Resume => (
                self.shortcuts.resume,
                Icon::Play,
                self.label("继续 / 停止", "Resume / stop"),
            ),
            Slot::Select => (
                self.shortcuts.select,
                Icon::Size,
                self.label("框选区域", "Select region"),
            ),
            Slot::Visibility => (
                self.shortcuts.visibility,
                Icon::Window,
                self.label("显示 / 隐藏界面", "Show / hide controls"),
            ),
            Slot::Border => (
                self.shortcuts.border,
                Icon::BorderOnly,
                self.label("切换边框模式", "Toggle outline"),
            ),
            Slot::New => (
                self.shortcuts.new_recording,
                Icon::New,
                self.label("新建", "New"),
            ),
            Slot::Save => (self.shortcuts.save, Icon::Save, self.label("保存", "Save")),
            Slot::Preview => (
                self.shortcuts.preview,
                Icon::Preview,
                self.label("预览", "Preview"),
            ),
        };
        let i = slot as usize;
        let capturing = self.capturing == Some(slot);
        let conflict = self.shortcuts.conflict(binding) || !binding.valid();
        let label = if capturing {
            self.label("请按下快捷键…", "Press a shortcut…").to_owned()
        } else {
            binding.name()
        };
        let key = div()
            .id(("shortcut", i))
            .track_focus(&self.shortcut_focus[i])
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .h(px(34.))
            .rounded(px(7.))
            .border_1()
            .border_color(rgb(if capturing || conflict { ACCENT } else { LINE }))
            .bg(rgb(if capturing { 0xfff5f6 } else { 0xffffff }))
            .text_color(rgb(if capturing { ACCENT } else { INK }))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .hover(|d| d.border_color(rgb(MUTED)))
            .focus(|d| d.border_color(rgb(ACCENT)))
            .child(label)
            .on_mouse_down_out(cx.listener(move |s, _, _, cx| {
                if s.capturing == Some(slot) {
                    s.end_capture();
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |s, _, w, cx| s.start_capture(slot, w, cx)));
        let global = div()
            .id(("global", i))
            .track_focus(&self.global_focus[i])
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .w(px(90.))
            .h(px(34.))
            .rounded(px(7.))
            .border_1()
            .border_color(transparent_black())
            .cursor_pointer()
            .hover(|d| d.bg(rgb(0xf3f6fa)))
            .focus(|d| d.border_color(rgb(ACCENT)))
            .child(Self::checkbox(binding.global))
            .child(self.label("全局", "Global"))
            .on_click(cx.listener(move |s, _, w, cx| s.toggle_global(slot, w, cx)));
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(Self::heading(icon, title).w(px(166.)).whitespace_nowrap())
            .child(key)
            .child(global)
    }

    pub(super) fn shortcut_options(&self, cx: &mut Context<Self>) -> Div {
        let error = self.shortcut_error.as_deref().or_else(|| {
            if self.shortcuts.has_conflicts() {
                Some(self.label(
                    "每个操作需要使用不同的快捷键。",
                    "Choose a different shortcut for each action.",
                ))
            } else if !self.shortcuts.valid() {
                Some(self.label(
                    "快捷键与保留按键冲突，请换一个组合。",
                    "A shortcut conflicts with a reserved key. Choose another combination.",
                ))
            } else {
                None
            }
        });
        Self::page()
            .gap(px(6.))
            .line_height(px(17.))
            .child(self.shortcut_row(Slot::Record, cx))
            .child(self.shortcut_row(Slot::Resume, cx))
            .child(self.shortcut_row(Slot::Select, cx))
            .child(self.shortcut_row(Slot::Visibility, cx))
            .child(self.shortcut_row(Slot::Border, cx))
            .child(self.shortcut_row(Slot::New, cx))
            .child(self.shortcut_row(Slot::Save, cx))
            .child(self.shortcut_row(Slot::Preview, cx))
            .child(if let Some(message) = error {
                div().text_size(px(12.)).text_color(rgb(ACCENT)).child(message.to_owned())
            } else {
                Self::hint(self.label(
                    "空格重新录制或停止。「继续」会追加到原录制末尾。",
                    "Space starts a new recording or stops. Resume appends to the current recording."
                ))
            })
            .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(self.label(
                "全局快捷键在其他程序中也生效。界面隐藏或最小化时，首次按录制快捷键只显示界面。",
                "Global shortcuts work in other apps. When hidden or minimized, the first record shortcut only shows the controls."
            )))
    }
}
