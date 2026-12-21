use super::window_frame;
use crate::{
    ENGLISH, Recorder,
    encode::Output,
    icons::{self, Icon, window_control},
    native::{self, BUTTON_HEIGHT, GAP, SIDE, TITLE, WindowShape},
    recorder::{Command, Operation},
    settings::Mode,
    tr,
};
use gpui::{prelude::*, *};
use std::{sync::atomic::Ordering::Relaxed, time::Instant};

pub(crate) struct SidebarScroll {
    from: Pixels,
    to: Pixels,
    started: Instant,
}

impl Recorder {
    fn popup(&mut self, save: bool, w: &mut Window, cx: &mut Context<Self>) {
        if !self.operation.idle() {
            return;
        }
        let cfg = &self.cfg;
        let mut items = vec![];
        let mut add = |command: Option<Command>, text: &str, checked: bool| {
            items.push((command, text.to_string(), checked))
        };
        if save {
            for (mode, zh, en) in Mode::ALL {
                add(Some(Command::Palette(mode)), tr(zh, en), mode == cfg.mode);
            }
            add(None, "", false);
            add(Some(Command::Profile), tr("帧统计", "Profile"), false);
            add(None, "", false);
            add(
                Some(Command::Save(Output::Avi)),
                tr("导出为 AVI…", "Export to AVI…"),
                false,
            );
            add(
                Some(Command::Save(Output::Mp4)),
                tr("导出为 MP4…", "Export to MP4…"),
                false,
            );
            add(
                Some(Command::Save(Output::Webp)),
                tr("导出为 WebP 动图…", "Export animated WebP…"),
                false,
            );
        } else {
            add(Some(Command::New), tr("新建\tCtrl+N", "New\tCtrl+N"), false);
            add(
                Some(Command::Open),
                tr("打开…\tCtrl+O", "Open…\tCtrl+O"),
                false,
            );
            add(None, "", false);
            for i in 0..cfg.fps.len() {
                add(
                    Some(Command::Rate(i)),
                    &format!("{} FPS\tF{}", cfg.fps[i], i + 1),
                    cfg.rate == i,
                );
            }
            add(None, "", false);
            add(
                Some(Command::Select),
                tr("框选区域\tCtrl+D", "Draw Selection\tCtrl+D"),
                false,
            );
            add(
                Some(Command::FullScreen),
                tr("全屏\tCtrl+F", "Full Screen\tCtrl+F"),
                self.full,
            );
            add(
                Some(Command::Cursor),
                tr("录制鼠标\tCtrl+C", "Capture Cursor\tCtrl+C"),
                cfg.cursor,
            );
            add(None, "", false);
            add(
                Some(Command::Disk),
                tr("硬盘缓存", "Store frames on disk"),
                cfg.disk,
            );
            add(
                Some(Command::Hotkey),
                tr("全局录制快捷键\tCtrl+R", "Global record shortcut\tCtrl+R"),
                cfg.hotkey,
            );
            add(
                Some(Command::Remember),
                tr("记住窗口位置和尺寸", "Remember position and size"),
                cfg.remember,
            );
            if cfg.skip_new_confirmation {
                add(
                    Some(Command::RestoreConfirmation),
                    tr("恢复新建时的放弃提醒", "Restore discard prompt for New"),
                    false,
                );
            }
        }
        let hwnd = self.hwnd;
        // 原生菜单对齐滚动后按钮的可见下沿。
        self.scroll = None;
        let Some(button) = self.sidebar.bounds_for_item(usize::from(save)) else {
            return;
        };
        let viewport = self.sidebar.bounds();
        let bottom = (button.bottom() + self.sidebar.offset().y).min(viewport.bottom());
        let anchor = f32::from(bottom - viewport.top());
        self.operation = Operation::Menu;
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            let command = hwnd.menu(&items, anchor);
            let shift = native::shift();
            let _ = this.update_in(cx, |s, w, cx| {
                s.operation = Operation::Idle;
                if let Some(command) = command {
                    s.action(command, shift, w, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if e.is_held {
            return;
        }
        let k = e.keystroke.key.as_str();
        let mods = e.keystroke.modifiers;
        if k == "escape" {
            if let Some(p) = self.operation.export() {
                p.cancel.store(true, Relaxed);
            } else if let Operation::Recording(rec) = &mut self.operation {
                rec.stop();
            } else if let Some(progress) = self.preparing() {
                progress.cancel.store(true, Relaxed);
            }
            return;
        }
        if k == "space" || (mods.control && k == "r" && !self.cfg.hotkey) {
            self.toggle(w, cx);
            return;
        }
        let command = if mods.control {
            match k {
                "n" => Command::New,
                "o" => Command::Open,
                "d" => Command::Select,
                "f" => Command::FullScreen,
                "c" => Command::Cursor,
                "u" => Command::Settings,
                "s" => Command::Save(Output::Gif),
                "p" => Command::Preview,
                _ => return,
            }
        } else {
            match k {
                "f1" => Command::Rate(0),
                "f2" => Command::Rate(1),
                "f3" => Command::Rate(2),
                _ => return,
            }
        };
        self.action(command, mods.shift, w, cx);
    }

    fn scroll_sidebar(&mut self, event: &ScrollEvent, w: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(w.line_height()).y;
        let limit = self.sidebar.max_offset().y;
        if delta == px(0.) || limit <= px(0.) {
            return;
        }
        let from = self.sidebar.offset().y;
        // 连续滚动累加目标位置，反向滚动立即从当前位置折返。
        let base = self
            .scroll
            .as_ref()
            .filter(|a| (a.to > from) == (delta > px(0.)))
            .map_or(from, |a| a.to);
        let to = (base + delta).clamp(-limit, px(0.));
        if event.delta.precise() || cx.reduce_motion() || from == to {
            self.scroll = None;
            self.sidebar.set_offset(point(px(0.), to));
        } else {
            self.scroll = Some(SidebarScroll {
                from,
                to,
                started: Instant::now(),
            });
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn animate_sidebar(&mut self, w: &Window) {
        let Some(scroll) = &self.scroll else {
            return;
        };
        let t = (scroll.started.elapsed().as_secs_f32() / 0.16).min(1.);
        let limit = self.sidebar.max_offset().y;
        let y = scroll.to + (scroll.from - scroll.to) * (1. - t).powi(3);
        self.sidebar
            .set_offset(point(px(0.), y.clamp(-limit, px(0.))));
        if t < 1. && limit > px(0.) {
            w.request_animation_frame();
        } else {
            self.scroll = None;
        }
    }

    fn action_button(
        &self,
        id: &'static str,
        icon: Icon,
        text: &'static str,
        command: Command,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let disabled =
            !self.operation.idle() || (command == Command::Preview && self.film.is_empty());
        sidebar_button(disabled)
            .id(id)
            .child(
                sidebar_content(icon, disabled, false)
                    .pr(sidebar_inset())
                    .child(div().flex_1().text_center().child(text)),
            )
            .when(!disabled, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(rgb(0xe7f1ff)))
                    .active(|s| s.bg(rgb(0xd4e5fb)))
                    .on_click(cx.listener(move |s, _, w, cx| s.action(command, false, w, cx)))
            })
    }
    fn split(&self, save: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let recording = self.operation.recording();
        let exporting = self.operation.export().is_some();
        let disabled = if save {
            self.film.is_empty() || !(self.operation.idle() || exporting)
        } else {
            !(self.operation.idle() || recording)
        };
        let text = if save {
            if exporting {
                tr("取消", "Cancel")
            } else {
                tr("保存", "Save")
            }
        } else if recording {
            tr("停止", "Stop")
        } else {
            tr("录制", "Rec")
        };
        let icon = match (save, recording, exporting) {
            (false, true, _) => Icon::Stop,
            (false, _, _) => Icon::Record,
            (true, _, true) => Icon::Cancel,
            _ => Icon::Save,
        };
        let accent = !save || exporting;
        let item = |id: &'static str, off: bool| {
            div()
                .id(id)
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .when(!off, |d| {
                    d.hover(|s| s.bg(rgb(if accent { 0xffedf1 } else { 0xe7f1ff })))
                        .active(|s| s.bg(rgb(if accent { 0xffd5df } else { 0xd4e5fb })))
                        .cursor_pointer()
                })
        };
        sidebar_button(disabled)
            .when(!save && recording, |d| {
                d.border_color(rgb(0xeb4362)).bg(rgb(0xffe6eb))
            })
            .id(if save { "save-split" } else { "record-split" })
            .on_aux_click(cx.listener(move |s, event: &ClickEvent, w, cx| {
                if event.is_right_click() {
                    s.popup(save, w, cx);
                }
            }))
            .child(
                item(if save { "save" } else { "record" }, disabled)
                    .flex_1()
                    .child(sidebar_content(icon, disabled, accent).child(text))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        if disabled {
                            return;
                        }
                        if !save {
                            s.toggle(w, cx);
                        } else if let Some(p) = s.operation.export() {
                            p.cancel.store(true, Relaxed);
                        } else {
                            s.action(Command::Save(Output::Gif), false, w, cx);
                        }
                    })),
            )
            .child(
                item(
                    if save { "save-menu" } else { "rec-menu" },
                    !self.operation.idle(),
                )
                .w(px(24.))
                .flex_none()
                .border_l_1()
                .border_color(rgb(0xcbd2dc))
                .child(Icon::Chevron.draw(
                    14.,
                    if !self.operation.idle() {
                        0xaab2bd
                    } else {
                        0x27374d
                    },
                ))
                .on_click(cx.listener(move |s, _, w, cx| s.popup(save, w, cx))),
            )
    }
}

fn sidebar_inset() -> Pixels {
    px(if ENGLISH.load(Relaxed) { 9. } else { 14. })
}

// 图标始终左对齐，文字由各按钮按是否带下拉箭头排版。
fn sidebar_content(icon: Icon, disabled: bool, accent: bool) -> Div {
    let color = if disabled {
        0x929ca9
    } else if accent {
        0xe12c53
    } else {
        0x314f74
    };
    div()
        .flex_1()
        .h_full()
        .flex()
        .items_center()
        .pl(sidebar_inset())
        .gap(px(5.))
        .whitespace_nowrap()
        .text_color(rgb(if disabled { 0x929ca9 } else { 0x182538 }))
        .child(icon.draw(16., color))
}

fn sidebar_button(disabled: bool) -> Div {
    div()
        .w_full()
        .h(px(BUTTON_HEIGHT))
        .flex_none()
        .flex()
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .rounded(px(5.))
        .overflow_hidden()
        .border_1()
        .border_color(rgb(if disabled { 0xcbd2dc } else { 0x9caabd }))
        .bg(rgb(if disabled { 0xf5f7fa } else { 0xffffff }))
}

// 内框与 Win32 镂空共用物理坐标，避免布局取整改变线宽。
fn capture_frame(shape: Option<WindowShape>, color: u32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |_, _, w, _| {
            let Some(a) = shape.and_then(|s| s.hole) else {
                return;
            };
            let scale = w.scale_factor();
            let physical = |n: i32| px(n as f32 / scale);
            let hole = Bounds::new(
                point(physical(a.x), physical(a.y)),
                size(physical(a.w), physical(a.h)),
            );
            w.paint_quad(fill(hole.dilate(physical(1)), rgb(color)));
        },
    )
    .absolute()
    .size_full()
}

impl Render for Recorder {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.animate_sidebar(window);
        self.hwnd.shape(&mut self.shape, true);
        let a = if self.full {
            self.hwnd.screen()
        } else {
            self.hwnd.area()
        };
        let recording = self.operation.recording();
        let stats = if let Operation::Recording(rec) = &self.operation {
            format!(
                "{} {} · {:.1} s",
                rec.count.load(Relaxed),
                tr("帧", "frames"),
                rec.started.elapsed().as_secs_f32()
            )
        } else if let Some(p) = self.operation.export().or_else(|| self.preparing()) {
            format!(
                "{} {}%",
                if self.operation.export().is_some() {
                    tr("正在导出", "Exporting")
                } else {
                    tr("正在生成 GIF", "Preparing GIF")
                },
                p.done.load(Relaxed) * 100 / self.film.len().max(1)
            )
        } else {
            self.status.clone()
        };
        let label = format!(
            "{}{} × {}   ·   {} FPS{}     {}",
            if self.full {
                tr("全屏  ", "Full screen  ")
            } else {
                ""
            },
            a.w,
            a.h,
            self.cfg.fps[self.cfg.rate],
            if self.cfg.cursor {
                tr("  ·  鼠标", "  ·  Cursor")
            } else {
                ""
            },
            stats
        );
        let maximize = if window.is_maximized() {
            Icon::Restore
        } else {
            Icon::Maximize
        };
        let rim = if recording { 0xe32952 } else { 0x50637c };
        window_frame(0xf1f4f8, rim)
            .text_color(rgb(0x171b23))
            .font_family("Microsoft YaHei UI")
            .text_size(px(14.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_drop(cx.listener(|s, paths: &ExternalPaths, w, cx| {
                if let Some(p) = paths.0.first() {
                    s.open(Some(p.clone()), w, cx);
                }
            }))
            .child(
                div()
                    .w_full()
                    .h(px(TITLE - 1.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .bg(rgb(0xf9fafc))
                    .border_b_1()
                    .border_color(rgb(0xc6cfdb))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .pl(px(9.))
                            .gap_2()
                            .window_control_area(WindowControlArea::Drag)
                            .child(icons::logo())
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .whitespace_nowrap()
                                    .child("GifCam GPUI"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .pl_1()
                                    .text_size(px(12.))
                                    .text_color(rgb(0x505865))
                                    .child(label),
                            ),
                    )
                    .child(
                        window_control("min", Icon::Minimize)
                            .on_click(|_, w, _| w.minimize_window()),
                    )
                    .child(window_control("max", maximize).on_click(|_, w, _| w.zoom_window()))
                    .child(window_control("close", Icon::Close).on_click(cx.listener(
                        |s, _, w, cx| {
                            if s.can_close(w, cx) {
                                w.remove_window()
                            }
                        },
                    ))),
            )
            .child(
                div().flex_1().min_h_0().flex().justify_end().child(
                    div()
                        .id("sidebar")
                        .w(px(SIDE - 1.))
                        .h_full()
                        .min_h_0()
                        .overflow_hidden()
                        .track_scroll(&self.sidebar)
                        .on_scroll(cx.listener(Self::scroll_sidebar))
                        .on_mouse_down(MouseButton::Left, cx.listener(|s, _, _, _| s.scroll = None))
                        .pl(px(8.))
                        .pr(px(GAP))
                        .py(px(GAP))
                        .gap(px(GAP))
                        .flex()
                        .flex_col()
                        .justify_start()
                        .child(self.split(false, cx))
                        .child(self.split(true, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_h(px(BUTTON_HEIGHT * 2. + GAP))
                                .flex()
                                .flex_col()
                                .justify_end()
                                .gap(px(GAP))
                                .child(self.action_button(
                                    "preview",
                                    Icon::Preview,
                                    tr("预览", "Preview"),
                                    Command::Preview,
                                    cx,
                                ))
                                .child(self.action_button(
                                    "settings",
                                    Icon::Settings,
                                    tr("设置", "Settings"),
                                    Command::Settings,
                                    cx,
                                )),
                        ),
                ),
            )
            .child(capture_frame(self.shape, rim))
    }
}
