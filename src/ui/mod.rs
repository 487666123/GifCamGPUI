mod controls;
mod main_window;
mod preview;
mod profile;
mod settings;
mod toolbar;
pub(crate) use main_window::SidebarScroll;
pub(crate) use toolbar::toolbar;

use gpui::{prelude::*, *};
pub use preview::{Preview, preview};
pub use profile::profile;
pub use settings::settings;

pub(crate) fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    if bytes >= KB * KB * KB {
        format!("{:.2} GB", bytes as f64 / (KB * KB * KB) as f64)
    } else if bytes > 500 * KB {
        format!("{:.2} MB", bytes as f64 / (KB * KB) as f64)
    } else if bytes < KB {
        format!("{bytes} B")
    } else {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    }
}

fn window_frame(background: u32, color: u32) -> Div {
    div()
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .border_1()
        .border_color(rgb(color))
        .bg(rgb(background))
}

fn dialog(cx: &App, width: f32, height: f32) -> WindowOptions {
    WindowOptions {
        kind: WindowKind::Dialog,
        titlebar: None,
        is_minimizable: false,
        is_resizable: false,
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(width), px(height)),
            cx,
        ))),
        ..Default::default()
    }
}

fn header(title: String) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .h(px(38.))
        .flex_none()
        .bg(rgb(0xf5f6f8))
        .text_color(rgb(0x202631))
        .text_size(px(13.))
        .child(
            div()
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .pl_3()
                .window_control_area(WindowControlArea::Drag)
                .child(title),
        )
        .child(
            crate::icons::window_control("close", crate::icons::Icon::Close)
                .on_click(|_, w, _| w.remove_window()),
        )
}
