use super::{
    controls::{ButtonStyle, SplitLayout},
    toolbar, window_frame,
};
use crate::{
    ENGLISH, Recorder,
    capture::CaptureMode,
    encode::Output,
    icons::{self, Icon, window_control},
    native::{self, BUTTON_HEIGHT, GAP, SIDE, TITLE, WindowShape},
    recorder::{Command, Operation},
    settings::DefaultFormat,
    shortcuts, tr,
};
use gpui::{prelude::*, *};
use std::{sync::atomic::Ordering::Relaxed, time::Instant};

pub(super) const MENU_WIDTH: f32 = 24.;

pub(super) fn auto_copy_label() -> &'static str {
    tr("自动复制", "Auto-copy")
}

pub(crate) struct SidebarScroll {
    from: Pixels,
    to: Pixels,
    started: Instant,
}

impl Recorder {
    // 仅完整录制框在停录后切换主按钮；悬浮条始终从菜单选择续录。
    fn show_resume(&self) -> bool {
        self.layout() == native::Layout::Frame
            && self.film.has_recording
            && !self.operation.recording()
    }

    pub(super) fn audio_meter(&self, dark: bool) -> Option<Div> {
        let Operation::Recording(rec) = &self.operation else {
            return None;
        };
        if self.cfg.audio == crate::settings::AudioSource::Off {
            return None;
        }
        let level = rec.displayed_level;
        Some(
            div()
                .flex_none()
                .w(px(36.))
                .h(px(5.))
                .rounded(px(2.5))
                .bg(rgb(if dark { 0x48586d } else { 0xd1dae6 }))
                .child(div().h_full().w(relative(level)).rounded(px(2.5)).bg(rgb(
                    if level > 0.95 {
                        0xee7846
                    } else if dark {
                        0x50d6a0
                    } else {
                        0x09895d
                    },
                ))),
        )
    }

    pub(super) fn stats(&self) -> String {
        if matches!(self.operation, Operation::Opening) {
            tr("正在打开…", "Opening…").into()
        } else if let Operation::Recording(rec) = &self.operation {
            format!(
                "{} {} · {:.1} s",
                rec.count(),
                tr("帧", "frames"),
                rec.elapsed().as_secs_f32()
            )
        } else if let Some(p) = self.operation.export().or_else(|| self.preparing()) {
            format!(
                "{} {}%",
                if self.operation.export().is_some() {
                    tr("正在导出", "Exporting")
                } else {
                    match self.cfg.default_format {
                        DefaultFormat::Gif => tr("正在生成 GIF", "Preparing GIF"),
                        DefaultFormat::Webp => tr("正在生成 WebP", "Preparing WebP"),
                        DefaultFormat::Mp4 => tr("正在生成 MP4", "Preparing MP4"),
                    }
                },
                p.percent(self.film.len())
            )
        } else {
            self.status.clone()
        }
    }

    fn window_items(&self) -> Vec<native::MenuEntry<Command>> {
        native::Handle::window_list()
            .into_iter()
            .map(|(target, title)| {
                (
                    Some(Command::SelectWindow(target)),
                    target.menu_title(&title),
                    self.mode == CaptureMode::Window(target),
                )
            })
            .collect()
    }

    pub(crate) fn pick_window(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let items = self.window_items();
        if items.is_empty() {
            self.hwnd.error(tr(
                "没有可录制的窗口，请先打开目标窗口。",
                "Open a window to capture first.",
            ));
            return;
        }
        let radio = match self.mode {
            CaptureMode::Window(target) => Some(Command::SelectWindow(target)),
            _ => None,
        };
        self.show_menu(items, false, radio, None, w, cx);
    }

    fn popup(&mut self, save: bool, w: &mut Window, cx: &mut Context<Self>) {
        if !self.operation.idle() {
            return;
        }
        let cfg = &self.cfg;
        let mut items = vec![];
        let mut add = |command: Option<Command>, text: &str, checked: bool| {
            items.push((command, text.to_string(), checked))
        };
        let frame = self.layout() == native::Layout::Frame;
        let has_content = !self.film.is_empty();
        // 空录制仍允许设置默认格式，宽悬浮条的下拉菜单也保留有效选项。
        let menu_formats = frame
            || !has_content
            || f32::from(w.viewport_size().width) < toolbar::FORMAT_SWITCH_MIN_WIDTH;
        if save {
            if menu_formats {
                add(
                    Some(Command::SetDefaultFormat(DefaultFormat::Gif)),
                    tr("默认保存为 GIF", "Save as GIF by default"),
                    false,
                );
                add(
                    Some(Command::SetDefaultFormat(DefaultFormat::Webp)),
                    tr("默认保存为 WebP", "Save as WebP by default"),
                    false,
                );
                add(
                    Some(Command::SetDefaultFormat(DefaultFormat::Mp4)),
                    tr("默认保存为 MP4", "Save as MP4 by default"),
                    false,
                );
                if frame || has_content {
                    add(None, "", false);
                }
            }
            if has_content {
                add(
                    Some(Command::Copy),
                    tr("复制到剪贴板", "Copy to clipboard"),
                    false,
                );
            }
            if frame {
                add(Some(Command::AutoCopy), auto_copy_label(), cfg.auto_copy);
            }
            if has_content {
                add(Some(Command::Profile), tr("帧统计", "Profile"), false);
                add(None, "", false);
                for (format, label) in [
                    (Output::Avi, tr("导出为 AVI…", "Export to AVI…")),
                    (Output::Mp4, tr("导出为 MP4…", "Export to MP4…")),
                    (Output::Gif, tr("导出为 GIF…", "Export to GIF…")),
                    (
                        Output::Webp,
                        tr("导出为 WebP 动图…", "Export animated WebP…"),
                    ),
                ] {
                    if format != Output::from(cfg.default_format) {
                        add(Some(Command::Save(format)), label, false);
                    }
                }
            }
        } else {
            // 录制停止后，「重新开始」和「新建」共用清空操作，菜单只显示一项。
            let new_label = if self.show_resume() {
                tr("重新开始", "Restart")
            } else {
                add(
                    Some(Command::Resume),
                    &format!("{}\t{}", tr("继续", "Resume"), cfg.shortcuts.resume.name()),
                    false,
                );
                tr("新建", "New")
            };
            add(
                Some(Command::New),
                &format!("{new_label}\t{}", cfg.shortcuts.new_recording.name()),
                false,
            );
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
                    cfg.custom_fps.is_none() && cfg.rate == i,
                );
            }
            add(None, "", false);
            add(
                Some(Command::Select),
                &format!(
                    "{}\t{}",
                    tr("框选区域", "Select region"),
                    cfg.shortcuts.select.name()
                ),
                false,
            );
            add(
                Some(Command::FullScreen),
                tr("全屏\tCtrl+F", "Full Screen\tCtrl+F"),
                false,
            );
            add(
                Some(Command::PickWindow),
                tr("窗口\tCtrl+W", "Window\tCtrl+W"),
                false,
            );
            add(None, "", false);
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
                &format!(
                    "{}\t{}",
                    tr("全局录制快捷键", "Global record shortcut"),
                    cfg.shortcuts.record.name()
                ),
                cfg.shortcuts.record.global,
            );
            add(
                Some(Command::Remember),
                tr("记住窗口位置和尺寸", "Remember position and size"),
                cfg.remember,
            );
            if cfg.skip_new_confirmation {
                add(
                    Some(Command::RestoreNewConfirmation),
                    tr("恢复新建时的放弃提醒", "Restore discard prompt for New"),
                    false,
                );
            }
            if cfg.skip_exit_confirmation {
                add(
                    Some(Command::RestoreExitConfirmation),
                    tr("恢复退出时的放弃提醒", "Restore discard prompt on exit"),
                    false,
                );
            }
            add(None, "", false);
            add(
                Some(Command::Exit),
                tr("退出程序", "Exit application"),
                false,
            );
        }
        let radio = if save {
            menu_formats.then_some(Command::SetDefaultFormat(cfg.default_format))
        } else {
            match self.mode {
                CaptureMode::Unselected => None,
                CaptureMode::Region => Some(Command::Select),
                CaptureMode::FullScreen => Some(Command::FullScreen),
                CaptureMode::Window(_) => Some(Command::PickWindow),
            }
        };
        let submenu = (!save).then(|| native::Submenu {
            parent: Command::PickWindow,
            items: self.window_items(),
        });
        self.show_menu(items, save, radio, submenu, w, cx);
    }

    fn show_menu(
        &mut self,
        items: Vec<native::MenuEntry<Command>>,
        save: bool,
        radio: Option<Command>,
        submenu: Option<native::Submenu<Command>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hwnd = self.hwnd;
        // 原生菜单对齐滚动后按钮的可见下沿。
        self.scroll = None;
        let anchor = if self.layout() == native::Layout::Frame {
            let Some(button) = self.sidebar.bounds_for_item(usize::from(save)) else {
                return;
            };
            let viewport = self.sidebar.bounds();
            let bottom = (button.bottom() + self.sidebar.offset().y).min(viewport.bottom());
            native::MenuAnchor::Sidebar(f32::from(bottom - viewport.top()))
        } else {
            native::MenuAnchor::Arrow(self.menu_arrows.get()[usize::from(save)])
        };
        self.operation = Operation::Menu;
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            let command = hwnd.menu(&items, anchor, radio, submenu.as_ref());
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

    pub(super) fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if e.is_held {
            return;
        }
        let k = e.keystroke.key.as_str();
        let mods = e.keystroke.modifiers;
        if k == "escape" {
            if let Some(p) = self.operation.export() {
                p.cancel.store(true, Relaxed);
            } else if self.operation.recording() {
                self.stop_recording(cx);
            } else if (self.mode == CaptureMode::Unselected
                || (self.mode == CaptureMode::Region && self.cfg.border_only))
                && self.operation.idle()
            {
                self.hide_to_tray(false, cx);
            } else if let Some(progress) = self.preparing() {
                progress.cancel.store(true, Relaxed);
            }
            cx.stop_propagation();
            return;
        }
        let keys = self.effective_shortcuts();
        let pressed = shortcuts::from_stroke(&e.keystroke);
        if !keys.visibility.global && pressed == Some(keys.visibility.key) {
            self.toggle_visibility(cx);
            cx.stop_propagation();
            return;
        }
        let resume = !keys.resume.global && pressed == Some(keys.resume.key);
        if resume
            || (k == "space" && !mods.modified())
            || (!keys.record.global && pressed == Some(keys.record.key))
        {
            self.record_shortcut(resume, w, cx);
            cx.stop_propagation();
            return;
        }
        if let Some((_, command)) = keys
            .commands()
            .into_iter()
            .find(|(binding, _)| !binding.global && pressed == Some(binding.key))
        {
            self.action(command, false, w, cx);
            cx.stop_propagation();
            return;
        }
        if mods.shift && pressed.is_some() && pressed == keys.disk_new_key() {
            self.action(Command::New, true, w, cx);
            cx.stop_propagation();
            return;
        }
        if mods.alt || mods.platform || mods.shift {
            return;
        }
        let command = if mods.control {
            match k {
                "o" => Command::Open,
                "f" if self.mode == CaptureMode::FullScreen => Command::RestoreRegion,
                "f" => Command::FullScreen,
                "w" => Command::PickWindow,
                "c" => Command::Cursor,
                "u" => Command::Settings,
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
        self.action(command, false, w, cx);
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
        ButtonStyle::Light
            .apply(sidebar_button(disabled).id(id), !disabled)
            .child(
                sidebar_content(icon, disabled, false)
                    .pr(sidebar_inset())
                    .child(div().flex_1().text_center().child(text)),
            )
            .when(!disabled, |d| {
                d.on_click(cx.listener(move |s, _, w, cx| s.action(command, false, w, cx)))
            })
    }
    pub(super) fn split_button(
        &self,
        save: bool,
        layout: SplitLayout,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let recording = self.operation.recording();
        let stopping = self.operation.stopping();
        let resume = !save && self.show_resume();
        let exporting = self.operation.export().is_some();
        let disabled = if save {
            self.film.is_empty() || !(self.operation.idle() || exporting)
        } else {
            stopping || !(self.operation.idle() || recording)
        };
        let (icon, text) = match save {
            false if stopping => (Icon::Stop, tr("停止中", "Ending")),
            false if recording => (Icon::Stop, tr("停止", "Stop")),
            false if resume => (Icon::Play, tr("继续", "Resume")),
            false => (Icon::Record, tr("录制", "Rec")),
            true if exporting => (Icon::Cancel, tr("取消", "Cancel")),
            true => (Icon::Save, tr("保存", "Save")),
        };
        let accent = !save || exporting;
        let floating = !matches!(layout, SplitLayout::Sidebar);
        let inner_radius = px(if floating { toolbar::ACTION_RADIUS } else { 4. });
        let style = if floating {
            ButtonStyle::DarkAction
        } else if accent {
            ButtonStyle::LightAccent
        } else {
            ButtonStyle::Light
        };
        let item = |id, off: bool| style.item(id, !off).h_full();
        let button = match layout {
            SplitLayout::Sidebar => sidebar_button(disabled),
            SplitLayout::Toolbar => {
                toolbar::action_button(toolbar::ACTION_WIDTH + MENU_WIDTH, disabled)
            }
            SplitLayout::Compact(side) => {
                toolbar::action_button(side + MENU_WIDTH, disabled).h(px(side))
            }
        };
        button
            .when(floating && accent && !disabled, |d| {
                d.bg(rgb(if recording { 0xc52447 } else { 0xe43155 }))
            })
            .when(!floating && !save && recording, |d| {
                d.border_color(rgb(0xeb4362)).bg(rgb(0xffe6eb))
            })
            .id(if save { "save-split" } else { "record-split" })
            .on_aux_click(cx.listener(move |s, event: &ClickEvent, w, cx| {
                if event.is_right_click() {
                    s.popup(save, w, cx);
                }
            }))
            .child(
                item(
                    if save {
                        "save"
                    } else if recording {
                        "stop"
                    } else {
                        "record"
                    },
                    disabled,
                )
                .flex_1()
                .rounded_l(inner_radius)
                .when(floating, |d| {
                    d.gap(px(5.))
                        .child(icon.draw(16., if disabled { 0x8993a3 } else { 0xffffff }))
                        .when(matches!(layout, SplitLayout::Toolbar), |d| d.child(text))
                })
                .when(!floating, |d| {
                    d.child(
                        sidebar_content(icon, disabled, accent)
                            .when(resume && self.cfg.english, |d| d.pl(px(4.)).gap(px(3.)))
                            .child(text),
                    )
                })
                .on_click(cx.listener(move |s, _, w, cx| {
                    if disabled {
                        return;
                    }
                    if !save && recording {
                        s.stop_recording(cx);
                    } else if !save {
                        s.record_shortcut(resume, w, cx);
                    } else if let Some(p) = s.operation.export() {
                        p.cancel.store(true, Relaxed);
                    } else {
                        s.action(Command::SaveDefault, false, w, cx);
                    }
                })),
            )
            .child(
                item(
                    if save { "save-menu" } else { "rec-menu" },
                    !self.operation.idle(),
                )
                .w(px(MENU_WIDTH))
                .flex_none()
                .rounded_r(inner_radius)
                .border_l_1()
                .border_color(if floating {
                    rgba(0xffffff30)
                } else {
                    rgb(0xcbd2dc)
                })
                .child(Icon::Chevron.draw(
                    14.,
                    if floating && self.operation.idle() {
                        0xffffff
                    } else if !self.operation.idle() {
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
        self.main_hwnd
            .print_screen(self.effective_shortcuts().local_print_screen(), window, cx);
        if self.layout() == native::Layout::Frame {
            self.main_hwnd.shape(&mut self.shape, native::Layout::Frame);
        }
        let recording = self.operation.recording();
        let rim = if recording { 0xe32952 } else { 0x50637c };
        let root = window_frame(0xf1f4f8, rim)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_drop(cx.listener(|s, paths: &ExternalPaths, w, cx| {
                if let Some(p) = paths.0.first() {
                    s.open(Some(p.clone()), w, cx);
                }
            }));
        self.animate_sidebar(window);
        let a = self.region_area();
        let stats = self.stats();
        let details = format!(
            "{} × {}   ·   {} FPS{}",
            a.w,
            a.h,
            self.cfg.capture_fps(),
            if self.cfg.cursor {
                tr("  ·  鼠标", "  ·  Cursor")
            } else {
                ""
            }
        );
        let audio = self.cfg.audio.label(self.cfg.english);
        let label = format!("{details}  ·  {audio}     {stats}");
        let maximize = if window.is_maximized() {
            Icon::Restore
        } else {
            Icon::Maximize
        };
        root.text_color(rgb(0x171b23))
            .font_family("Microsoft YaHei UI")
            .text_size(px(14.))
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
                                    .flex_initial()
                                    .min_w_0()
                                    .truncate()
                                    .pl_1()
                                    .text_size(px(12.))
                                    .text_color(rgb(0x505865))
                                    .child(label),
                            )
                            .when_some(self.audio_meter(false), |bar, meter| bar.child(meter))
                            .when_some(self.output_size_label(), |bar, text| {
                                bar.child(
                                    div()
                                        .flex_none()
                                        .pr(px(8.))
                                        .whitespace_nowrap()
                                        .text_size(px(12.))
                                        .text_color(rgb(0x505865))
                                        .child(text),
                                )
                            }),
                    )
                    .child(
                        window_control("min", Icon::Minimize)
                            .on_click(|_, w, _| w.minimize_window()),
                    )
                    .child(window_control("max", maximize).on_click(|_, w, _| w.zoom_window()))
                    .child(
                        window_control("close", Icon::Close)
                            .on_click(cx.listener(|s, _, w, cx| s.request_close(w, cx))),
                    ),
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
                        .child(self.split_button(false, SplitLayout::Sidebar, cx))
                        .child(self.split_button(true, SplitLayout::Sidebar, cx))
                        .child(
                            div()
                                .flex_grow(1.)
                                .flex_shrink_0()
                                .flex()
                                .flex_col()
                                .justify_end()
                                .gap(px(GAP))
                                .when(self.show_resume(), |d| {
                                    d.child(self.action_button(
                                        "restart",
                                        Icon::Reset,
                                        tr("重新开始", "Restart"),
                                        Command::New,
                                        cx,
                                    ))
                                })
                                .child(self.action_button(
                                    "border-only",
                                    Icon::BorderOnly,
                                    tr("仅边框", "Outline"),
                                    Command::BorderOnly,
                                    cx,
                                ))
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
