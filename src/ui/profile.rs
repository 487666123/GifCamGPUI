use super::{dialog, format_size, header, window_frame};
use crate::{
    encode::{Output, Report},
    native::{Handle, Layout, WindowShape},
    tr,
};
use gpui::{prelude::*, *};
use std::sync::Arc;

struct Profile {
    shape: Option<WindowShape>,
    report: Arc<Report>,
    peak: u64,
    focus: FocusHandle,
}

pub fn profile(report: Arc<Report>, cx: &mut App) {
    let mut options = dialog(cx, 660., 420.);
    options.is_resizable = true;
    options.window_min_size = Some(size(px(490.), px(160.)));
    cx.open_window(options, move |w, cx| {
        Handle::new(w).setup();
        w.set_window_title(tr("GifCam GPUI · 帧统计", "GifCam GPUI · Profile"));
        let focus = cx.focus_handle();
        focus.focus(w, cx);
        let peak = report
            .stats
            .iter()
            .map(|row| row.bytes)
            .max()
            .unwrap_or(1)
            .max(1);
        cx.new(|_| Profile {
            shape: None,
            report,
            peak,
            focus,
        })
    })
    .detach_and_log_err(cx);
}

impl Render for Profile {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Handle::new(w).shape(&mut self.shape, Layout::Panel);
        let gif = self.report.format == Output::Gif;
        let mut title = format!(
            "{} {}   ·   {} {}   ·   {}",
            self.report.format.name(),
            tr("帧统计", "Profile"),
            self.report.stats.len(),
            tr("帧", "frames"),
            format_size(self.report.bytes)
        );
        if let Some(encoder) = self.report.encoder {
            title += &format!("   ·   {encoder}");
        }
        if gif {
            title += &format!(
                "   ·   {} {}/{}",
                tr("预编码", "Cached"),
                self.report.cached,
                self.report.selected
            );
        }
        let cell = |text: String| div().w(px(90.)).flex_none().child(text);
        window_frame(0xffffff, 0x50637c)
            .text_size(px(13.))
            .text_color(rgb(0x27303d))
            .font_family("Microsoft YaHei UI")
            .track_focus(&self.focus)
            .on_key_down(|e, w, _| {
                if e.keystroke.key == "escape" {
                    w.remove_window()
                }
            })
            .child(header(title))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .py_2()
                    .px_4()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(cell(tr("帧号", "Frame").into()))
                    .child(cell(tr("延时 (ms)", "Delay (ms)").into()))
                    .when(gif, |d| {
                        d.child(cell(tr("颜色数", "Colors").into()))
                            .child(cell(tr("透明占比", "Transparent").into()))
                    })
                    .child(cell(tr("大小", "Size").into())),
            )
            .child(
                uniform_list(
                    "profile",
                    self.report.stats.len(),
                    cx.processor(move |s, range: std::ops::Range<usize>, _, _| {
                        range
                            .map(|i| {
                                let r = &s.report.stats[i];
                                div()
                                    .flex()
                                    .items_center()
                                    .h(px(30.))
                                    .px_4()
                                    .bg(rgb(if i % 2 == 0 { 0xf6f8fa } else { 0xffffff }))
                                    .child(cell((i + 1).to_string()))
                                    .child(cell(if r.ms == 0 {
                                        "—".into()
                                    } else {
                                        r.ms.to_string()
                                    }))
                                    .when(gif, |d| {
                                        d.child(cell(r.colors.to_string()))
                                            .child(cell(format!("{:.1}%", r.transparent)))
                                    })
                                    .child(cell(format_size(r.bytes)))
                                    .child(
                                        div().flex_1().child(
                                            div()
                                                .h(px(10.))
                                                .rounded_sm()
                                                .bg(rgb(0x4284cc))
                                                .w(relative(r.bytes as f32 / s.peak as f32)),
                                        ),
                                    )
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1(),
            )
    }
}
