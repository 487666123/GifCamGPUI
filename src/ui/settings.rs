use super::{dialog, window_frame};
use crate::{
    Recorder,
    icons::{self, Icon},
    native::{Area, Handle, WindowShape},
    settings::{GifSettings, Mode, ScaleFilter, Settings},
    tr,
};
use gpui::{prelude::*, *};
use gpui_base::{
    Root,
    input::{self, Input, InputAccessibility, InputEditorStyle, InputEvent, InputState},
};
use std::{collections::BTreeMap, rc::Rc};

struct Customize {
    shape: Option<WindowShape>,
    english: bool,
    owner: WeakEntity<Recorder>,
    focus: FocusHandle,
    _keys: Subscription,
    inputs: BTreeMap<Field, Entity<InputState>>,
    active: Option<Field>,
    gif_tab: bool,
    mode: Mode,
    filter: ScaleFilter,
    filter_focus: FocusHandle,
    filter_menu: Option<usize>,
}

const FILTERS: [ScaleFilter; 4] = [
    ScaleFilter::Nearest,
    ScaleFilter::Triangle,
    ScaleFilter::CatmullRom,
    ScaleFilter::Lanczos3,
];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Field {
    F1,
    F2,
    F3,
    Width,
    Height,
    Memory,
    Colors,
    Scale,
    Fps,
}

const PRESETS: [Field; 3] = [Field::F1, Field::F2, Field::F3];
const RECORD_ORDER: [Field; 6] = [
    Field::F1,
    Field::F2,
    Field::F3,
    Field::Width,
    Field::Height,
    Field::Memory,
];
const GIF_ORDER: [Field; 3] = [Field::Scale, Field::Fps, Field::Colors];
const ACCENT: u32 = 0xd72550;
const INK: u32 = 0x1d293b;
const MUTED: u32 = 0x617086;
const LINE: u32 = 0xd8dfe9;

impl Field {
    fn localize(self, state: &mut InputState, english: bool) {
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
            Self::F1 => ("F1", "F1", 1, 100),
            Self::F2 => ("F2", "F2", 1, 100),
            Self::F3 => ("F3", "F3", 1, 100),
            Self::Memory => ("帧内存上限", "Frame memory limit", 16, 65536),
            Self::Width => ("宽度", "Width", 64, 16384),
            Self::Height => ("高度", "Height", 64, 16384),
            Self::Colors => ("颜色上限", "Max colors", 2, 256),
            Self::Scale => ("导出缩放", "Scale", 10, 100),
            Self::Fps => ("帧率上限", "FPS limit", 0, 100),
        }
    }

    fn initial(self, cfg: &Settings, width: u32, height: u32) -> u32 {
        match self {
            Self::F1 => cfg.fps[0],
            Self::F2 => cfg.fps[1],
            Self::F3 => cfg.fps[2],
            Self::Width => width,
            Self::Height => height,
            Self::Memory => cfg.limit_mb as u32,
            Self::Colors => cfg.mode.color_limit(cfg.colors) as u32,
            Self::Scale => cfg.gif.scale,
            Self::Fps => cfg.gif.fps,
        }
    }
}

pub fn settings(
    owner: WeakEntity<Recorder>,
    cfg: &Settings,
    a: Area,
    custom_colors: bool,
    cx: &mut App,
) {
    let mut cfg = cfg.clone();
    if custom_colors {
        cfg.mode = Mode::Custom;
    }
    cx.open_window(dialog(cx, 480., 546.), move |w, cx| {
        Handle::new(w).setup();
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
            let inputs: BTreeMap<_, _> = RECORD_ORDER
                .into_iter()
                .chain(GIF_ORDER)
                .map(|i| {
                    let value = i.initial(&cfg, a.w.max(64) as u32, a.h.max(64) as u32);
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
                            InputEvent::Change if i == Field::Colors => s.mode = Mode::Custom,
                            InputEvent::Focus => s.active = Some(i),
                            InputEvent::Blur if s.active == Some(i) => s.active = None,
                            _ => {}
                        }
                        cx.notify();
                    })
                    .detach();
                    (i, input)
                })
                .collect();
            if custom_colors {
                inputs[&Field::Colors].update(cx, |input, cx| input.focus(w, cx));
            }
            cx.observe_window_activation(w, |s, w, cx| {
                if !w.is_window_active() && s.filter_menu.take().is_some() {
                    cx.notify();
                }
            })
            .detach();
            Customize {
                shape: None,
                english: cfg.english,
                owner,
                focus,
                _keys: keys,
                inputs,
                active: None,
                gif_tab: custom_colors,
                mode: cfg.mode,
                filter: cfg.gif.filter,
                filter_focus: cx.focus_handle(),
                filter_menu: None,
            }
        });
        cx.new(|cx| Root::new(view, w, cx))
    })
    .detach_and_log_err(cx);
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
    fn value(&self, i: Field, cx: &App) -> Option<u32> {
        self.inputs[&i].read(cx).value().parse().ok()
    }
    fn invalid(&self, i: Field, cx: &App) -> bool {
        let (_, _, lo, hi) = i.details();
        !self.value(i, cx).is_some_and(|n| (lo..=hi).contains(&n))
    }
    fn put(&self, i: Field, n: u32, w: &mut Window, cx: &mut Context<Self>) {
        self.inputs[&i].update(cx, |input, cx| input.set_value(n.to_string(), w, cx));
    }
    fn adjust(&mut self, i: Field, up: bool, w: &mut Window, cx: &mut Context<Self>) {
        let (_, _, lo, hi) = i.details();
        let n = self.value(i, cx).unwrap_or(0);
        self.put(
            i,
            (if up { n + 1 } else { n.saturating_sub(1) }).clamp(lo, hi),
            w,
            cx,
        );
        self.inputs[&i].update(cx, |input, cx| input.focus(w, cx));
        if i == Field::Colors {
            self.mode = Mode::Custom;
        }
        cx.notify();
    }
    fn save(&self, w: &mut Window, cx: &mut Context<Self>) {
        if self.inputs.keys().any(|&i| self.invalid(i, cx)) {
            return;
        }
        let number = |field| self.value(field, cx).unwrap();
        let fps = PRESETS.map(number);
        let (width, height) = (number(Field::Width), number(Field::Height));
        let limit = number(Field::Memory);
        let colors = number(Field::Colors);
        let gif = GifSettings {
            scale: number(Field::Scale),
            fps: number(Field::Fps),
            filter: self.filter,
        };
        let _ = self.owner.update(cx, |app, cx| {
            let mut cfg = app.cfg.clone();
            cfg.english = self.english;
            cfg.fps = fps;
            cfg.limit_mb = limit as usize;
            if self.mode == Mode::Custom {
                cfg.colors = colors as usize;
            }
            cfg.mode = self.mode;
            cfg.gif = gif;
            app.apply_settings(cfg, width as i32, height as i32, cx);
        });
        w.remove_window();
    }
    fn open_filters(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.filter_focus.focus(w, cx);
        self.filter_menu = FILTERS.iter().position(|&f| f == self.filter);
        cx.notify();
    }

    fn key(&mut self, event: &KeystrokeEvent, w: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform || (mods.shift && key != "tab") {
            return;
        }
        let on_filter = self.gif_tab && self.filter_focus.is_focused(w);
        if let Some(i) = self.filter_menu
            && key != "tab"
        {
            match key {
                "up" => self.filter_menu = Some((i + FILTERS.len() - 1) % FILTERS.len()),
                "down" => self.filter_menu = Some((i + 1) % FILTERS.len()),
                "enter" | "space" => {
                    self.filter = FILTERS[i];
                    self.filter_menu = None;
                }
                "escape" => self.filter_menu = None,
                _ => return,
            }
        } else {
            match key {
                "enter" | "space" | "up" | "down" if on_filter => self.open_filters(w, cx),
                "escape" => w.remove_window(),
                "enter" => self.save(w, cx),
                "tab" => {
                    self.filter_menu = None;
                    let order: &[Field] = if self.gif_tab {
                        &GIF_ORDER
                    } else {
                        &RECORD_ORDER
                    };
                    let pos = if on_filter {
                        Some(order.len())
                    } else {
                        order.iter().position(|&n| Some(n) == self.active)
                    };
                    let len = order.len() + usize::from(self.gif_tab);
                    let next = if mods.shift {
                        (pos.unwrap_or(0) + len - 1) % len
                    } else {
                        (pos.unwrap_or(len - 1) + 1) % len
                    };
                    if next == order.len() {
                        self.filter_focus.focus(w, cx);
                    } else {
                        self.inputs[&order[next]].update(cx, |input, cx| input.focus(w, cx));
                    }
                }
                "up" | "down" if self.active.is_some() => {
                    self.adjust(self.active.unwrap(), key == "up", w, cx)
                }
                _ => return,
            }
        }
        cx.stop_propagation();
        w.prevent_default();
        cx.notify();
    }
}

impl Customize {
    fn page() -> Div {
        div()
            .flex_1()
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

    fn language(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .child(Self::heading(
                Icon::Globe,
                self.label("界面语言", "Language"),
            ))
            .child(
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

    fn number(&self, i: Field, unit: &'static str, cx: &mut Context<Self>) -> Div {
        let active = self.active == Some(i);
        let error = self.invalid(i, cx);
        let (zh, en, lo, hi) = i.details();
        let preset = PRESETS.contains(&i);
        let dimension = matches!(i, Field::Width | Field::Height);
        let prefix = self.label(zh, en);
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
                                        s.inputs[&i].update(cx, |input, cx| input.focus(w, cx));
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

    fn tabs(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_none()
            .h(px(43.))
            .px(px(22.))
            .gap(px(24.))
            .border_b_1()
            .border_color(rgb(0xe6eaf0))
            .children(
                [
                    self.label("通用", "General"),
                    self.label("GIF 导出", "GIF export"),
                ]
                .into_iter()
                .enumerate()
                .map(|(i, title)| {
                    let selected = self.gif_tab == (i == 1);
                    div()
                        .id(("tab", i))
                        .flex()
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
                        .child(title)
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.focus.focus(w, cx);
                            s.gif_tab = i == 1;
                            cx.notify();
                        }))
                }),
            )
    }

    fn filter_name(&self, filter: ScaleFilter) -> &'static str {
        match filter {
            ScaleFilter::Nearest => self.label("最近邻 (Nearest)", "Nearest neighbor"),
            ScaleFilter::Triangle => self.label("双线性 (Triangle)", "Bilinear (Triangle)"),
            ScaleFilter::CatmullRom => self.label("双三次 (Catmull-Rom)", "Bicubic (Catmull-Rom)"),
            ScaleFilter::Lanczos3 => "Lanczos3",
        }
    }

    fn filter_dropdown(&self, cx: &mut Context<Self>) -> Div {
        let arrow = if self.filter_menu.is_some() {
            Icon::ChevronUp
        } else {
            Icon::Chevron
        };
        let trigger = div()
            .id("scale-filter")
            .track_focus(&self.filter_focus)
            .flex()
            .items_center()
            .justify_between()
            .size_full()
            .px(px(12.))
            .rounded(px(7.))
            .border_1()
            .border_color(rgb(0xcbd4df))
            .bg(white())
            .cursor_pointer()
            .hover(|d| d.bg(rgb(0xf8f9fb)))
            .focus(|d| d.border_color(rgb(ACCENT)))
            .child(self.filter_name(self.filter))
            .child(arrow.draw(14., MUTED))
            .on_click(cx.listener(|s, _, w, cx| s.open_filters(w, cx)));
        div()
            .relative()
            .h(px(38.))
            .w_full()
            .child(trigger)
            .when_some(self.filter_menu, |d, highlighted| {
                let menu = div()
                    .absolute()
                    .top(px(42.))
                    .left_0()
                    .w_full()
                    .occlude()
                    .flex()
                    .flex_col()
                    .p(px(4.))
                    .rounded(px(7.))
                    .bg(white())
                    .border_1()
                    .border_color(rgb(LINE))
                    .shadow_md()
                    // 在捕获阶段取消菜单，避免点击穿透到保存、页签或数字输入框。
                    .on_mouse_down_out(cx.listener(|s, _, w, cx| {
                        s.filter_menu = None;
                        w.prevent_default();
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .children(FILTERS.into_iter().enumerate().map(|(i, filter)| {
                        div()
                            .id(("scale-choice", i))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .h(px(32.))
                            .px(px(8.))
                            .rounded(px(4.))
                            .when(i == highlighted, |d| d.bg(rgb(0xeff2f6)))
                            .child(self.filter_name(filter))
                            .when(filter == self.filter, |d| {
                                d.child(Icon::Check.draw(15., ACCENT))
                            })
                            .on_mouse_move(cx.listener(move |s, _, _, cx| {
                                if s.filter_menu != Some(i) {
                                    s.filter_menu = Some(i);
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.filter = filter;
                                s.filter_menu = None;
                                cx.notify();
                            }))
                    }));
                d.child(deferred(menu))
            })
    }

    fn gif_options(&self, cx: &mut Context<Self>) -> Div {
        let row = || {
            div()
                .flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(10.))
        };
        let (_, zh, en) = Mode::ALL
            .iter()
            .find(|(mode, _, _)| *mode == self.mode)
            .unwrap();
        let mode = if self.mode == Mode::Custom {
            self.label("自定义颜色数", "Custom colors")
        } else {
            self.label(zh, en)
        };
        let hint = match self.active {
            Some(Field::Colors) => self.label(
                "2 – 256 色。修改后自动切换为自定义调色。",
                "2–256 colors. Editing switches to a custom palette.",
            ),
            Some(Field::Scale) => self.label(
                "10% – 100%，等比例缩放，仅影响导出的 GIF。",
                "10–100%. Resizes the GIF and keeps its aspect ratio.",
            ),
            Some(Field::Fps) => self.label(
                "0 表示保留原帧率。降低上限可减少帧数，保持播放时长。",
                "0 keeps original timing. A lower limit drops frames, keeping duration.",
            ),
            _ if self.value(Field::Scale, cx) == Some(100) => self.label(
                "100% 按原尺寸导出。缩小画面时才会使用所选算法。",
                "At 100% the GIF keeps its original size. The filter applies only when downscaling.",
            ),
            _ => match self.filter {
                ScaleFilter::Nearest => self.label("适合像素画，缩小文字和细线时可能出现锯齿。", "Best for pixel art. Text and thin lines may look jagged."),
                ScaleFilter::Triangle => self.label("缩放较快，画面平滑，文字边缘略柔和。", "Fast and smooth, with slightly softer text edges."),
                ScaleFilter::CatmullRom => self.label("文字和图标边缘较清晰，适合录制桌面操作。", "Keeps text and icons sharp for desktop recordings."),
                ScaleFilter::Lanczos3 => self.label("保留更多细节，缩放较慢，高对比边缘可能出现光晕。", "Preserves fine detail. Slower, with possible halos along high-contrast edges."),
            },
        };
        let field = |i: Field, unit: &'static str, cx: &mut Context<Self>| {
            let (zh, en, _, _) = i.details();
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(self.label(zh, en))
                .child(div().flex().w_full().child(self.number(i, unit, cx)))
        };
        Self::page()
            .child(
                row()
                    .child(Self::heading(
                        Icon::Palette,
                        self.label("调色模式", "Palette mode"),
                    ))
                    .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(mode)),
            )
            .child(
                row()
                    .child(field(Field::Scale, "%", cx))
                    .child(field(Field::Fps, "FPS", cx))
                    .child(field(Field::Colors, self.label("色", ""), cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(self.label("缩放算法", "Scaling algorithm"))
                    .child(self.filter_dropdown(cx)),
            )
            .child(
                div()
                    .rounded(px(6.))
                    .px(px(10.))
                    .py(px(8.))
                    .bg(rgb(0xf3f6fa))
                    .text_size(px(12.))
                    .text_color(rgb(MUTED))
                    .child(hint),
            )
    }

    fn footer(&self, cx: &mut Context<Self>) -> Div {
        let invalid = RECORD_ORDER
            .into_iter()
            .chain(GIF_ORDER)
            .find(|&i| self.invalid(i, cx));
        let button = |id: &'static str| {
            div()
                .id(id)
                .flex()
                .flex_none()
                .justify_center()
                .items_center()
                .h(px(33.))
                .text_size(px(13.))
                .line_height(px(20.))
                .whitespace_nowrap()
                .font_weight(FontWeight::MEDIUM)
        };
        let framed_button = |id| {
            button(id)
                .px(px(25.))
                .border_1()
                .border_color(transparent_black())
                .rounded(px(7.))
        };
        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(63.))
            .gap(px(9.))
            .px(px(22.))
            .bg(rgb(0xf8f9fb))
            .border_t_1()
            .border_color(rgb(0xe3e7ee));
        if let Some(i) = invalid {
            let (zh, en, lo, hi) = i.details();
            bar = bar.child(
                div()
                    .flex_1()
                    .text_color(rgb(ACCENT))
                    .text_size(px(12.))
                    .child(format!("{}: {lo} – {hi}", self.label(zh, en))),
            );
        } else {
            bar = bar
                .child(
                    button("defaults")
                        .gap(px(4.))
                        .cursor_pointer()
                        .text_color(rgb(MUTED))
                        .hover(|s| s.text_color(rgb(INK)))
                        .child(Icon::Reset.draw(14., MUTED))
                        .child(self.label("恢复默认", "Reset"))
                        .on_click(cx.listener(|s, _, w, cx| {
                            let cfg = Settings::default();
                            s.focus.focus(w, cx);
                            let fields: &[Field] = if s.gif_tab {
                                s.mode = cfg.mode;
                                s.filter = cfg.gif.filter;
                                &GIF_ORDER
                            } else {
                                s.set_language(cfg.english, w, cx);
                                &RECORD_ORDER
                            };
                            for &i in fields {
                                s.put(i, i.initial(&cfg, 640, 360), w, cx);
                            }
                            cx.notify();
                        })),
                )
                .child(div().flex_1());
        }
        bar.child(
            framed_button("cancel")
                .border_color(rgb(LINE))
                .bg(white())
                .cursor_pointer()
                .hover(|s| s.bg(rgb(0xeff2f6)))
                .child(self.label("取消", "Cancel"))
                .on_click(|_, w, _| w.remove_window()),
        )
        .child(
            framed_button("apply")
                .text_color(white())
                .bg(rgb(if invalid.is_some() { 0xd6a5b2 } else { ACCENT }))
                .when(invalid.is_none(), |b| {
                    b.cursor_pointer()
                        .hover(|s| s.bg(rgb(0xbd2044)))
                        .on_click(cx.listener(|s, _, w, cx| s.save(w, cx)))
                })
                .child(self.label("保存", "Save")),
        )
    }
}

impl Render for Customize {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Handle::new(w).shape(&mut self.shape, false);
        let row = || div().flex().w_full().gap(px(12.));
        let group = || div().flex().flex_col().gap(px(8.));
        window_frame(0xffffff, 0x50637c)
            .text_color(rgb(INK))
            .text_size(px(13.))
            .font_family("Microsoft YaHei UI")
            .track_focus(&self.focus)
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
            .child(if self.gif_tab {
                self.gif_options(cx)
            } else {
                Self::page()
                    .child(self.language(cx))
                    .child(
                        group()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(Self::heading(
                                        Icon::Gauge,
                                        self.label("帧率预设", "Frame rate presets"),
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(rgb(MUTED))
                                            .child("1 – 100 FPS"),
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
                            .child(Self::heading(
                                Icon::Memory,
                                self.label(Field::Memory.details().0, Field::Memory.details().1),
                            ))
                            .child(row().child(self.number(Field::Memory, "MB", cx))),
                    )
            })
            .child(self.footer(cx))
    }
}
