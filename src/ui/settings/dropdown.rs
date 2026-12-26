use super::{ACCENT, Customize, LINE, MUTED};
use crate::{
    icons::Icon,
    settings::{AudioSource, CloseAction, Mode, Mp4Settings, ScaleFilter, VideoPreset},
};
use gpui::{prelude::*, *};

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

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Dropdown {
    Palette,
    Filter,
    WebpMode,
    VideoPreset,
    Mp4Audio,
    CloseAction,
    Audio,
}

impl Dropdown {
    pub(super) fn len(self) -> usize {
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

impl Customize {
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

    pub(super) fn open_menu(&mut self, kind: Dropdown, w: &mut Window, cx: &mut Context<Self>) {
        self.dropdown_focus[kind as usize].focus(w, cx);
        self.menu = Some((kind, self.selected(kind)));
        cx.notify();
    }

    pub(super) fn choose(&mut self, kind: Dropdown, i: usize, cx: &mut Context<Self>) {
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

    pub(super) fn dropdown(&self, kind: Dropdown, cx: &mut Context<Self>) -> Div {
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
}
