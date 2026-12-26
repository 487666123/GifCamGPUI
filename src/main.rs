#![windows_subsystem = "windows"]

mod audio;
mod capture;
mod encode;
mod frames;
mod icons;
mod native;
mod recorder;
mod settings;
mod shortcuts;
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
        gpui_base::init(cx);
        // 悬浮条模式从一开始就隐藏主窗口，避免首帧提交前短暂显示系统阴影。
        let settings = settings::Settings::load();
        let show_frame = !settings
            .as_ref()
            .is_ok_and(|cfg| cfg.border_only || cfg.selection != settings::SavedSelection::Region);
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
                show: show_frame,
                focus: show_frame,
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(222.), px(TITLE + BUTTON_HEIGHT * 2. + GAP * 3.))),
                ..Default::default()
            },
            move |w, cx| cx.new(|cx| Recorder::new(settings, w, cx)),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
