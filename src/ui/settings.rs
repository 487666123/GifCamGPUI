mod dropdown;
mod export;
mod form;
mod general;
mod navigation;
mod numbers;
mod shortcuts;

use super::{dialog, window_frame};
use crate::{
    Recorder,
    icons::{self, Icon},
    native::{Area, Handle, Layout, WindowShape},
    settings::{AudioSource, CloseAction, Mode, ScaleFilter, Settings, VideoPreset},
    shortcuts::Shortcuts,
    tr,
};
use dropdown::Dropdown;
use gpui::{prelude::*, *};
use gpui_base::{Root, input::InputState};
use numbers::Field;
use shortcuts::{ShortcutError, Slot};
use std::collections::{BTreeMap, BTreeSet};

struct Customize {
    position: [i32; 2],
    shape: Option<WindowShape>,
    english: bool,
    auto_limit: bool,
    owner: WeakEntity<Recorder>,
    focus: FocusHandle,
    _keys: Subscription,
    held_actions: BTreeSet<String>,
    inputs: BTreeMap<Field, Entity<InputState>>,
    active: Option<Field>,
    page: Page,
    mode: Mode,
    filter: ScaleFilter,
    lossless: bool,
    video_preset: VideoPreset,
    hardware_acceleration: bool,
    hardware_focus: FocusHandle,
    audio_kbps: u32,
    close_action: CloseAction,
    audio: AudioSource,
    min_dimension: u32,
    dropdown_focus: [FocusHandle; 7],
    menu: Option<(Dropdown, usize)>,
    shortcuts: Shortcuts,
    shortcut_focus: [FocusHandle; 8],
    global_focus: [FocusHandle; 8],
    capturing: Option<Slot>,
    shortcut_error: Option<ShortcutError>,
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    General,
    Gif,
    Webp,
    Mp4,
    Shortcuts,
}

const ACCENT: u32 = 0xd72550;
const INK: u32 = 0x1d293b;
const MUTED: u32 = 0x617086;
const LINE: u32 = 0xd8dfe9;

pub fn settings(
    owner: WeakEntity<Recorder>,
    cfg: &Settings,
    a: Area,
    cx: &mut App,
) -> Task<anyhow::Result<WindowHandle<Root>>> {
    let cfg = cfg.clone();
    cx.open_window(dialog(cx, 480., 596.), move |w, cx| {
        let hwnd = Handle::new(w);
        hwnd.setup();
        if let Some(position) = cfg.settings_position {
            hwnd.restore_settings_position(position);
        }
        w.set_window_title(tr("GifCam GPUI · 设置", "GifCam GPUI · Settings"));
        let focus = cx.focus_handle();
        focus.focus(w, cx);
        let view = cx.new(|cx: &mut Context<Customize>| {
            // 仅在本窗口优先处理表单快捷键，文本编辑和选区交给输入组件。
            let window = w.window_handle();
            let listener = cx.listener(Customize::key);
            let keys = cx.intercept_keystrokes(move |event, w, cx| {
                if w.window_handle() == window {
                    listener(event, w, cx);
                }
            });
            let min_dimension = if cfg.border_only { 8 } else { 64 };
            let inputs = Customize::inputs(&cfg, a, min_dimension, w, cx);
            cx.observe_window_activation(w, |s, w, cx| {
                if !w.is_window_active() {
                    s.held_actions.clear();
                    s.menu = None;
                    s.end_capture();
                    cx.notify();
                }
            })
            .detach();
            let area = hwnd.outer();
            cx.observe_window_bounds(w, move |s, _, _| {
                let area = hwnd.outer();
                if !hwnd.minimized() && area.w > 0 && area.h > 0 {
                    s.position = [area.x, area.y];
                }
            })
            .detach();
            cx.on_release(|s, cx| {
                let _ = s
                    .owner
                    .update(cx, |app, cx| app.settings_closed(Some(s.position), cx));
            })
            .detach();
            Customize {
                position: [area.x, area.y],
                shape: None,
                english: cfg.english,
                auto_limit: cfg.auto_limit,
                owner,
                focus,
                _keys: keys,
                held_actions: BTreeSet::new(),
                inputs,
                active: None,
                page: Page::General,
                mode: cfg.gif.mode,
                filter: cfg.gif.filter,
                lossless: cfg.webp.lossless,
                video_preset: cfg.mp4.preset,
                hardware_acceleration: cfg.mp4.hardware_acceleration,
                hardware_focus: cx.focus_handle(),
                audio_kbps: cfg.mp4.audio_kbps,
                close_action: cfg.close_action,
                audio: cfg.audio,
                min_dimension: min_dimension as u32,
                dropdown_focus: std::array::from_fn(|_| cx.focus_handle()),
                menu: None,
                shortcuts: cfg.shortcuts,
                shortcut_focus: std::array::from_fn(|_| cx.focus_handle()),
                global_focus: std::array::from_fn(|_| cx.focus_handle()),
                capturing: None,
                shortcut_error: None,
            }
        });
        cx.new(|cx| Root::new(view, w, cx))
    })
}

impl Customize {
    fn set_language(&mut self, english: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.english = english;
        w.set_window_title(self.label("GifCam GPUI · 设置", "GifCam GPUI · Settings"));
        for (&field, input) in &self.inputs {
            input.update(cx, |state, cx| {
                field.localize(state, english);
                cx.notify();
            });
        }
    }

    fn label(&self, zh: &'static str, en: &'static str) -> &'static str {
        if self.english { en } else { zh }
    }

    fn page_title(&self, page: Page) -> &'static str {
        match page {
            Page::General => self.label("通用", "General"),
            Page::Gif => self.label("GIF 导出", "GIF export"),
            Page::Webp => self.label("WebP 导出", "WebP export"),
            Page::Mp4 => self.label("MP4 导出", "MP4 export"),
            Page::Shortcuts => self.label("快捷键", "Shortcuts"),
        }
    }

    fn show_page(&mut self, page: Page, w: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(w, cx);
        self.page = page;
        self.end_capture();
        self.menu = None;
        cx.notify();
    }

    fn page() -> Div {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .justify_start()
            .gap(px(16.))
            .px(px(22.))
            .py(px(15.))
    }

    fn heading(icon: Icon, title: &'static str) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(7.))
            .h(px(20.))
            .font_weight(FontWeight::MEDIUM)
            .child(icon.draw(16., MUTED))
            .child(title)
    }

    fn checkbox(
        id: impl Into<ElementId>,
        focus: &FocusHandle,
        checked: bool,
        label: &'static str,
    ) -> Stateful<Div> {
        let mark = div()
            .size(px(16.))
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(if checked { ACCENT } else { 0xa3afbf }))
            .when(checked, |d| {
                d.bg(rgb(ACCENT)).child(Icon::Check.draw(14., 0xffffff))
            });
        div()
            .id(id)
            .track_focus(focus)
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(7.))
            .border_1()
            .border_color(transparent_black())
            .cursor_pointer()
            .hover(|d| d.bg(rgb(0xf3f6fa)))
            .focus(|d| d.border_color(rgb(ACCENT)))
            .child(mark)
            .child(label)
    }

    fn tabs(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_none()
            .h(px(43.))
            .px(px(22.))
            .justify_start()
            .gap(px(if self.english { 10. } else { 20. }))
            .border_b_1()
            .border_color(rgb(0xe6eaf0))
            .children(Page::ALL.into_iter().enumerate().map(|(i, page)| {
                let selected = self.page == page;
                div()
                    .id(("tab", i))
                    .flex()
                    .whitespace_nowrap()
                    .items_center()
                    .px(px(4.))
                    .h_full()
                    .cursor_pointer()
                    .text_color(rgb(if selected { ACCENT } else { MUTED }))
                    .border_b_2()
                    .border_color(if selected {
                        rgb(ACCENT).into()
                    } else {
                        transparent_black()
                    })
                    .hover(|d| d.text_color(rgb(ACCENT)))
                    .child(self.page_title(page))
                    .on_click(cx.listener(move |s, _, w, cx| s.show_page(page, w, cx)))
            }))
    }

    fn hint(text: &'static str) -> Div {
        div()
            .rounded(px(6.))
            .px(px(10.))
            .py(px(8.))
            .bg(rgb(0xf3f6fa))
            .text_size(px(12.))
            .text_color(rgb(MUTED))
            .child(text)
    }
}

impl Render for Customize {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Handle::new(w).shape(&mut self.shape, Layout::Panel);
        Handle::new(w).print_screen(if self.capturing.is_some() { u8::MAX } else { 0 }, w, cx);
        window_frame(0xffffff, 0x50637c)
            .text_color(rgb(INK))
            .text_size(px(13.))
            .font_family("Microsoft YaHei UI")
            .track_focus(&self.focus)
            .capture_key_up(cx.listener(|s, event: &KeyUpEvent, _, _| {
                s.held_actions.remove(&event.keystroke.key);
            }))
            .child(
                div()
                    .h(px(48.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(rgb(0xe6eaf0))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .h_full()
                            .items_center()
                            .gap(px(9.))
                            .pl(px(21.))
                            .window_control_area(WindowControlArea::Drag)
                            .child(icons::logo())
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(px(16.))
                                    .child(self.label("设置", "Settings")),
                            ),
                    )
                    .child(
                        icons::window_control("close", Icon::Close)
                            .on_click(|_, w, _| w.remove_window()),
                    ),
            )
            .child(self.tabs(cx))
            .child(match self.page {
                Page::Gif => self.gif_options(cx),
                Page::Webp => self.webp_options(cx),
                Page::Mp4 => self.mp4_options(cx),
                Page::Shortcuts => self.shortcut_options(cx),
                Page::General => self.general_options(cx),
            })
            .child(self.footer(cx))
    }
}
