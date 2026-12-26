mod shortcuts;

use super::{dialog, window_frame};
use crate::{
    Recorder,
    icons::{self, Icon},
    native::{Area, Handle, Layout, WindowShape},
    settings::{
        AudioSource, CloseAction, GifSettings, MAX_FPS, Mode, Mp4Settings, ScaleFilter, Settings,
        VideoPreset, WebpSettings,
    },
    shortcuts::Shortcuts,
    tr,
};
use gpui::{prelude::*, *};
use gpui_base::{
    Root,
    input::{self, Input, InputAccessibility, InputEditorStyle, InputEvent, InputState},
};
use shortcuts::Slot;
use std::{collections::BTreeMap, rc::Rc};

struct Customize {
    position: [i32; 2],
    shape: Option<WindowShape>,
    english: bool,
    auto_limit: bool,
    owner: WeakEntity<Recorder>,
    focus: FocusHandle,
    _keys: Subscription,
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
    shortcut_error: Option<String>,
}

const MODES: [(Mode, &str, &str); 6] = [
    (Mode::Quantize, "自适应调色", "Adaptive"),
    (Mode::Nearest, "最近色", "Nearest color"),
    (Mode::Fixed, "固定调色板", "Fixed palette"),
    (Mode::Gray, "灰度", "Grayscale"),
    (Mode::Mono, "黑白", "Monochrome"),
    (Mode::Windows, "Windows 调色", "Windows palette"),
];

const FILTERS: [ScaleFilter; 4] = [
    ScaleFilter::Nearest,
    ScaleFilter::Triangle,
    ScaleFilter::CatmullRom,
    ScaleFilter::Lanczos3,
];

const CLOSE_ACTIONS: [(CloseAction, &str, &str); 3] = [
    (CloseAction::Ask, "每次询问", "Ask every time"),
    (CloseAction::Tray, "隐藏到系统托盘", "Hide to system tray"),
    (CloseAction::Exit, "退出程序", "Exit application"),
];

const AUDIO_SOURCES: [AudioSource; 4] = [
    AudioSource::Off,
    AudioSource::System,
    AudioSource::Microphone,
    AudioSource::Both,
];

const VIDEO_PRESETS: [(VideoPreset, &str, &str); 3] = [
    (VideoPreset::Fast, "速度优先", "Faster encoding"),
    (VideoPreset::Balanced, "均衡", "Balanced"),
    (VideoPreset::Quality, "画质优先", "Higher quality"),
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

const PRESETS: [Field; 3] = [Field::F1, Field::F2, Field::F3];

#[derive(Clone, Copy, PartialEq)]
enum Dropdown {
    Palette,
    Filter,
    WebpMode,
    VideoPreset,
    Mp4Audio,
    CloseAction,
    Audio,
}

impl Dropdown {
    fn len(self) -> usize {
        match self {
            Self::Palette => MODES.len(),
            Self::Filter => FILTERS.len(),
            Self::WebpMode => 2,
            Self::VideoPreset => VIDEO_PRESETS.len(),
            Self::Mp4Audio => Mp4Settings::AUDIO_RATES.len(),
            Self::CloseAction => CLOSE_ACTIONS.len(),
            Self::Audio => AUDIO_SOURCES.len(),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Control {
    Number(Field),
    Select(Dropdown),
    Hardware,
    Shortcut(Slot),
    Global(Slot),
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    General,
    Gif,
    Webp,
    Mp4,
    Shortcuts,
}

impl Page {
    const ALL: [Self; 5] = [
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

    fn fields(self) -> impl Iterator<Item = Field> {
        self.controls().iter().filter_map(|c| match c {
            Control::Number(i) => Some(*i),
            _ => None,
        })
    }
}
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

    fn initial(self, cfg: &Settings, width: u32, height: u32) -> u32 {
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

pub fn settings(owner: WeakEntity<Recorder>, cfg: &Settings, a: Area, cx: &mut App) {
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
            let inputs: BTreeMap<_, _> = Page::ALL
                .into_iter()
                .flat_map(Page::fields)
                .map(|i| {
                    let value = i.initial(
                        &cfg,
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
                .collect();
            cx.observe_window_activation(w, |s, w, cx| {
                if !w.is_window_active() {
                    s.menu = None;
                    s.end_capture();
                    cx.notify();
                }
            })
            .detach();
            // 设置窗口需要收到原有的全局组合键，关闭时按主窗口当前配置恢复。
            let _ = owner.update(cx, |app, _| app.suspend_shortcuts());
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
                    .update(cx, |app, cx| app.settings_closed(s.position, cx));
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
    fn field_details(&self, i: Field) -> (&'static str, &'static str, u32, u32) {
        let (zh, en, lo, hi) = i.details();
        // 独立选区不受主窗口最小尺寸限制，保留框选时允许的小尺寸。
        if matches!(i, Field::Width | Field::Height) {
            (zh, en, self.min_dimension, hi)
        } else {
            (zh, en, lo, hi)
        }
    }
    fn invalid(&self, i: Field, cx: &App) -> bool {
        if i == Field::Colors && self.mode.fixed_colors().is_some() {
            return false;
        }
        let (_, _, lo, hi) = self.field_details(i);
        !self.value(i, cx).is_some_and(|n| (lo..=hi).contains(&n))
    }
    fn put(&self, i: Field, n: u32, w: &mut Window, cx: &mut Context<Self>) {
        self.inputs[&i].update(cx, |input, cx| input.set_value(n.to_string(), w, cx));
    }
    fn adjust(&mut self, i: Field, up: bool, w: &mut Window, cx: &mut Context<Self>) {
        if i == Field::Memory {
            self.auto_limit = false;
        }
        let (_, _, lo, hi) = self.field_details(i);
        let n = self.value(i, cx).unwrap_or(0);
        self.put(
            i,
            (if up { n + 1 } else { n.saturating_sub(1) }).clamp(lo, hi),
            w,
            cx,
        );
        self.inputs[&i].update(cx, |input, cx| input.focus(w, cx));
        cx.notify();
    }
    fn save(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.end_capture();
        // 在注册正式快捷键前先释放录入时临时占用的截图键。
        Handle::new(w).print_screen(0, w, cx);
        if !self.shortcuts.valid() {
            self.page = Page::Shortcuts;
            self.focus.focus(w, cx);
            cx.notify();
            return;
        }
        if self.inputs.keys().any(|&i| self.invalid(i, cx)) {
            return;
        }
        let number = |field| self.value(field, cx).unwrap();
        let fps = PRESETS.map(number);
        let (width, height) = (number(Field::Width), number(Field::Height));
        let limit = number(Field::Memory);
        let colors = self
            .value(Field::Colors, cx)
            .filter(|n| (2..=256).contains(n));
        let gif = GifSettings {
            mode: self.mode,
            colors: colors.unwrap_or(256) as usize,
            scale: number(Field::Scale),
            upscale: number(Field::Upscale),
            fps: number(Field::Fps),
            filter: self.filter,
        };
        let webp = WebpSettings {
            quality: number(Field::WebpQuality),
            compression: number(Field::WebpCompression),
            scale: number(Field::WebpScale),
            fps: number(Field::WebpFps),
            lossless: self.lossless,
        };
        let mp4 = Mp4Settings {
            preset: self.video_preset,
            hardware_acceleration: self.hardware_acceleration,
            bitrate_mbps: number(Field::Mp4Bitrate),
            scale: number(Field::Mp4Scale),
            fps: number(Field::Mp4Fps),
            key_seconds: number(Field::Mp4KeySeconds),
            audio_kbps: self.audio_kbps,
        };
        let result = self.owner.update(cx, |app, cx| {
            let mut cfg = app.cfg.clone();
            cfg.english = self.english;
            cfg.close_action = self.close_action;
            cfg.audio = self.audio;
            cfg.fps = fps;
            cfg.limit_mb = limit as usize;
            cfg.auto_limit = self.auto_limit;
            cfg.gif = gif;
            cfg.webp = webp;
            cfg.mp4 = mp4;
            cfg.shortcuts = self.shortcuts;
            app.apply_settings(cfg, width as i32, height as i32, cx)
        });
        if let Ok(Err(binding)) = result {
            self.page = Page::Shortcuts;
            self.focus.focus(w, cx);
            self.shortcut_error = Some(format!(
                "{}: {}",
                binding.name(),
                self.label(
                    "全局快捷键不可用，请换一个组合或取消勾选「全局」。",
                    "Unavailable. Choose another shortcut or turn off Global."
                )
            ));
            cx.notify();
            return;
        }
        w.remove_window();
    }

    fn selected(&self, kind: Dropdown) -> usize {
        match kind {
            Dropdown::Palette => MODES.iter().position(|m| m.0 == self.mode).unwrap(),
            Dropdown::Filter => FILTERS.iter().position(|&f| f == self.filter).unwrap(),
            Dropdown::WebpMode => usize::from(self.lossless),
            Dropdown::VideoPreset => VIDEO_PRESETS
                .iter()
                .position(|p| p.0 == self.video_preset)
                .unwrap(),
            Dropdown::Mp4Audio => Mp4Settings::AUDIO_RATES
                .iter()
                .position(|&rate| rate == self.audio_kbps)
                .unwrap(),
            Dropdown::Audio => AUDIO_SOURCES
                .iter()
                .position(|&source| source == self.audio)
                .unwrap(),
            Dropdown::CloseAction => CLOSE_ACTIONS
                .iter()
                .position(|a| a.0 == self.close_action)
                .unwrap(),
        }
    }

    fn open_menu(&mut self, kind: Dropdown, w: &mut Window, cx: &mut Context<Self>) {
        self.dropdown_focus[kind as usize].focus(w, cx);
        self.menu = Some((kind, self.selected(kind)));
        cx.notify();
    }

    fn choose(&mut self, kind: Dropdown, i: usize, cx: &mut Context<Self>) {
        match kind {
            Dropdown::Palette => self.mode = MODES[i].0,
            Dropdown::Filter => self.filter = FILTERS[i],
            Dropdown::WebpMode => self.lossless = i == 1,
            Dropdown::VideoPreset => self.video_preset = VIDEO_PRESETS[i].0,
            Dropdown::Mp4Audio => self.audio_kbps = Mp4Settings::AUDIO_RATES[i],
            Dropdown::CloseAction => self.close_action = CLOSE_ACTIONS[i].0,
            Dropdown::Audio => self.audio = AUDIO_SOURCES[i],
        }
        self.menu = None;
        cx.notify();
    }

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
            Control::Number(i) => self.inputs[&i].update(cx, |input, cx| input.focus(w, cx)),
            Control::Shortcut(slot) => self.shortcut_focus[slot as usize].focus(w, cx),
            Control::Global(slot) => self.global_focus[slot as usize].focus(w, cx),
        }
    }

    fn key(&mut self, event: &KeystrokeEvent, w: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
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

impl Customize {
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

    fn checkbox(checked: bool) -> Div {
        div()
            .size(px(16.))
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(if checked { ACCENT } else { 0xa3afbf }))
            .when(checked, |d| {
                d.bg(rgb(ACCENT)).child(Icon::Check.draw(14., 0xffffff))
            })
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
        let (zh, en, lo, hi) = self.field_details(i);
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
            .justify_start()
            .gap(px(if self.english { 10. } else { 20. }))
            .border_b_1()
            .border_color(rgb(0xe6eaf0))
            .children(
                [
                    (Page::General, self.label("通用", "General")),
                    (Page::Gif, self.label("GIF 导出", "GIF export")),
                    (Page::Webp, self.label("WebP 导出", "WebP export")),
                    (Page::Mp4, self.label("MP4 导出", "MP4 export")),
                    (Page::Shortcuts, self.label("快捷键", "Shortcuts")),
                ]
                .into_iter()
                .enumerate()
                .map(|(i, (page, title))| {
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
                        .child(title)
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.focus.focus(w, cx);
                            s.page = page;
                            s.end_capture();
                            s.menu = None;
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

    fn choice_name(&self, kind: Dropdown, index: usize) -> SharedString {
        match kind {
            Dropdown::Palette => self.label(MODES[index].1, MODES[index].2),
            Dropdown::Filter => self.filter_name(FILTERS[index]),
            Dropdown::WebpMode if index == 0 => self.label("有损压缩", "Lossy"),
            Dropdown::WebpMode => self.label("无损压缩", "Lossless"),
            Dropdown::VideoPreset => self.label(VIDEO_PRESETS[index].1, VIDEO_PRESETS[index].2),
            Dropdown::Mp4Audio => match Mp4Settings::AUDIO_RATES[index] {
                0 => self.label("不导出声音", "No audio"),
                rate => return format!("{rate} kbps").into(),
            },
            Dropdown::CloseAction => self.label(CLOSE_ACTIONS[index].1, CLOSE_ACTIONS[index].2),
            Dropdown::Audio => AUDIO_SOURCES[index].label(self.english),
        }
        .into()
    }

    fn dropdown(&self, kind: Dropdown, cx: &mut Context<Self>) -> Div {
        let selected = self.selected(kind);
        let open = self.menu.filter(|(k, _)| *k == kind);
        let arrow = if open.is_some() {
            Icon::ChevronUp
        } else {
            Icon::Chevron
        };
        let trigger = div()
            .id(("dropdown", kind as usize))
            .track_focus(&self.dropdown_focus[kind as usize])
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
            .child(self.choice_name(kind, selected))
            .child(arrow.draw(14., MUTED))
            .on_click(cx.listener(move |s, _, w, cx| s.open_menu(kind, w, cx)));
        div()
            .relative()
            .h(px(38.))
            .w_full()
            .child(trigger)
            .when_some(open, |d, (_, highlighted)| {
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
                        s.menu = None;
                        w.prevent_default();
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .children((0..kind.len()).map(|i| {
                        div()
                            .id(("choice", i))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .h(px(32.))
                            .px(px(8.))
                            .rounded(px(4.))
                            .when(i == highlighted, |d| d.bg(rgb(0xeff2f6)))
                            .child(self.choice_name(kind, i))
                            .when(i == selected, |d| d.child(Icon::Check.draw(15., ACCENT)))
                            .on_mouse_move(cx.listener(move |s, _, _, cx| {
                                if s.menu.is_some() && s.menu != Some((kind, i)) {
                                    s.menu = Some((kind, i));
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |s, _, _, cx| s.choose(kind, i, cx)))
                    }));
                d.child(deferred(menu))
            })
    }

    fn export_row() -> Div {
        div().flex().w_full().items_end().gap(px(10.))
    }

    fn field(&self, i: Field, unit: &'static str, cx: &mut Context<Self>) -> Div {
        let (zh, en, _, _) = i.details();
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(self.label(zh, en))
            .child(div().flex().w_full().child(self.number(i, unit, cx)))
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

    fn gif_options(&self, cx: &mut Context<Self>) -> Div {
        let hint = match self.active {
            Some(Field::Colors) => self.label(
                "2 – 256 色。减少颜色通常能缩小文件，但渐变可能出现色带。",
                "2–256 colors. Fewer colors can reduce file size but may cause banding.",
            ),
            Some(Field::Scale) => self.label(
                "10% – 100%，先按所选算法缩小，再按最近邻放大比例导出。",
                "10–100%. The selected filter downsizes the GIF before nearest-neighbor upscaling.",
            ),
            Some(Field::Upscale) => self.label(
                "100% 不放大，最高 1000%。200% 将缩放后的宽高各放大一倍。",
                "100% keeps the scaled size. 200% doubles both dimensions. Maximum: 1000%.",
            ),
            Some(Field::Fps) => self.label(
                "0 表示不额外限帧。GIF 最多 100 FPS，超出时按时间轴抽帧。",
                "0 adds no limit. GIF samples at most 100 FPS to preserve timing.",
            ),
            _ if self.mode.fixed_colors().is_some() => self.label(
                "固定调色板使用 256 色，黑白使用 2 色。选择其他算法可调整颜色上限。",
                "Fixed palette uses 256 colors and monochrome uses 2. Other modes allow a custom limit.",
            ),
            _ if self.value(Field::Scale, cx) == Some(100) => self.label(
                "导出缩放为 100% 时跳过缩小。放大始终使用最近邻算法。",
                "At 100% scale, downscaling is skipped. Upscaling always uses nearest neighbor.",
            ),
            _ => match self.filter {
                ScaleFilter::Nearest => self.label(
                    "适合像素画，缩小文字和细线时可能出现锯齿。",
                    "Best for pixel art. Text and thin lines may look jagged.",
                ),
                ScaleFilter::Triangle => self.label(
                    "缩放较快，画面平滑，文字边缘略柔和。",
                    "Fast and smooth, with slightly softer text edges.",
                ),
                ScaleFilter::CatmullRom => self.label(
                    "文字和图标边缘较清晰，适合录制桌面操作。",
                    "Keeps text and icons sharp for desktop recordings.",
                ),
                ScaleFilter::Lanczos3 => self.label(
                    "保留更多细节，缩放较慢，高对比边缘可能出现光晕。",
                    "Preserves fine detail. Slower, with possible halos along high-contrast edges.",
                ),
            },
        };
        let wide = || {
            div()
                .flex_grow(2.)
                .flex_basis(px(10.))
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(6.))
        };
        Self::page()
            .child(
                Self::export_row()
                    .child(
                        wide()
                            .child(Self::heading(
                                Icon::Palette,
                                self.label("调色算法", "Palette algorithm"),
                            ))
                            .child(self.dropdown(Dropdown::Palette, cx)),
                    )
                    .child(self.field(Field::Colors, self.label("色", ""), cx)),
            )
            .child(
                Self::export_row()
                    .child(self.field(Field::Scale, "%", cx))
                    .child(
                        wide()
                            .child(self.label("缩小算法", "Downscaling filter"))
                            .child(self.dropdown(Dropdown::Filter, cx)),
                    ),
            )
            .child(
                Self::export_row()
                    .child(self.field(Field::Upscale, "%", cx))
                    .child(self.field(Field::Fps, "FPS", cx)),
            )
            .child(Self::hint(hint))
    }

    fn webp_options(&self, cx: &mut Context<Self>) -> Div {
        let hint = match self.active {
            Some(Field::WebpScale) => self.label(
                "10% – 100%，按比例缩小画面。100% 保留原始尺寸。",
                "10–100%. Reduce the dimensions or keep the original size at 100%.",
            ),
            Some(Field::WebpFps) => self.label(
                "0 表示沿用录制帧率。设置较低的上限可以减少帧数。",
                "0 uses the recording frame rate. A lower cap reduces the frame count.",
            ),
            Some(Field::WebpCompression) => self.label(
                "0 – 6。等级越高，编码通常越慢，文件可能更小。",
                "0–6. Higher levels usually take longer and may produce smaller files.",
            ),
            _ if self.lossless => self.label(
                "无损模式保留缩放后画面的颜色。质量值越高，编码器会花更多时间压缩。",
                "Lossless preserves colors after scaling. Higher quality increases compression effort.",
            ),
            _ => self.label(
                "图像质量 0 – 100。降低质量通常能缩小文件，但文字和细节可能变模糊。",
                "Quality: 0–100. Lower values usually reduce file size but can blur text and details.",
            ),
        };
        Self::page()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(Self::heading(
                        Icon::Palette,
                        self.label("压缩模式", "Compression mode"),
                    ))
                    .child(self.dropdown(Dropdown::WebpMode, cx)),
            )
            .child(
                Self::export_row()
                    .child(self.field(Field::WebpQuality, "", cx))
                    .child(self.field(Field::WebpCompression, "", cx)),
            )
            .child(
                Self::export_row()
                    .child(self.field(Field::WebpScale, "%", cx))
                    .child(self.field(Field::WebpFps, "FPS", cx)),
            )
            .child(Self::hint(hint))
    }

    fn mp4_options(&self, cx: &mut Context<Self>) -> Div {
        let hint = match self.active {
            Some(Field::Mp4Bitrate) => self.label(
                "0 表示自动。可指定 1 – 80 Mbps，码率越高通常越清晰，文件也越大。实际码率随画面变化。",
                "0 is automatic. Choose 1–80 Mbps. A higher target usually improves detail and increases file size. Actual bitrate varies.",
            ),
            Some(Field::Mp4Scale) => self.label(
                "10% – 100%。导出后长边最多 3840 像素，短边最多 2160 像素。奇数宽高会补成偶数。",
                "10–100%. Up to 3840 × 2160 in either orientation. Odd dimensions are padded to even numbers.",
            ),
            Some(Field::Mp4Fps) => self.label(
                "0 表示沿用录制帧率。调低上限可减少视频帧数，声音随画面同步。",
                "0 uses the recording frame rate. Lower limits reduce the frame count and keep audio in sync.",
            ),
            Some(Field::Mp4KeySeconds) => self.label(
                "1 – 10 秒。间隔越短，拖动进度条时越容易快速定位，文件通常也越大。",
                "1–10 seconds. Shorter intervals can improve seeking and usually increase file size.",
            ),
            _ => self.label(
                "开启硬件加速后优先使用 NVIDIA NVENC。不可用或关闭时使用 CPU。可在「帧统计」中查看实际编码器。",
                "Hardware acceleration prefers NVIDIA NVENC. If unavailable or disabled, encoding uses the CPU. Profile shows the encoder used.",
            ),
        };
        let select = |label: &'static str, kind, cx: &mut Context<Self>| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(label)
                .child(self.dropdown(kind, cx))
        };
        Self::page()
            .child(
                Self::export_row()
                    .child(select(
                        self.label("H.264 编码偏好", "H.264 preset"),
                        Dropdown::VideoPreset,
                        cx,
                    ))
                    .child(self.field(Field::Mp4Bitrate, "Mbps", cx)),
            )
            .child(
                Self::export_row()
                    .child(self.field(Field::Mp4Scale, "%", cx))
                    .child(self.field(Field::Mp4Fps, "FPS", cx)),
            )
            .child(
                Self::export_row()
                    .child(select(
                        self.label("AAC 音频", "AAC audio"),
                        Dropdown::Mp4Audio,
                        cx,
                    ))
                    .child(self.field(Field::Mp4KeySeconds, self.label("秒", "s"), cx)),
            )
            .child(
                div().flex().child(
                    div()
                        .id("mp4-hardware")
                        .track_focus(&self.hardware_focus)
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(6.))
                        .h(px(30.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(transparent_black())
                        .cursor_pointer()
                        .hover(|d| d.bg(rgb(0xf3f6fa)))
                        .focus(|d| d.border_color(rgb(ACCENT)))
                        .child(Self::checkbox(self.hardware_acceleration))
                        .child(self.label(
                            "硬件加速（NVIDIA NVENC）",
                            "Hardware acceleration (NVIDIA NVENC)",
                        ))
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.hardware_focus.focus(w, cx);
                            s.hardware_acceleration = !s.hardware_acceleration;
                            cx.notify();
                        })),
                ),
            )
            .child(Self::hint(hint))
    }

    fn footer(&self, cx: &mut Context<Self>) -> Div {
        let invalid = Page::ALL
            .into_iter()
            .flat_map(Page::fields)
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
            let (zh, en, lo, hi) = self.field_details(i);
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
                            match s.page {
                                Page::General => {
                                    s.set_language(cfg.english, w, cx);
                                    s.auto_limit = true;
                                    s.close_action = cfg.close_action;
                                    s.audio = cfg.audio;
                                }
                                Page::Gif => {
                                    s.mode = cfg.gif.mode;
                                    s.filter = cfg.gif.filter;
                                }
                                Page::Webp => s.lossless = cfg.webp.lossless,
                                Page::Mp4 => {
                                    s.video_preset = cfg.mp4.preset;
                                    s.hardware_acceleration = cfg.mp4.hardware_acceleration;
                                    s.audio_kbps = cfg.mp4.audio_kbps;
                                }
                                Page::Shortcuts => {
                                    s.shortcuts = cfg.shortcuts;
                                    s.end_capture();
                                    s.shortcut_error = None;
                                }
                            }
                            for i in s.page.fields() {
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
        Handle::new(w).shape(&mut self.shape, Layout::Panel);
        Handle::new(w).print_screen(if self.capturing.is_some() { u8::MAX } else { 0 }, w, cx);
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
            .child(match self.page {
                Page::Gif => self.gif_options(cx),
                Page::Webp => self.webp_options(cx),
                Page::Mp4 => self.mp4_options(cx),
                Page::Shortcuts => self.shortcut_options(cx),
                Page::General => Self::page()
                    .gap(px(12.))
                    .child(self.language(cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(Self::heading(
                                Icon::Window,
                                self.label("关闭主窗口时", "When closing the main window"),
                            ))
                            .child(
                                div()
                                    .w(px(186.))
                                    .child(self.dropdown(Dropdown::CloseAction, cx)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(Self::heading(
                                Icon::Audio,
                                self.label("录制声音（仅视频）", "Record audio (video only)"),
                            ))
                            .child(div().w(px(186.)).child(self.dropdown(Dropdown::Audio, cx))),
                    )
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
                            .child(
                                Self::heading(
                                    Icon::Memory,
                                    self.label(
                                        Field::Memory.details().0,
                                        Field::Memory.details().1,
                                    ),
                                )
                                .child(
                                    div()
                                        .id("auto-limit")
                                        .flex_none()
                                        .px(px(7.))
                                        .rounded(px(5.))
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::NORMAL)
                                        .bg(rgb(if self.auto_limit { 0xe8f5ed } else { 0xeff2f6 }))
                                        .text_color(rgb(if self.auto_limit {
                                            0x19704b
                                        } else {
                                            MUTED
                                        }))
                                        .child(if self.auto_limit {
                                            format!(
                                                "{} · 25% · {} GB",
                                                self.label("自动", "Auto"),
                                                Settings::automatic_limit_mb() / 1024
                                            )
                                        } else {
                                            self.label("手动 · 恢复自动", "Manual · Use auto")
                                                .to_owned()
                                        })
                                        .when(!self.auto_limit, |d| {
                                            d.cursor_pointer()
                                                .hover(|s| s.text_color(rgb(ACCENT)))
                                                .on_click(cx.listener(|s, _, w, cx| {
                                                    s.auto_limit = true;
                                                    s.put(
                                                        Field::Memory,
                                                        Settings::automatic_limit_mb() as u32,
                                                        w,
                                                        cx,
                                                    );
                                                    cx.notify();
                                                }))
                                        }),
                                ),
                            )
                            .child(row().child(self.number(Field::Memory, "MB", cx))),
                    ),
            })
            .child(self.footer(cx))
    }
}
