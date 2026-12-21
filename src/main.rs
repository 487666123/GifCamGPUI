#![windows_subsystem = "windows"]

mod capture;
mod encode;
mod frames;
mod icons;
mod native;
mod recorder;
mod settings;
mod ui;

use gpui::{prelude::*, *};
use native::{BUTTON_HEIGHT, EDGE, GAP, SIDE, TITLE};
use recorder::Recorder;
use std::sync::atomic::Ordering::Relaxed;

// 录制与编码线程共用已确认的界面语言，设置窗口可独立预览。
static ENGLISH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn tr(zh: &'static str, en: &'static str) -> &'static str {
    if ENGLISH.load(Relaxed) { en } else { zh }
}

fn main() {
    gpui_platform::application().run(|cx| {
        gpui_component::init(cx);
        gpui_component::Theme::change(gpui_component::ThemeMode::Light, None, cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(
            None,
            size(px(640. + SIDE + EDGE), px(360. + TITLE + EDGE)),
            cx,
        );
        cx.open_window(
            WindowOptions {
                titlebar: None,
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(222.), px(TITLE + BUTTON_HEIGHT * 2. + GAP * 3.))),
                ..Default::default()
            },
            |w, cx| cx.new(|cx| Recorder::new(w, cx)),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
