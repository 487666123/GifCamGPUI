use super::{
    controls::{ButtonStyle, SplitLayout},
    main_window::{MENU_WIDTH, auto_copy_label},
};
use crate::{
    Recorder,
    capture::{CaptureMode, CaptureSource},
    encode::Output,
    icons::Icon,
    native::{
        Area, Handle, Layout, TOOLBAR_HEIGHT, TOOLBAR_RADIUS, TOOLBAR_WIDTH, ToolbarTips,
        WindowShape,
    },
    recorder::{Command, Operation},
    settings::{DefaultFormat, MAX_FPS},
    tr,
};
use gpui::{prelude::*, *};
use gpui_base::input::{Input, InputEditorStyle, InputEvent, InputState};
use std::{cell::RefCell, rc::Rc, time::Instant};

pub(crate) struct Toolbar {
    owner: WeakEntity<Recorder>,
    focus: FocusHandle,
    shape: Option<WindowShape>,
    tips: Rc<RefCell<ToolbarTips>>,
    slider: Option<FormatSlider>,
    fps: Entity<InputState>,
    fps_dirty: bool,
}

pub(super) const FORMAT_SWITCH_MIN_WIDTH: f32 = 637.;
const FORMATS: [DefaultFormat; 3] = [DefaultFormat::Gif, DefaultFormat::Mp4, DefaultFormat::Webp];
const ITEM_WIDTH: f32 = 46.;
const GAP: f32 = 3.;
const ROW_PADDING: f32 = 10.;

// 两个端点分别取整，避免非整数缩放下提示和拖动区域之间出现一像素缝隙。
fn physical_bounds(b: &Bounds<Pixels>, w: &Window) -> Area {
    let physical = |v: Pixels| (f32::from(v) * w.scale_factor()).round() as i32;
    let x = physical(b.left());
    let y = physical(b.top());
    Area {
        x,
        y,
        w: physical(b.right()) - x,
        h: physical(b.bottom()) - y,
    }
}

struct FormatSlider {
    from: f32,
    to: f32,
    start: Instant,
}

impl FormatSlider {
    fn offset(&mut self, target: f32, w: &mut Window) -> f32 {
        let now = Instant::now();
        let t = (now.duration_since(self.start).as_secs_f32() / 0.16).min(1.);
        let x = self.to + (self.from - self.to) * (1. - t).powi(3);
        // 连续切换时，从滑块当前的位置转向新目标。
        if self.to != target {
            self.from = x;
            self.to = target;
            self.start = now;
        }
        if x != target {
            w.request_animation_frame();
        }
        x
    }
}

// 工具条只持有录制器的弱引用。主窗口退出时一起销毁，切换模式时只改变可见性。
pub(crate) fn toolbar(
    owner: WeakEntity<Recorder>,
    cx: &mut App,
) -> Task<anyhow::Result<WindowHandle<Toolbar>>> {
    let options = WindowOptions {
        kind: WindowKind::PopUp,
        titlebar: None,
        window_background: WindowBackgroundAppearance::Transparent,
        show: false,
        focus: false,
        is_resizable: false,
        is_minimizable: false,
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(TOOLBAR_WIDTH), px(TOOLBAR_HEIGHT)),
            cx,
        ))),
        ..Default::default()
    };
    cx.open_window(options, move |w, cx| {
        let focus = cx.focus_handle();
        focus.focus(w, cx);
        let close = owner.clone();
        w.on_window_should_close(cx, move |w, cx| {
            close.update(cx, |s, cx| s.request_close(w, cx)).is_err()
        });
        cx.new(|cx: &mut Context<Toolbar>| {
            let fps = cx.new(|cx| {
                let mut input = InputState::new(w, cx).validate(|s, _| {
                    s.is_empty()
                        || (s.len() <= 3
                            && !s.starts_with('0')
                            && s.bytes().all(|b| b.is_ascii_digit())
                            && s.parse::<u32>().is_ok_and(|n| n <= MAX_FPS))
                });
                input.set_text_align(TextAlign::Center, cx);
                input.set_editor_style(InputEditorStyle {
                    foreground: rgb(0xf4f7fc).into(),
                    caret: rgb(0xffffff).into(),
                    selection: rgba(0x3985ec88).into(),
                    ..Default::default()
                });
                input
            });
            cx.subscribe_in(&fps, w, |s, _, event: &InputEvent, w, cx| match event {
                InputEvent::Change => s.fps_dirty = true,
                InputEvent::Blur | InputEvent::PressEnter { .. } => {
                    s.finish_fps(true, w, cx);
                }
                InputEvent::Focus => cx.notify(),
            })
            .detach();
            if let Some(recorder) = owner.upgrade() {
                cx.observe(&recorder, |_, recorder, cx| {
                    if recorder.read(cx).layout() == Layout::Toolbar {
                        cx.notify();
                    }
                })
                .detach();
                cx.observe_release_in(&recorder, w, |_, _, w, _| w.remove_window())
                    .detach();
            } else {
                w.remove_window();
            }
            Toolbar {
                owner,
                focus,
                shape: None,
                slider: None,
                fps,
                fps_dirty: false,
                tips: Rc::new(RefCell::new(ToolbarTips::new(Handle::new(w)))),
            }
        })
    })
}

impl Toolbar {
    fn finish_fps(&mut self, commit: bool, w: &mut Window, cx: &mut Context<Self>) {
        // 回车和点击其他控件之后还会收到失焦事件，只提交一次。
        if std::mem::take(&mut self.fps_dirty)
            && commit
            && let Ok(n @ 1..=MAX_FPS) = self.fps.read(cx).value().parse::<u32>()
        {
            let _ = self.owner.update(cx, |s, cx| {
                if s.cfg.capture_fps() != n {
                    s.action(Command::CustomFps(n), false, w, cx);
                }
            });
        }
        if self.fps.read(cx).focus_handle(cx).is_focused(w) {
            self.focus.focus(w, cx);
        }
        cx.notify();
    }
}

impl Render for Toolbar {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Handle::new(w).shape(&mut self.shape, Layout::Toolbar);
        let width = f32::from(w.viewport_size().width);
        let tips = self.tips.clone();
        let Some(owner) = self.owner.upgrade() else {
            return div();
        };
        let enabled = owner.read(cx).operation.idle();
        let input_focus = self.fps.read(cx).focus_handle(cx);
        if !enabled {
            self.fps_dirty = false;
            if input_focus.is_focused(w) {
                self.focus.focus(w, cx);
            }
        }
        let focused = input_focus.is_focused(w);
        // GPUI 在绘制后才分发失焦事件，期间必须保留尚未提交的文本。
        if !self.fps_dirty {
            let value = owner.read(cx).cfg.capture_fps().to_string();
            if self.fps.read(cx).value().as_str() != value {
                self.fps
                    .update(cx, |input, cx| input.set_value(value, w, cx));
            }
        }
        let field = self.fps_field(enabled, focused, cx);
        owner
            .update(cx, |s, cx| {
                let keys = s.effective_shortcuts();
                Handle::new(w).print_screen(
                    if focused {
                        0
                    } else {
                        keys.local_print_screen()
                    },
                    w,
                    cx,
                );
                let recording = s.operation.recording();
                let stopping = s.operation.stopping();
                let has_content = !s.film.is_empty();
                let unselected = s.mode == CaptureMode::Unselected;
                let exporting = s.operation.export().is_some();
                let auto_copy = s.cfg.auto_copy;
                let arrows = s.menu_arrows.clone();
                let target = FORMATS
                    .iter()
                    .position(|&f| f == s.cfg.default_format)
                    .unwrap() as f32
                    * (ITEM_WIDTH + GAP);
                let slider = self
                    .slider
                    .get_or_insert_with(|| FormatSlider {
                        from: target,
                        to: target,
                        start: Instant::now(),
                    })
                    .offset(target, w);
                let top = Rc::new(RefCell::new(Vec::new()));
                let top_labels = top.clone();
                let buttons = s.toolbar_buttons(width, slider, cx).on_children_prepainted(
                    move |bounds, w, _| {
                        // 使用实际布局定位提示，缩放、切换语言和窄屏折叠时与按钮同步。
                        let [
                            record,
                            save,
                            select,
                            formats @ ..,
                            copy,
                            preview,
                            settings,
                            _,
                            _,
                            border,
                            close,
                        ] = bounds.as_slice()
                        else {
                            return;
                        };
                        let mut labels = Vec::with_capacity(14);
                        let mut add = |b: &Bounds<Pixels>, label: String| {
                            labels.push((physical_bounds(b, w), label));
                        };
                        let action = if stopping {
                            tr("正在停止录制", "Stopping recording")
                        } else if recording {
                            tr("停止录制", "Stop recording")
                        } else if unselected {
                            tr("请先框选区域", "Select a region first")
                        } else if has_content {
                            tr("重新录制", "Record new")
                        } else {
                            tr("开始录制", "Start recording")
                        };
                        let record_label = format!(
                            "{action}  ({} / {})",
                            keys.record.name(),
                            tr("空格", "Space")
                        );
                        let save_label = if exporting {
                            tr("取消导出  (Esc)", "Cancel export  (Esc)").to_owned()
                        } else {
                            format!("{}  ({})", tr("保存", "Save"), keys.save.name())
                        };
                        let mut anchors = [Area::default(); 2];
                        for (slot, (b, label, menu)) in anchors.iter_mut().zip([
                            (record, record_label, tr("录制选项", "Recording options")),
                            (save, save_label, tr("保存选项", "Save options")),
                        ]) {
                            let mut main = *b;
                            main.size.width -= px(MENU_WIDTH);
                            let arrow = Bounds::new(
                                point(main.right(), b.top()),
                                size(px(MENU_WIDTH), b.size.height),
                            );
                            add(&main, label);
                            add(&arrow, menu.to_owned());
                            *slot = physical_bounds(&arrow, w);
                        }
                        arrows.set(anchors);
                        add(
                            select,
                            format!(
                                "{}  ({})",
                                tr("框选区域", "Select region"),
                                keys.select.name()
                            ),
                        );
                        if let Some(formats) = formats.first() {
                            add(
                                formats,
                                tr("默认保存格式", "Default save format").to_owned(),
                            );
                        }
                        add(copy, tr("复制到剪贴板", "Copy to clipboard").to_owned());
                        add(
                            preview,
                            format!("{}  ({})", tr("预览", "Preview"), keys.preview.name()),
                        );
                        add(
                            settings,
                            tr("设置  (Ctrl+U)", "Settings  (Ctrl+U)").to_owned(),
                        );
                        add(
                            border,
                            format!(
                                "{}  ({})",
                                tr("完整录制框", "Full frame"),
                                keys.border.name()
                            ),
                        );
                        add(close, tr("关闭  (Alt+F4)", "Close  (Alt+F4)").to_owned());
                        top_labels.replace(labels);
                    },
                );
                let options = s.capture_options(field, width, cx).on_children_prepainted(
                    move |bounds, w, _| {
                        let [field, _, switch, disk] = bounds.as_slice() else {
                            return;
                        };
                        let mut labels = top.take();
                        for (b, label) in [
                            (field, format!("1 – {MAX_FPS} FPS")),
                            (
                                switch,
                                format!(
                                    "{}: {}",
                                    auto_copy_label(),
                                    if auto_copy {
                                        tr("开启", "On")
                                    } else {
                                        tr("关闭", "Off")
                                    }
                                ),
                            ),
                            (disk, tr("硬盘缓存", "Store frames on disk").to_owned()),
                        ] {
                            labels.push((physical_bounds(b, w), label));
                        }
                        tips.borrow_mut().update(labels, recording);
                    },
                );
                s.toolbar_content(buttons, options, width, cx)
            })
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                if s.fps.read(cx).focus_handle(cx).is_focused(w) {
                    if e.keystroke.key == "escape" {
                        s.finish_fps(false, w, cx);
                        cx.stop_propagation();
                    }
                } else {
                    let _ = s.owner.update(cx, |app, cx| app.key(e, w, cx));
                }
            }))
    }
}

fn divider() -> Div {
    div().w(px(1.)).h(px(24.)).flex_none().bg(rgb(0x394251))
}

pub(super) const ACTION_WIDTH: f32 = 72.;
pub(super) const ACTION_RADIUS: f32 = 10.;

// 录制、保存共用按钮底色、文字和交互样式。
pub(super) fn action_button(width: f32, disabled: bool) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(36.))
        .w(px(width))
        .rounded(px(ACTION_RADIUS))
        .overflow_hidden()
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .bg(rgb(0x303846))
        .text_color(rgb(if disabled { 0x8993a3 } else { 0xffffff }))
}

impl Recorder {
    fn toolbar_content(
        &self,
        buttons: Div,
        options: Div,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let (area, target) = match self.mode {
            CaptureMode::Unselected => (
                Area::default(),
                format!(
                    "{} · {}",
                    tr("无选框", "No region"),
                    self.cfg.shortcuts.select.name()
                ),
            ),
            CaptureMode::Region => (self.region_area(), tr("区域", "Region").to_owned()),
            CaptureMode::FullScreen => {
                let screen = match &self.operation {
                    Operation::Recording(rec) if let CaptureSource::Screen(a) = rec.source => a,
                    _ => self.hwnd.screen(),
                };
                (screen, tr("全屏", "Full screen").to_owned())
            }
            CaptureMode::Window(target) if target.available() => (
                target.bounds(),
                format!("{} · {}", tr("窗口", "Window"), target.title()),
            ),
            CaptureMode::Window(_) => (
                Area::default(),
                tr("请还原或重新选择窗口", "Restore or reselect the window").to_owned(),
            ),
        };
        let cursor = if self.cfg.cursor {
            tr("鼠标 · ", "Cursor · ")
        } else {
            ""
        };
        let format = Output::from(self.cfg.default_format).name();
        let (primary, secondary) = if let Operation::Recording(rec) = &self.operation {
            let elapsed = rec.elapsed();
            let secs = elapsed.as_secs();
            (
                format!(
                    "{:02}:{:02}.{}",
                    secs / 60,
                    secs % 60,
                    elapsed.subsec_millis() / 100
                ),
                format!("{} {} · {format}", rec.count(), tr("帧", "frames")),
            )
        } else {
            let stats = self.stats();
            (
                if stats.is_empty() && self.mode == CaptureMode::Unselected {
                    tr("请先框选区域", "Select a region first").to_owned()
                } else if stats.is_empty() {
                    tr("准备录制", "Ready").to_owned()
                } else {
                    stats
                },
                self.output_size_label()
                    .unwrap_or_else(|| format.to_owned()),
            )
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .font_family("Microsoft YaHei UI")
            .text_size(px(13.))
            .text_color(rgb(0xe1e8f4))
            .rounded(px(TOOLBAR_RADIUS))
            .bg(rgb(0x19202c))
            .border_1()
            .border_color(rgb(0x404b5d))
            .on_drop(cx.listener(|s, paths: &ExternalPaths, w, cx| {
                if let Some(p) = paths.0.first() {
                    s.open(Some(p.clone()), w, cx);
                }
            }))
            .child(buttons)
            .child(options)
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .px(px(ROW_PADDING))
                    .gap(px(if width < 520. { 6. } else { 12. }))
                    .border_t_1()
                    .border_color(rgb(0x354051))
                    .text_size(px(12.))
                    .text_color(rgb(0xb2c0d4))
                    .whitespace_nowrap()
                    .child(
                        div()
                            .flex_initial()
                            .min_w_0()
                            .max_w(px(162.))
                            .truncate()
                            .text_color(rgb(0xe1e8f4))
                            .child(target),
                    )
                    .when(area.w > 0, |row| {
                        row.child(div().flex_none().child(format!("{} × {}", area.w, area.h)))
                    })
                    .child(div().flex_initial().min_w_0().truncate().child(format!(
                        "{cursor}{}",
                        self.cfg.audio.label(self.cfg.english)
                    )))
                    .when_some(self.audio_meter(true), |row, meter| row.child(meter))
                    .child(
                        div()
                            .flex_auto()
                            .min_w(px(72.))
                            .truncate()
                            .text_right()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(if self.operation.recording() {
                                0xff748e
                            } else {
                                0xf4f7fc
                            }))
                            .child(primary),
                    )
                    .child(divider().h(px(14.)))
                    .child(div().flex_initial().min_w_0().truncate().child(secondary)),
            )
    }

    fn format_switch(&self, slider: f32, cx: &Context<Self>) -> Div {
        let enabled = self.operation.idle();
        div()
            .flex_none()
            .flex()
            .items_center()
            .h(px(36.))
            .relative()
            .p(px(GAP))
            .gap(px(GAP))
            .rounded(px(10.))
            .bg(rgb(0x303846))
            .text_size(px(12.))
            .font_weight(FontWeight::MEDIUM)
            .when(!enabled, |d| d.opacity(0.6))
            .child(
                div()
                    .absolute()
                    .top(px(GAP))
                    .left(px(GAP + slider))
                    .w(px(ITEM_WIDTH))
                    .h(px(30.))
                    .rounded(px(7.))
                    .bg(rgb(0x526785)),
            )
            .children(FORMATS.into_iter().map(|format| {
                let selected = self.cfg.default_format == format;
                let name = Output::from(format).name();
                ButtonStyle::DarkAction
                    .item(name, enabled && !selected)
                    .flex_none()
                    .w(px(ITEM_WIDTH))
                    .h(px(30.))
                    .rounded(px(7.))
                    .text_color(rgb(if selected { 0xffffff } else { 0xd1dbea }))
                    .when(enabled && !selected, |d| {
                        d.on_click(cx.listener(move |s, _, w, cx| {
                            s.action(Command::SetDefaultFormat(format), false, w, cx);
                        }))
                    })
                    .child(name)
            }))
    }
}

impl Toolbar {
    fn fps_field(&self, enabled: bool, focused: bool, cx: &Context<Self>) -> Stateful<Div> {
        let field = self.fps.clone();
        div()
            .id("capture-fps")
            .flex()
            .items_center()
            .w(px(150.))
            .h(px(30.))
            .line_height(px(20.))
            .rounded(px(7.))
            .bg(rgb(0x303846))
            .border_1()
            .border_color(rgb(if focused { 0x779bc8 } else { 0x404b5d }))
            .when(!enabled, |d| d.opacity(0.6))
            .when(enabled, |d| {
                d.cursor_text()
                    // 在按下阶段提交，保证随后点击录制、打开菜单时使用最新帧率。
                    .on_mouse_down_out(cx.listener(|s, _, w, cx| {
                        if s.fps_dirty || s.fps.read(cx).focus_handle(cx).is_focused(w) {
                            s.finish_fps(true, w, cx);
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                        if !field.read(cx).focus_handle(cx).is_focused(w) {
                            field.update(cx, |input, cx| {
                                input.focus(w, cx);
                                input.select_all(w, cx);
                            });
                            w.prevent_default();
                        }
                    })
            })
            .child(
                div()
                    .flex_none()
                    .pl(px(10.))
                    .text_color(rgb(0xb2c0d4))
                    .child(tr("录制帧率", "Frame rate")),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .relative()
                    .top(px(-2.))
                    .font_family("Segoe UI")
                    .text_size(px(14.))
                    .when(enabled, |d| d.child(Input::new(&self.fps)))
                    .when(!enabled, |d| d.child(self.fps.read(cx).value().to_string())),
            )
            .child(
                div()
                    .flex_none()
                    .pr(px(10.))
                    .text_right()
                    .text_color(rgb(0xb2c0d4))
                    .child("FPS"),
            )
    }
}

impl Recorder {
    fn capture_options(&self, field: Stateful<Div>, width: f32, cx: &Context<Self>) -> Div {
        let bytes = match &self.operation {
            Operation::Recording(rec) => rec.cache_bytes(),
            _ => self.film.cache_bytes,
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(46.))
            .border_t_1()
            .border_color(rgb(0x354051))
            .px(px(ROW_PADDING))
            .gap(px(4.))
            .text_size(px(12.))
            .text_color(rgb(0xd1dbea))
            .child(field)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(0xb2c0d4))
                    .when(bytes > 0, |d| {
                        let size = super::format_size(bytes);
                        d.pl(px(if width >= 440. { 12. } else { 4. }))
                            .child(if width >= 380. {
                                format!("{}  {size}", tr("原片", "Source"))
                            } else {
                                size
                            })
                    }),
            )
            .child(self.toolbar_switch(Command::AutoCopy, width >= 520., cx))
            .child(self.toolbar_switch(Command::Disk, width >= 440., cx))
    }

    fn toolbar_switch(
        &self,
        command: Command,
        show_label: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let (id, label, on) = if command == Command::Disk {
            ("disk-cache", tr("硬盘缓存", "Disk cache"), self.cfg.disk)
        } else {
            ("auto-copy", auto_copy_label(), self.cfg.auto_copy)
        };
        let enabled =
            self.operation.idle() || (command == Command::AutoCopy && self.operation.recording());
        ButtonStyle::Dark
            .item(id, enabled)
            .flex_none()
            .h(px(36.))
            .px(px(if show_label { 10. } else { 4. }))
            .gap(px(8.))
            .rounded(px(9.))
            .text_size(px(12.))
            .whitespace_nowrap()
            .text_color(rgb(if on { 0xf4f7fc } else { 0xb2c0d4 }))
            .when(!enabled, |d| d.opacity(0.55))
            .when(enabled, |d| {
                d.on_click(cx.listener(move |s, _, w, cx| s.action(command, false, w, cx)))
            })
            .when(show_label, |d| d.child(label))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .w(px(28.))
                    .h(px(16.))
                    .px(px(2.))
                    .rounded(px(8.))
                    .bg(rgb(if on { 0xe43155 } else { 0x506078 }))
                    .when(on, |d| d.justify_end())
                    .child(div().size(px(12.)).rounded(px(6.)).bg(rgb(if on {
                        0xffffff
                    } else {
                        0xe1e8f4
                    }))),
            )
    }

    fn toolbar_buttons(&self, width: f32, slider: f32, cx: &mut Context<Self>) -> Div {
        // 窄屏优先保留操作按钮，仍可从保存菜单切换格式。
        let show_formats = width >= FORMAT_SWITCH_MIN_WIDTH;
        let format_width = (ITEM_WIDTH + GAP) * FORMATS.len() as f32 + GAP;
        let width = if show_formats {
            width - format_width - 8.
        } else {
            width
        };
        let gap = if width >= 479. { 4. } else { 1. };
        // 扣除边框、内边距、间隔、分隔线和两个菜单箭头，剩余空间分给操作按钮。
        let available = width - 2. * (ROW_PADDING + 1. + MENU_WIDTH) - 9. * gap - 1.;
        let (layout, side) = if available >= 2. * ACTION_WIDTH + 6. * 30. {
            let side = ((available - 2. * ACTION_WIDTH) / 6.).floor().min(36.);
            (SplitLayout::Toolbar, side)
        } else {
            // 极窄时录制、保存也只显示图标，八个图标使用相同边长。
            let side = (available / 8.).floor().clamp(20., 36.);
            (SplitLayout::Compact(side), side)
        };
        let control = |id: &'static str,
                       icon: Icon,
                       command: Option<Command>,
                       label: Option<&'static str>| {
            let enabled = command.is_none()
                || (self.operation.idle()
                    && (!matches!(command, Some(Command::Preview | Command::Copy))
                        || !self.film.is_empty()));
            let color = if enabled { 0xd8e2f0 } else { 0x687487 };
            let style = if command.is_none() {
                ButtonStyle::DarkClose
            } else {
                ButtonStyle::Dark
            };
            style
                .item(id, enabled)
                .flex_none()
                .when(label.is_none(), |d| d.size(px(side)))
                .when(label.is_some(), |d| d.h(px(side)).px(px(7.)))
                .rounded(px(9.))
                .gap(px(4.))
                .text_size(px(12.))
                .whitespace_nowrap()
                .child(icon.draw(17., color))
                .when_some(label, |d, text| d.child(text))
                .when(!enabled, |d| d.text_color(rgb(0x687487)))
                .when(enabled, |d| {
                    d.on_click(cx.listener(move |s, _, w, cx| match command {
                        Some(command) => s.action(command, false, w, cx),
                        None => s.request_close(w, cx),
                    }))
                })
        };
        // 只加宽左侧操作区的间距，窄屏保留原来的紧凑布局。
        let extra = px(if width >= 569. { 4. } else { 0. });
        let action = |id, icon, command| control(id, icon, Some(command), None).ml(extra);
        div()
            .w_full()
            .h(px(58.))
            .flex_none()
            .flex()
            .items_center()
            .px(px(ROW_PADDING))
            .gap(px(gap))
            .child(self.split_button(false, layout, cx))
            .child(self.split_button(true, layout, cx).ml(extra))
            .child(action("select-region", Icon::Select, Command::Select))
            .when(show_formats, |d| {
                d.child(self.format_switch(slider, cx).ml(extra))
            })
            .child(action(
                "copy",
                if self.copied() {
                    Icon::Check
                } else {
                    Icon::Copy
                },
                Command::Copy,
            ))
            .child(action("preview", Icon::Preview, Command::Preview))
            .child(action("settings", Icon::Settings, Command::Settings))
            .child(div().flex_1().h_full())
            .child(divider())
            .child(control(
                "full-frame",
                Icon::Window,
                Some(Command::BorderOnly),
                (width >= 625.).then(|| tr("完整录制框", "Full frame")),
            ))
            .child(control("close", Icon::Close, None, None))
    }
}
