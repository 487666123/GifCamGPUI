use super::{ACCENT, Customize, Dropdown, Field, INK, MUTED, numbers::PRESETS};
use crate::{
    icons::Icon,
    settings::{MAX_FPS, Settings},
};
use gpui::{prelude::*, *};

impl Customize {
    fn heading_row(icon: Icon, title: &'static str) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .child(Self::heading(icon, title))
    }

    fn language(&self, cx: &mut Context<Self>) -> Div {
        Self::heading_row(Icon::Globe, self.label("界面语言", "Language")).child(
            div()
                .flex()
                .h(px(34.))
                .p(px(3.))
                .rounded(px(8.))
                .bg(rgb(0xedf0f5))
                .children(
                    ["简体中文", "English"]
                        .into_iter()
                        .enumerate()
                        .map(|(i, name)| {
                            let chosen = self.english == (i == 1);
                            div()
                                .id(("lang", i))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(4.))
                                .w(px(90.))
                                .h_full()
                                .rounded(px(6.))
                                .text_size(px(12.))
                                .text_color(rgb(MUTED))
                                .when(chosen, |d| {
                                    d.bg(white())
                                        .shadow_sm()
                                        .text_color(rgb(INK))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(Icon::Check.draw(13., ACCENT))
                                })
                                .when(!chosen, |d| d.hover(|s| s.text_color(rgb(INK))))
                                .child(name)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.focus.focus(w, cx);
                                    s.set_language(i == 1, w, cx);
                                    cx.notify();
                                }))
                        }),
                ),
        )
    }

    fn memory_heading(&self, cx: &mut Context<Self>) -> Div {
        let status = if self.auto_limit {
            format!(
                "{} · 25% · {} GB",
                self.label("自动", "Auto"),
                Settings::automatic_limit_mb() / 1024
            )
        } else {
            self.label("手动 · 恢复自动", "Manual · Use auto")
                .to_owned()
        };
        Self::heading(Icon::Memory, self.field_details(Field::Memory).0).child(
            div()
                .id("auto-limit")
                .flex_none()
                .px(px(7.))
                .rounded(px(5.))
                .text_size(px(12.))
                .font_weight(FontWeight::NORMAL)
                .bg(rgb(if self.auto_limit { 0xe8f5ed } else { 0xeff2f6 }))
                .text_color(rgb(if self.auto_limit { 0x19704b } else { MUTED }))
                .child(status)
                .when(!self.auto_limit, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.text_color(rgb(ACCENT)))
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.auto_limit = true;
                            s.put(Field::Memory, Settings::automatic_limit_mb() as u32, w, cx);
                            cx.notify();
                        }))
                }),
        )
    }

    pub(super) fn general_options(&self, cx: &mut Context<Self>) -> Div {
        let row = || div().flex().w_full().gap(px(12.));
        let group = || div().flex().flex_col().gap(px(8.));
        Self::page()
            .gap(px(12.))
            .child(self.language(cx))
            .child(
                Self::heading_row(
                    Icon::Window,
                    self.label("关闭主窗口时", "When closing the main window"),
                )
                .child(
                    div()
                        .w(px(186.))
                        .child(self.dropdown(Dropdown::CloseAction, cx)),
                ),
            )
            .child(
                Self::heading_row(
                    Icon::Audio,
                    self.label("录制声音（仅视频）", "Record audio (video only)"),
                )
                .child(div().w(px(186.)).child(self.dropdown(Dropdown::Audio, cx))),
            )
            .child(
                group()
                    .child(
                        Self::heading_row(
                            Icon::Gauge,
                            self.label("帧率预设", "Frame rate presets"),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(MUTED))
                                .child(format!("1 – {MAX_FPS} FPS")),
                        ),
                    )
                    .child(row().children(PRESETS.map(|i| self.number(i, "", cx)))),
            )
            .child(
                group()
                    .child(Self::heading(
                        Icon::Size,
                        self.label("录制尺寸", "Capture size"),
                    ))
                    .child(
                        row()
                            .child(self.number(Field::Width, "px", cx))
                            .child(self.number(Field::Height, "px", cx)),
                    ),
            )
            .child(
                group()
                    .child(self.memory_heading(cx))
                    .child(row().child(self.number(Field::Memory, "MB", cx))),
            )
    }
}
