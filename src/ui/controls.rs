use gpui::{prelude::*, *};

#[derive(Clone, Copy)]
pub(super) enum SplitLayout {
    Sidebar,
    Toolbar,
    Compact(f32),
}

#[derive(Clone, Copy)]
pub(super) enum ButtonStyle {
    Light,
    LightAccent,
    Primary,
    Dark,
    DarkAction,
    DarkClose,
}

impl ButtonStyle {
    // 只统一交互反馈，按钮的尺寸、底色和内容由所在面板决定。
    pub(super) fn apply(self, button: Stateful<Div>, enabled: bool) -> Stateful<Div> {
        let (hover, pressed) = match self {
            Self::Light => (rgb(0xe7f1ff), rgb(0xd4e5fb)),
            Self::LightAccent => (rgb(0xffedf1), rgb(0xffd5df)),
            Self::Primary => (rgb(0xbd2044), rgb(0xa31b3b)),
            Self::Dark => (rgb(0x364152), rgb(0x455267)),
            Self::DarkAction => (rgba(0xffffff18), rgba(0x00000026)),
            Self::DarkClose => (rgb(0xb32646), rgb(0x942039)),
        };
        button.when(enabled, |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(hover))
                .active(move |s| s.bg(pressed))
        })
    }

    pub(super) fn item(self, id: &'static str, enabled: bool) -> Stateful<Div> {
        self.apply(div().id(id).flex().items_center().justify_center(), enabled)
    }
}
