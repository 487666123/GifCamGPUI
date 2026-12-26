use super::{ACCENT, Customize, Field, INK, LINE, MUTED, Page, ShortcutError, numbers::PRESETS};
use crate::{
    icons::Icon,
    native::Handle,
    recorder::ApplySettingsError,
    settings::{GifSettings, Mp4Settings, Settings, WebpSettings},
    ui::controls::ButtonStyle,
};
use gpui::{prelude::*, *};

#[derive(Clone, Copy)]
enum Invalid {
    Number(Page, Field),
    Shortcuts,
}

impl Customize {
    fn reset_page(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let cfg = Settings::default();
        self.focus.focus(w, cx);
        match self.page {
            Page::General => {
                self.set_language(cfg.english, w, cx);
                self.auto_limit = cfg.auto_limit;
                self.close_action = cfg.close_action;
                self.audio = cfg.audio;
            }
            Page::Gif => {
                self.mode = cfg.gif.mode;
                self.filter = cfg.gif.filter;
            }
            Page::Webp => self.lossless = cfg.webp.lossless,
            Page::Mp4 => {
                self.video_preset = cfg.mp4.preset;
                self.hardware_acceleration = cfg.mp4.hardware_acceleration;
                self.audio_kbps = cfg.mp4.audio_kbps;
            }
            Page::Shortcuts => {
                self.shortcuts = cfg.shortcuts;
                self.end_capture();
                self.shortcut_error = None;
            }
        }
        for field in self.page.fields() {
            self.put(field, field.initial(&cfg, 640, 360), w, cx);
        }
        cx.notify();
    }

    fn first_invalid(&self, cx: &App) -> Option<Invalid> {
        // 优先提示本页，修正后再按页签顺序指向其他页。
        std::iter::once(self.page)
            .chain(Page::ALL.into_iter().filter(|&page| page != self.page))
            .find_map(|page| {
                if page == Page::Shortcuts {
                    return (!self.shortcuts.valid()).then_some(Invalid::Shortcuts);
                }
                page.fields()
                    .find(|&field| self.invalid(field, cx))
                    .map(|field| Invalid::Number(page, field))
            })
    }

    fn show_invalid(&mut self, error: Invalid, w: &mut Window, cx: &mut Context<Self>) {
        match error {
            Invalid::Number(page, field) => {
                self.show_page(page, w, cx);
                self.focus_number(field, w, cx);
            }
            Invalid::Shortcuts => self.show_page(Page::Shortcuts, w, cx),
        }
    }

    pub(super) fn save(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.end_capture();
        if let Some(error) = self.first_invalid(cx) {
            self.show_invalid(error, w, cx);
            return;
        }
        // 在注册正式快捷键前先释放录入时临时占用的截图键。
        Handle::new(w).print_screen(0, w, cx);
        self.shortcut_error = None;
        let number = |field| self.value(field, cx).unwrap();
        let fps = PRESETS.map(number);
        let (width, height) = (number(Field::Width), number(Field::Height));
        let limit = number(Field::Memory);
        // 固定调色时颜色框不可编辑，优先保留切换前的有效输入。
        let colors = self.checked_value(Field::Colors, cx);
        let gif = GifSettings {
            mode: self.mode,
            colors: colors.map_or_else(|| GifSettings::default().colors, |n| n as usize),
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
        match result {
            Ok(Ok(())) => w.remove_window(),
            Ok(Err(ApplySettingsError::Shortcut(binding))) => {
                self.shortcut_error = Some(ShortcutError::Unavailable(binding));
                self.show_page(Page::Shortcuts, w, cx);
            }
            Ok(Err(ApplySettingsError::Persist(reason))) => {
                let message = self.label(
                    "无法将设置保存到磁盘。已保留当前输入，请检查磁盘空间和写入权限，再点击「保存」重试。",
                    "Could not save settings to disk. Your edits are still here. Check disk space and write permissions, then click Save to retry.",
                );
                Handle::new(w).error(&format!("{message}\n\n{reason}"));
                cx.notify();
            }
            Err(_) => Handle::new(w).error(self.label(
                "主窗口已关闭，无法保存设置。",
                "The main window has closed. Settings could not be saved.",
            )),
        }
    }

    fn invalid_hint(&self, error: Invalid, cx: &mut Context<Self>) -> Stateful<Div> {
        let hint = div()
            .id("invalid-setting")
            .flex()
            .flex_col()
            .text_color(rgb(ACCENT))
            .text_size(px(12.))
            .line_height(px(16.))
            .cursor_pointer()
            .hover(|s| s.underline())
            .on_click(cx.listener(move |s, _, w, cx| s.show_invalid(error, w, cx)));
        match error {
            Invalid::Number(page, field) => {
                let (label, lo, hi) = self.field_details(field);
                hint.when(page != self.page, |d| d.child(self.page_title(page)))
                    .child(label)
                    .child(format!("{lo} – {hi}"))
            }
            Invalid::Shortcuts => hint
                .child(self.page_title(Page::Shortcuts))
                .child(self.label("请修正冲突", "Resolve conflicts")),
        }
    }

    pub(super) fn footer(&self, cx: &mut Context<Self>) -> Div {
        let invalid = self.first_invalid(cx);
        let button = |id: &'static str, style: ButtonStyle, enabled: bool| {
            style
                .item(id, enabled)
                .flex_none()
                .h(px(33.))
                .text_size(px(13.))
                .line_height(px(20.))
                .whitespace_nowrap()
                .font_weight(FontWeight::MEDIUM)
        };
        let framed_button = |id, style, enabled| {
            button(id, style, enabled)
                .px(px(25.))
                .border_1()
                .border_color(transparent_black())
                .rounded(px(7.))
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(63.))
            .gap(px(9.))
            .px(px(22.))
            .bg(rgb(0xf8f9fb))
            .border_t_1()
            .border_color(rgb(0xe3e7ee))
            .child(
                button("defaults", ButtonStyle::Light, true)
                    .gap(px(4.))
                    .text_color(rgb(MUTED))
                    .hover(|s| s.text_color(rgb(INK)))
                    .child(Icon::Reset.draw(14., MUTED))
                    .child(self.label("恢复默认", "Reset"))
                    .on_click(cx.listener(|s, _, w, cx| s.reset_page(w, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when_some(invalid, |d, error| d.child(self.invalid_hint(error, cx))),
            )
            .child(
                framed_button("cancel", ButtonStyle::Light, true)
                    .border_color(rgb(LINE))
                    .bg(white())
                    .child(self.label("取消", "Cancel"))
                    .on_click(|_, w, _| w.remove_window()),
            )
            .child(
                framed_button("apply", ButtonStyle::Primary, invalid.is_none())
                    .text_color(white())
                    .bg(rgb(if invalid.is_some() { 0xd6a5b2 } else { ACCENT }))
                    .when(invalid.is_none(), |b| {
                        b.on_click(cx.listener(|s, _, w, cx| s.save(w, cx)))
                    })
                    .child(self.label("保存", "Save")),
            )
    }
}
