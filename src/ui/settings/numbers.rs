use super::{ACCENT, Customize, INK, LINE, MUTED, Page};
use crate::{
    icons::Icon,
    native::{Area, Handle},
    settings::{GifSettings, MAX_FPS, Settings},
};
use gpui::{prelude::*, *};
use gpui_base::input::{self, Input, InputAccessibility, InputEditorStyle, InputEvent, InputState};
use std::{collections::BTreeMap, rc::Rc};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Field {
    F1,
    F2,
    F3,
    Width,
    Height,
    Memory,
    Colors,
    Scale,
    Upscale,
    Fps,
    WebpQuality,
    WebpCompression,
    WebpScale,
    WebpFps,
    Mp4Bitrate,
    Mp4Scale,
    Mp4Fps,
    Mp4KeySeconds,
}

pub(super) const PRESETS: [Field; 3] = [Field::F1, Field::F2, Field::F3];

impl Field {
    pub(super) fn localize(self, state: &mut InputState, english: bool) {
        let (zh, en, _, _) = self.details();
        let label = if english { en } else { zh };
        state.set_accessibility(
            InputAccessibility::new(Some(Role::TextInput)).with_label(Some(label.into())),
        );
        state.on_context_menu(Rc::new(move |menu, caps, pos, w, cx| {
            let menu = menu
                .menu_with_disabled(
                    if english { "Cut" } else { "剪切" },
                    !caps.is_copyable() || !caps.is_editable(),
                    Box::new(input::Cut),
                )
                .menu_with_disabled(
                    if english { "Copy" } else { "复制" },
                    !caps.is_copyable(),
                    Box::new(input::Copy),
                )
                .menu_with_disabled(
                    if english { "Paste" } else { "粘贴" },
                    !caps.is_editable(),
                    Box::new(input::Paste),
                )
                .separator()
                .menu(
                    if english { "Select All" } else { "全选" },
                    Box::new(input::SelectAll),
                );
            let hwnd = Handle::new(w);
            let window = w.window_handle();
            // 退出 GPUI 事件回调后再进入 Win32 菜单循环，编辑命令交回当前输入框。
            cx.spawn(async move |cx| {
                if let Some(action) = hwnd.input_menu(menu, pos) {
                    cx.update(move |app| {
                        let _ = window.update(app, move |_, w, cx| w.dispatch_action(action, cx));
                    });
                }
            })
            .detach();
        }));
    }

    fn details(self) -> (&'static str, &'static str, u32, u32) {
        match self {
            Self::F1 => ("F1", "F1", 1, MAX_FPS),
            Self::F2 => ("F2", "F2", 1, MAX_FPS),
            Self::F3 => ("F3", "F3", 1, MAX_FPS),
            Self::Memory => ("帧内存上限", "Frame memory limit", 16, 65536),
            Self::Width => ("宽度", "Width", 64, 16384),
            Self::Height => ("高度", "Height", 64, 16384),
            Self::Colors => ("颜色上限", "Max colors", 2, 256),
            Self::Scale | Self::WebpScale | Self::Mp4Scale => ("导出缩放", "Scale", 10, 100),
            Self::Upscale => ("最近邻放大", "Upscale (nearest)", 100, 1000),
            Self::Fps => ("帧率上限", "FPS limit", 0, GifSettings::MAX_FPS),
            Self::WebpFps | Self::Mp4Fps => ("帧率上限", "FPS limit", 0, MAX_FPS),
            Self::Mp4Bitrate => ("目标视频码率", "Target video bitrate", 0, 80),
            Self::Mp4KeySeconds => ("关键帧间隔", "Keyframe interval", 1, 10),
            Self::WebpQuality => ("图像质量", "Quality", 0, 100),
            Self::WebpCompression => ("压缩等级", "Compression level", 0, 6),
        }
    }

    pub(super) fn initial(self, cfg: &Settings, width: u32, height: u32) -> u32 {
        match self {
            Self::F1 => cfg.fps[0],
            Self::F2 => cfg.fps[1],
            Self::F3 => cfg.fps[2],
            Self::Width => width,
            Self::Height => height,
            Self::Memory => cfg.limit_mb as u32,
            Self::Colors => cfg.gif.colors as u32,
            Self::Scale => cfg.gif.scale,
            Self::Upscale => cfg.gif.upscale,
            Self::Fps => cfg.gif.fps,
            Self::WebpQuality => cfg.webp.quality,
            Self::WebpCompression => cfg.webp.compression,
            Self::WebpScale => cfg.webp.scale,
            Self::WebpFps => cfg.webp.fps,
            Self::Mp4Bitrate => cfg.mp4.bitrate_mbps,
            Self::Mp4Scale => cfg.mp4.scale,
            Self::Mp4Fps => cfg.mp4.fps,
            Self::Mp4KeySeconds => cfg.mp4.key_seconds,
        }
    }
}

impl Customize {
    pub(super) fn inputs(
        cfg: &Settings,
        a: Area,
        min_dimension: i32,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> BTreeMap<Field, Entity<InputState>> {
        Page::ALL
            .into_iter()
            .flat_map(Page::fields)
            .map(|i| {
                let value = i.initial(
                    cfg,
                    a.w.max(min_dimension) as u32,
                    a.h.max(min_dimension) as u32,
                );
                let input = cx.new(|cx| {
                    let mut state = InputState::new(w, cx)
                        .default_value(value.to_string())
                        .validate(|s, _| s.len() <= 5 && s.bytes().all(|b| b.is_ascii_digit()));
                    if PRESETS.contains(&i) || matches!(i, Field::Width | Field::Height) {
                        state.set_text_align(TextAlign::Center, cx);
                    }
                    state.set_editor_style(InputEditorStyle {
                        foreground: rgb(INK).into(),
                        caret: rgb(INK).into(),
                        selection: rgba(0x3985ec55).into(),
                        ..Default::default()
                    });
                    i.localize(&mut state, cfg.english);
                    state
                });
                cx.subscribe(&input, move |s, _, event: &InputEvent, cx| {
                    match event {
                        InputEvent::Change if i == Field::Memory => s.auto_limit = false,
                        InputEvent::Focus => s.active = Some(i),
                        InputEvent::Blur if s.active == Some(i) => s.active = None,
                        _ => {}
                    }
                    cx.notify();
                })
                .detach();
                (i, input)
            })
            .collect()
    }

    pub(super) fn value(&self, i: Field, cx: &App) -> Option<u32> {
        self.inputs[&i].read(cx).value().parse().ok()
    }

    pub(super) fn field_details(&self, i: Field) -> (&'static str, u32, u32) {
        let (zh, en, mut lo, hi) = i.details();
        // 独立选区不受主窗口最小尺寸限制，保留框选时允许的小尺寸。
        if matches!(i, Field::Width | Field::Height) {
            lo = self.min_dimension;
        }
        (self.label(zh, en), lo, hi)
    }

    pub(super) fn checked_value(&self, i: Field, cx: &App) -> Option<u32> {
        let (_, lo, hi) = self.field_details(i);
        self.value(i, cx).filter(|n| (lo..=hi).contains(n))
    }

    pub(super) fn invalid(&self, i: Field, cx: &App) -> bool {
        if i == Field::Colors && self.mode.fixed_colors().is_some() {
            return false;
        }
        self.checked_value(i, cx).is_none()
    }

    pub(super) fn focus_number(&self, field: Field, w: &mut Window, cx: &mut Context<Self>) {
        self.inputs[&field].update(cx, |input, cx| input.focus(w, cx));
    }

    pub(super) fn put(&self, i: Field, n: u32, w: &mut Window, cx: &mut Context<Self>) {
        self.inputs[&i].update(cx, |input, cx| input.set_value(n.to_string(), w, cx));
    }

    pub(super) fn adjust(&mut self, i: Field, up: bool, w: &mut Window, cx: &mut Context<Self>) {
        let (_, lo, hi) = self.field_details(i);
        let current = self.value(i, cx);
        let n = current.unwrap_or(0);
        let next = (if up { n + 1 } else { n.saturating_sub(1) }).clamp(lo, hi);
        if current == Some(next) {
            return;
        }
        // 微调属于用户编辑，保留撤销历史，并由 Change 事件切换内存上限模式。
        self.inputs[&i].update(cx, |input, cx| input.replace_all(next.to_string(), w, cx));
        self.focus_number(i, w, cx);
    }

    pub(super) fn number(&self, i: Field, unit: &'static str, cx: &mut Context<Self>) -> Div {
        if i == Field::Colors
            && let Some(n) = self.mode.fixed_colors()
        {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_between()
                .h(px(38.))
                .px(px(12.))
                .rounded(px(7.))
                .border_1()
                .border_color(rgb(LINE))
                .bg(rgb(0xf3f6fa))
                .text_color(rgb(MUTED))
                .child(n.to_string())
                .child(self.label("固定", "Fixed"));
        }
        let active = self.active == Some(i);
        let error = self.invalid(i, cx);
        let (prefix, lo, hi) = self.field_details(i);
        let preset = PRESETS.contains(&i);
        let dimension = matches!(i, Field::Width | Field::Height);
        let n = self.value(i, cx).unwrap_or(0);
        let step = |up: bool| {
            let enabled = if up { n < hi } else { n > lo };
            let icon = if up { Icon::ChevronUp } else { Icon::Chevron };
            div()
                .id((if up { "up" } else { "down" }, i as usize))
                .flex_1()
                .w_full()
                .flex()
                .justify_center()
                .items_center()
                .when(enabled, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(rgb(0xe8edf4)))
                        .active(|s| s.bg(rgb(0xd8dfeb)))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.adjust(i, up, w, cx);
                        }))
                })
                .child(icon.draw(12., if enabled { MUTED } else { 0xc4cbd5 }))
        };
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .h(px(38.))
            .items_center()
            .rounded(px(7.))
            .border_1()
            .overflow_hidden()
            .border_color(rgb(if error || active { ACCENT } else { 0xcbd4df }))
            .bg(rgb(if error { 0xfff5f6 } else { 0xffffff }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .px(px(8.))
                    .when(preset, |d| {
                        d.child(
                            div()
                                .bg(rgb(0xeff2f6))
                                .rounded(px(4.))
                                .text_color(rgb(0x55657c))
                                .text_size(px(11.))
                                .font_family("Segoe UI")
                                .font_weight(FontWeight::SEMIBOLD)
                                .px(px(6.))
                                .py(px(2.))
                                .child(prefix),
                        )
                    })
                    .when(dimension, |d| {
                        d.child(
                            div()
                                .text_color(rgb(MUTED))
                                .text_size(px(12.))
                                .child(prefix),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .px(px(4.))
                            .cursor_text()
                            .font_family("Segoe UI")
                            .text_size(px(14.))
                            .line_height(rems(1.25))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |s, _, w, cx| {
                                    if !w.default_prevented() && s.active != Some(i) {
                                        s.focus_number(i, w, cx);
                                        w.prevent_default();
                                    }
                                }),
                            )
                            .child(Input::new(&self.inputs[&i])),
                    )
                    .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(unit)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w(px(24.))
                    .h_full()
                    .border_l_1()
                    .border_color(rgb(0xe4e9ef))
                    .child(step(true))
                    .child(step(false)),
            )
    }
}
