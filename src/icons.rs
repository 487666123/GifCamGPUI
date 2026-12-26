use gpui::{prelude::*, *};
use std::sync::{Arc, LazyLock};

pub fn logo() -> impl IntoElement {
    static LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!(concat!(env!("OUT_DIR"), "/app.png")).to_vec(),
        ))
    });
    img(LOGO.clone()).size(px(20.)).flex_none()
}

#[derive(Copy, Clone)]
pub enum Icon {
    Minimize,
    Maximize,
    Restore,
    Close,
    Chevron,
    ChevronUp,
    Globe,
    Window,
    Gauge,
    Size,
    Select,
    BorderOnly,
    Memory,
    Settings,
    Palette,
    Reset,
    Check,
    Record,
    Stop,
    Preview,
    Play,
    Pause,
    Copy,
    Audio,
    New,
    Save,
    Cancel,
}

impl Icon {
    pub fn draw(self, side: f32, color: u32) -> Svg {
        let path = match self {
            Self::Minimize => "M4 12h16",
            Self::Maximize => {
                "M6.5 4.5h11a2 2 0 0 1 2 2v11a2 2 0 0 1-2 2h-11a2 2 0 0 1-2-2v-11a2 2 0 0 1 2-2Z"
            }
            Self::Restore => {
                "M8 7V5a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2h-2M5 8h9a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-9a2 2 0 0 1 2-2Z"
            }
            Self::Close => "M5 5l14 14M19 5 5 19",
            Self::Chevron => "m5.5 9 6.5 6.5L18.5 9",
            Self::ChevronUp => "m5.5 15 6.5-6.5 6.5 6.5",
            Self::Globe => {
                "M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0ZM2 12h20M12 2c-5.5 5-5.5 15 0 20 5.5-5 5.5-15 0-20Z"
            }
            Self::Window => {
                "M5 4h14a2.5 2.5 0 0 1 2.5 2.5v11A2.5 2.5 0 0 1 19 20H5a2.5 2.5 0 0 1-2.5-2.5v-11A2.5 2.5 0 0 1 5 4ZM2.5 9h19M6 6.5h.1M9 6.5h.1"
            }
            Self::Gauge => "M3.5 18a10 10 0 1 1 17 0h-17ZM12 14l5-6M5.5 11h1M12 6v1M8 8l.7.7",
            Self::Select => {
                "M3 7V5a2 2 0 0 1 2-2h2m4 0h2m4 0h2a2 2 0 0 1 2 2v2M3 11v2m0 4v2a2 2 0 0 0 2 2h2M21 11v1M11 21h1M11 11l10 4-4 2-2 4Z"
            }
            Self::BorderOnly => {
                "M3 9V6a2 2 0 0 1 2-2h3m8 0h3a2 2 0 0 1 2 2v3m0 6v3a2 2 0 0 1-2 2h-3M8 20H5a2 2 0 0 1-2-2v-3M11 4h2m-2 16h2M3 12h.1M21 12h.1"
            }
            Self::Size => {
                "M3 9V5a2 2 0 0 1 2-2h4m6 0h4a2 2 0 0 1 2 2v4m0 6v4a2 2 0 0 1-2 2h-4m-6 0H5a2 2 0 0 1-2-2v-4M7 9h10v6H7Z"
            }
            Self::Memory => {
                "M7 5h10a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2ZM9 9h6v6H9ZM9 2v3m6-3v3M9 19v3m6-3v3M2 9h3m-3 6h3M19 9h3m-3 6h3"
            }
            Self::Settings => {
                "M10.4 2h3.2l.6 2.3 1.7.7 2.1-1.2 2.2 2.2L19 8.1l.7 1.7 2.3.6v3.2l-2.3.6-.7 1.7 1.2 2.1-2.2 2.2-2.1-1.2-1.7.7-.6 2.3h-3.2l-.6-2.3-1.7-.7L6 20.2 3.8 18 5 15.9l-.7-1.7-2.3-.6v-3.2l2.3-.6.7-1.7L3.8 6 6 3.8 8.1 5l1.7-.7ZM15.5 12a3.5 3.5 0 1 1-7 0 3.5 3.5 0 1 1 7 0Z"
            }
            Self::Palette => {
                "M12 2a10 10 0 1 0 0 20c2.5 0 3.1-1.9 1.9-3.5S14 15 16 15h2a4 4 0 0 0 4-4C22 6 17 2 12 2ZM6.5 13h.1M8 8h.1M13 6.5h.1M17.5 9h.1"
            }
            Self::Reset => "M3 4v6h6M3.5 10a9 9 0 1 1 .7 7",
            Self::Check => "M4 12l5 5L20 6",
            Self::Record => {
                "M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0ZM15.5 12a3.5 3.5 0 1 1-7 0 3.5 3.5 0 1 1 7 0Z"
            }
            Self::Stop => "M6 4h12a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2Z",
            Self::Play => "M6 4.5v15l13-7.5Z",
            Self::Pause => "M5.5 4.5h4v15h-4ZM14.5 4.5h4v15h-4Z",
            Self::Preview => {
                "M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12ZM15 12a3 3 0 1 1-6 0 3 3 0 1 1 6 0Z"
            }
            Self::Copy => {
                "M10 8h9a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2h-9a2 2 0 0 1-2-2v-9a2 2 0 0 1 2-2ZM15 5V4a1 1 0 0 0-1-1H5a2 2 0 0 0-2 2v9a1 1 0 0 0 1 1h1"
            }
            Self::Audio => "M3 9h4l5-4v14l-5-4H3ZM16 9a4 4 0 0 1 0 6M19 6a8 8 0 0 1 0 12",
            Self::New => {
                "M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2ZM12 8v8M8 12h8"
            }
            Self::Save => "M12 3v12m-5-5 5 5 5-5M4 15v3a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-3",
            Self::Cancel => "M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0ZM9 9l6 6m0-6-6 6",
        };
        let data = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24"><path d="{path}" stroke="black" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" fill="none"/></svg>"#
        );
        svg()
            .data(data.as_bytes())
            .size(px(side))
            .flex_none()
            .text_color(rgb(color))
    }
}

pub fn window_control(id: &'static str, icon: Icon) -> Stateful<Div> {
    let close = matches!(icon, Icon::Close);
    div()
        .id(id)
        .group(id)
        .h_full()
        .w(px(39.))
        .flex_none()
        .flex()
        .justify_center()
        .items_center()
        .hover(move |s| s.bg(rgb(if close { 0xd92b4c } else { 0xe4e9f0 })))
        .child(
            icon.draw(16., 0x263244)
                .when(close, |i| i.group_hover(id, |s| s.text_color(white()))),
        )
}
