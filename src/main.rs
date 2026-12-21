#![windows_subsystem = "windows"]

mod capture;
mod dialogs;
mod encode;
mod frames;
mod icons;
mod native;

use capture::Recording;
use encode::{GifFile, Output, Progress};
use frames::{Film, Mode, Settings};
use futures::future::{FutureExt as _, Shared};
use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers as HotModifiers},
};
use gpui::{prelude::*, *};
use icons::{Icon, window_control};
use native::{BUTTON_HEIGHT, DiscardChoice, EDGE, GAP, Handle, SIDE, TITLE, WindowShape};
use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering::Relaxed, mpsc::TryRecvError},
    time::{Duration, Instant},
};

// 录制与编码线程共用已确认的界面语言，设置窗口可独立预览。
static ENGLISH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn tr(zh: &'static str, en: &'static str) -> &'static str {
    if ENGLISH.load(Relaxed) { en } else { zh }
}

fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    if bytes > 500 * KB {
        format!("{:.2} MB", bytes as f64 / (KB * KB) as f64)
    } else if bytes < KB {
        format!("{bytes} B")
    } else {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    }
}

struct SidebarScroll {
    from: Pixels,
    to: Pixels,
    started: Instant,
}

type GifTask = Shared<Task<Result<Arc<GifFile>, String>>>;

struct GifJob {
    cfg: Settings,
    progress: Arc<Progress>,
    task: GifTask,
}

impl GifJob {
    fn matches(&self, cfg: &Settings) -> bool {
        self.cfg.same_gif(cfg)
            && !self.progress.cancel.load(Relaxed)
            && !matches!(self.task.peek(), Some(Err(_)))
    }
}

struct Recorder {
    hwnd: Handle,
    focus: FocusHandle,
    sidebar: ScrollHandle,
    scroll: Option<SidebarScroll>,
    shape: Option<WindowShape>,
    cfg: Settings,
    full: bool,
    film: Film,
    recording: Option<Recording>,
    gif: Option<GifJob>,
    preview: Option<WindowHandle<dialogs::Preview>>,
    opening_preview: bool,
    export: Option<Arc<Progress>>,
    busy: bool,
    dirty: bool,
    status: String,
    hotkeys: Option<GlobalHotKeyManager>,
}

fn shortcut() -> HotKey {
    HotKey::new(Some(HotModifiers::CONTROL), Code::KeyR)
}

impl Recorder {
    fn new(w: &mut Window, cx: &mut Context<Self>) -> Self {
        let hwnd = Handle::new(w);
        hwnd.setup();
        w.set_window_title("GifCam GPUI");
        let focus = cx.focus_handle();
        focus.focus(w, cx);
        let mut cfg = Settings::load();
        ENGLISH.store(cfg.english, Relaxed);
        gpui_component::set_locale(if cfg.english { "en" } else { "zh-CN" });
        if cfg.remember
            && let Some(a) = cfg.position
        {
            cx.foreground_executor()
                .spawn(async move {
                    hwnd.restore(a);
                })
                .detach();
        }
        let hotkeys = GlobalHotKeyManager::new().ok();
        let mut status = String::new();
        if cfg.hotkey
            && !hotkeys
                .as_ref()
                .is_some_and(|m| m.register(shortcut()).is_ok())
        {
            cfg.hotkey = false;
            status = tr("Ctrl+R 已被占用", "Ctrl+R is in use").into();
        }
        let weak = cx.weak_entity();
        w.on_window_should_close(cx, move |w, cx| {
            weak.update(cx, |s, cx| s.can_close(w, cx)).unwrap_or(true)
        });
        cx.spawn_in(w, async move |this, cx| {
            // 等首帧挂载后再订阅录制结果。
            cx.background_executor()
                .timer(Duration::from_millis(32))
                .await;
            loop {
                let Ok(wait) = this.update_in(cx, |s, w, cx| s.tick(w, cx)) else {
                    break;
                };
                cx.background_executor()
                    .timer(Duration::from_millis(wait))
                    .await;
            }
        })
        .detach();
        Self {
            hwnd,
            focus,
            sidebar: ScrollHandle::new(),
            scroll: None,
            shape: None,
            cfg,
            full: false,
            film: vec![],
            recording: None,
            gif: None,
            preview: None,
            opening_preview: false,
            export: None,
            busy: false,
            dirty: false,
            status,
            hotkeys,
        }
    }

    fn persist(&mut self) {
        if self.cfg.remember && !self.hwnd.minimized() {
            self.cfg.position = Some(self.hwnd.area().array());
        }
        if let Err(e) = self.cfg.save() {
            self.status = format!("{}: {e}", tr("保存设置失败", "Could not save settings"));
        }
    }
    fn confirm_discard(
        &mut self,
        new_recording: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if !self.dirty || (new_recording && self.cfg.skip_new_confirmation) {
            then(self, w, cx);
            return;
        }
        self.busy = true;
        let hwnd = self.hwnd;
        cx.spawn_in(w, async move |this, cx| {
            let choice = cx
                .background_spawn(async move { hwnd.confirm_discard(new_recording) })
                .await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.busy = false;
                match choice {
                    DiscardChoice::Cancel => {}
                    DiscardChoice::Discard => then(s, w, cx),
                    DiscardChoice::DiscardAndRemember => {
                        s.cfg.skip_new_confirmation = true;
                        then(s, w, cx);
                        s.persist();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn can_close(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(rec) = &mut self.recording {
            rec.stop();
            return false;
        }
        if let Some(p) = &self.export {
            p.cancel.store(true, Relaxed);
            return false;
        }
        if self.busy {
            return false;
        }
        if self.dirty {
            self.confirm_discard(false, w, cx, |s, w, cx| {
                s.close_gif(cx);
                s.persist();
                w.remove_window();
            });
            return false;
        }
        self.close_gif(cx);
        self.persist();
        true
    }
    fn tick(&mut self, w: &mut Window, cx: &mut Context<Self>) -> u64 {
        let before = self.shape;
        self.hwnd.shape(&mut self.shape, true);
        if before != self.shape {
            cx.notify();
        }
        if let Some(rec) = &self.recording {
            match rec.result.try_recv() {
                Ok((film, res)) => {
                    self.recording = None;
                    self.film = film;
                    self.dirty |= !self.film.is_empty();
                    if self.full {
                        self.hwnd.exclude(false);
                    }
                    self.status = format!(
                        "{} {} · {:.2} s",
                        self.film.len(),
                        tr("帧", "frames"),
                        self.film.iter().map(|s| s.ms).sum::<u64>() as f64 / 1000.
                    );
                    if let Err(e) = res {
                        self.hwnd.error(&format!("{e:#}"));
                    }
                    self.refresh_gif(cx);
                }
                Err(TryRecvError::Disconnected) => {
                    self.recording = None;
                    self.hwnd.exclude(false);
                    self.status = tr("录制线程中断", "Recording interrupted").into();
                    self.refresh_gif(cx);
                }
                Err(TryRecvError::Empty) => {}
            }
            cx.notify();
        }
        if self.export.is_some() || self.preparing().is_some() {
            cx.notify();
        }
        while let Ok(evt) = GlobalHotKeyEvent::receiver().try_recv() {
            if self.cfg.hotkey
                && evt.state == HotKeyState::Pressed
                && evt.id == shortcut().id()
                && self.hwnd.enabled()
            {
                self.toggle(w, cx);
            }
        }
        if self.recording.is_some() || self.cfg.hotkey {
            32
        } else if self.export.is_some() {
            50
        } else {
            160
        }
    }
    fn toggle(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if let Some(rec) = &mut self.recording {
            rec.stop();
            cx.notify();
            return;
        }
        if self.hwnd.minimized() && !self.full {
            self.hwnd.show(true);
            return;
        }
        if self.full && !self.hwnd.exclude(true) {
            self.hwnd.error(tr(
                "系统无法从全屏录制中排除本窗口，请使用区域录制。",
                "Cannot exclude this window from full screen capture. Use region capture.",
            ));
            return;
        }
        if let Some(preview) = self.preview {
            let _ = preview.update(cx, |_, w, _| Handle::new(w).exclude(true));
        }
        self.status.clear();
        match Recording::start(self.hwnd, self.full, self.cfg.clone(), self.film.clone()) {
            Ok(rec) => {
                self.invalidate_gif();
                self.recording = Some(rec);
                self.update_preview(cx);
            }
            Err(e) => {
                self.hwnd.exclude(false);
                if let Some(preview) = self.preview {
                    let _ = preview.update(cx, |_, w, _| Handle::new(w).exclude(false));
                }
                self.hwnd.error(&e.to_string());
            }
        }
        cx.notify();
    }
    fn open(&mut self, path: Option<PathBuf>, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.recording.is_some() {
            return;
        }
        let dialog = rfd::AsyncFileDialog::new()
            .set_parent(w)
            .add_filter("GIF", &["gif"]);
        let cfg = self.cfg.clone();
        self.busy = true;
        cx.spawn_in(w, async move |this, cx| {
            let path = match path {
                Some(p) => Some(p),
                None => dialog.pick_file().await.map(|f| f.path().to_owned()),
            };
            let Some(path) = path else {
                let _ = this.update(cx, |s, cx| {
                    s.busy = false;
                    cx.notify();
                });
                return;
            };
            let _ = this.update(cx, |s, cx| {
                s.status = tr("正在打开…", "Opening…").into();
                cx.notify();
            });
            let result = cx
                .background_spawn(async move { frames::open(&path, &cfg) })
                .await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.busy = false;
                s.status.clear();
                match result {
                    Ok(film) => s.confirm_discard(false, w, cx, move |s, _, cx| {
                        let (width, height) = frames::dimensions(&film);
                        s.invalidate_gif();
                        s.film = film;
                        s.dirty = false;
                        s.full = false;
                        let area = s.hwnd.area();
                        let screen = s.hwnd.screen();
                        if width as i32 + 120 < screen.w && height as i32 + 80 < screen.h {
                            let hwnd = s.hwnd;
                            cx.foreground_executor()
                                .spawn(async move {
                                    hwnd.fit(native::Area {
                                        w: width as i32,
                                        h: height as i32,
                                        ..area
                                    });
                                })
                                .detach();
                        }
                        s.status = format!(
                            "{} {} {}",
                            tr("已打开", "Opened"),
                            s.film.len(),
                            tr("帧", "frames")
                        );
                        s.refresh_gif(cx);
                    }),
                    Err(err) => s
                        .hwnd
                        .error(&format!("{}: {err:#}", tr("打开失败", "Open failed"))),
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn select(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        let hwnd = self.hwnd;
        hwnd.show(false);
        cx.spawn_in(w, async move |this, cx| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(native::select());
            });
            let result = cx.background_spawn(async move { rx.recv().ok() }).await;
            if let Some(Ok(Some((a, _)))) = &result {
                hwnd.fit(*a);
            }
            hwnd.show(true);
            let _ = this.update_in(cx, |s, w, cx| {
                s.busy = false;
                match result {
                    Some(Ok(Some((_, now)))) => {
                        s.full = false;
                        s.hwnd.shape(&mut s.shape, true);
                        if now {
                            s.toggle(w, cx);
                        }
                    }
                    Some(Err(e)) => s.hwnd.error(&format!("{e:#}")),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn preparing(&self) -> Option<&Progress> {
        self.gif
            .as_ref()
            .filter(|job| job.task.peek().is_none())
            .map(|job| &*job.progress)
    }

    fn close_gif(&mut self, cx: &mut Context<Self>) {
        self.invalidate_gif();
        if let Some(window) = self.preview.take() {
            let _ = window.update(cx, |_, w, _| w.remove_window());
        }
    }

    fn invalidate_gif(&mut self) {
        // 保存对话框打开期间，已经提交的保存请求仍持有它自己的快照。
        if let Some(job) = self.gif.take()
            && !self.busy
            && job.task.peek().is_none()
        {
            job.progress.cancel.store(true, Relaxed);
        }
    }

    fn refresh_gif(&mut self, cx: &mut Context<Self>) {
        if self.recording.is_some() {
            return;
        }
        if self.film.is_empty() {
            self.close_gif(cx);
            return;
        }
        if self.gif.as_ref().is_some_and(|job| job.matches(&self.cfg)) {
            return;
        }
        self.invalidate_gif();
        let cfg = self.cfg.clone();
        let film = self.film.clone();
        let progress = Arc::new(Progress::default());
        let worker = progress.clone();
        let settings = cfg.clone();
        let task = cx
            .background_executor()
            .spawn(async move {
                GifFile::prepare(&film, &settings, &worker)
                    .map(Arc::new)
                    .map_err(|e| format!("{e:#}"))
            })
            .shared();
        self.gif = Some(GifJob {
            cfg,
            progress: progress.clone(),
            task: task.clone(),
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if !s
                    .gif
                    .as_ref()
                    .is_some_and(|job| Arc::ptr_eq(&job.progress, &progress))
                {
                    return;
                }
                if !s.busy {
                    s.status = match result {
                        Ok(file) => format!(
                            "{} {} · {:.2} s · {}",
                            file.report.frames,
                            tr("帧", "frames"),
                            s.film.iter().map(|f| f.ms).sum::<u64>() as f64 / 1000.,
                            format_size(file.report.bytes)
                        ),
                        Err(_) if progress.cancel.load(Relaxed) => tr("已取消", "Canceled").into(),
                        Err(_) => tr("GIF 生成失败", "GIF preparation failed").into(),
                    };
                }
                cx.notify();
            });
        })
        .detach();
        self.update_preview(cx);
        cx.notify();
    }

    fn update_preview(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = self.preview else {
            return;
        };
        if handle
            .update(cx, |p, w, cx| {
                if self.recording.is_some() {
                    Handle::new(w).exclude(true);
                    p.pause(w, cx);
                } else if let Some(job) = &self.gif {
                    p.load(
                        job.task.clone(),
                        job.cfg.gif.size(frames::dimensions(&self.film)),
                        w,
                        cx,
                    );
                } else {
                    w.remove_window();
                }
            })
            .is_err()
        {
            self.preview = None;
        }
    }

    fn show_preview(&mut self, w: &Window, cx: &mut Context<Self>) {
        if self.opening_preview || self.film.is_empty() {
            return;
        }
        if let Some(handle) = self.preview
            && handle.update(cx, |_, w, _| w.activate_window()).is_ok()
        {
            return;
        }
        let Some(job) = &self.gif else {
            return;
        };
        let size = job.cfg.gif.size(frames::dimensions(&self.film));
        self.opening_preview = true;
        let window = dialogs::preview(size, w.window_handle(), cx);
        cx.spawn(async move |this, cx| {
            let result = window.await;
            let updated = this.update(cx, |s, cx| {
                s.opening_preview = false;
                match &result {
                    Ok(handle) => {
                        s.preview = Some(*handle);
                        s.update_preview(cx);
                    }
                    Err(err) => s.hwnd.error(&err.to_string()),
                }
            });
            if updated.is_err()
                && let Ok(handle) = result
            {
                let _ = handle.update(cx, |_, w, _| w.remove_window());
            }
        })
        .detach();
    }

    fn save(&mut self, out: Output, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.recording.is_some() || self.film.is_empty() {
            return;
        }
        let ext = out.ext();
        let dialog = rfd::AsyncFileDialog::new()
            .set_parent(w)
            .add_filter(ext.to_ascii_uppercase(), &[ext])
            .set_file_name(format!(
                "{}.{ext}",
                chrono::Local::now().format("%Y-%m-%d %H-%M-%S")
            ));
        let cfg = self.cfg.clone();
        if out == Output::Gif {
            self.refresh_gif(cx);
        }
        let cached = self
            .gif
            .as_ref()
            .filter(|_| out == Output::Gif)
            .map(|job| (job.task.clone(), job.progress.clone()));
        let film = if cached.is_none() {
            self.film.clone()
        } else {
            Film::new()
        };
        self.busy = true;
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            let path = if out == Output::Profile {
                None
            } else if let Some(f) = dialog.save_file().await {
                let p = f.path().to_owned();
                if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) {
                    let _ = this.update(cx, |s, cx| {
                        s.busy = false;
                        s.hwnd.error(&format!(
                            "{} .{ext}",
                            tr("文件扩展名应为", "Expected file extension:")
                        ));
                        cx.notify();
                    });
                    return;
                }
                Some(p)
            } else {
                let _ = this.update(cx, |s, cx| {
                    s.busy = false;
                    cx.notify();
                });
                return;
            };
            let progress = cached
                .as_ref()
                .filter(|(task, _)| task.peek().is_none())
                .map_or_else(|| Arc::new(Progress::default()), |(_, p)| p.clone());
            if this
                .update(cx, |s, cx| {
                    s.export = Some(progress.clone());
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            let start = Instant::now();
            let ready = cached
                .as_ref()
                .is_some_and(|(task, _)| matches!(task.peek(), Some(Ok(_))));
            let result = if let (Some((task, _)), Some(dest)) = (cached, path.as_ref()) {
                let dest = dest.clone();
                match task.await {
                    Ok(file) => {
                        cx.background_spawn(async move { file.save(&dest, &progress) })
                            .await
                    }
                    Err(err) => Err(anyhow::Error::msg(err)),
                }
            } else {
                cx.background_spawn(async move {
                    encode::export(path.as_deref(), out, &film, &cfg, progress)
                })
                .await
            };
            let time = start.elapsed().as_secs_f64();
            let _ = this.update(cx, |s, cx| {
                s.busy = false;
                let cancel = s.export.take().is_some_and(|p| p.cancel.load(Relaxed));
                match result {
                    Ok(report) => {
                        s.status = format!("{} · {:.3} s", format_size(report.bytes), time);
                        if ready {
                            s.status += tr(" · 复用 GIF", " · Cached GIF");
                        } else if ext == "gif" {
                            s.status += &format!(
                                " · {} {}/{}",
                                tr("预编码", "Cached"),
                                report.cached,
                                report.selected
                            );
                        }
                        if out == Output::Profile {
                            dialogs::profile(report, cx);
                        } else {
                            s.dirty = false;
                        }
                    }
                    Err(_) if cancel => s.status = tr("已取消", "Canceled").into(),
                    Err(err) => {
                        s.status = tr("导出失败", "Export failed").into();
                        s.hwnd.error(&format!("{}: {err:#}", s.status));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn scroll_sidebar(&mut self, event: &ScrollEvent, w: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(w.line_height()).y;
        let limit = self.sidebar.max_offset().y;
        if delta == px(0.) || limit <= px(0.) {
            return;
        }
        let from = self.sidebar.offset().y;
        // 连续滚动累加目标位置，反向滚动立即从当前位置折返。
        let base = self
            .scroll
            .as_ref()
            .filter(|a| (a.to > from) == (delta > px(0.)))
            .map_or(from, |a| a.to);
        let to = (base + delta).clamp(-limit, px(0.));
        if event.delta.precise() || cx.reduce_motion() || from == to {
            self.scroll = None;
            self.sidebar.set_offset(point(px(0.), to));
        } else {
            self.scroll = Some(SidebarScroll {
                from,
                to,
                started: Instant::now(),
            });
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn animate_sidebar(&mut self, w: &Window) {
        let Some(scroll) = &self.scroll else {
            return;
        };
        let t = (scroll.started.elapsed().as_secs_f32() / 0.16).min(1.);
        let limit = self.sidebar.max_offset().y;
        let y = scroll.to + (scroll.from - scroll.to) * (1. - t).powi(3);
        self.sidebar
            .set_offset(point(px(0.), y.clamp(-limit, px(0.))));
        if t < 1. && limit > px(0.) {
            w.request_animation_frame();
        } else {
            self.scroll = None;
        }
    }

    fn popup(&mut self, save: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.recording.is_some() {
            return;
        }
        let cfg = &self.cfg;
        let mut items = vec![];
        let mut add =
            |id: usize, text: &str, checked: bool| items.push((id, text.to_string(), checked));
        if save {
            for (i, (mode, zh, en)) in Mode::ALL.iter().enumerate() {
                add(20 + i, tr(zh, en), *mode == cfg.mode);
            }
            add(0, "", false);
            add(35, tr("帧统计", "Profile"), false);
            add(0, "", false);
            add(32, tr("导出为 AVI…", "Export to AVI…"), false);
            add(33, tr("导出为 MP4…", "Export to MP4…"), false);
            add(36, tr("导出为 WebP 动图…", "Export animated WebP…"), false);
        } else {
            add(1, tr("新建\tCtrl+N", "New\tCtrl+N"), false);
            add(2, tr("打开…\tCtrl+O", "Open…\tCtrl+O"), false);
            add(0, "", false);
            for i in 0..3 {
                add(
                    3 + i,
                    &format!("{} FPS\tF{}", cfg.fps[i], i + 1),
                    cfg.rate == i,
                );
            }
            add(0, "", false);
            add(6, tr("框选区域\tCtrl+D", "Draw Selection\tCtrl+D"), false);
            add(7, tr("全屏\tCtrl+F", "Full Screen\tCtrl+F"), self.full);
            add(
                8,
                tr("录制鼠标\tCtrl+C", "Capture Cursor\tCtrl+C"),
                cfg.cursor,
            );
            add(0, "", false);
            add(9, tr("硬盘缓存", "Store frames on disk"), cfg.disk);
            add(
                10,
                tr("全局录制快捷键\tCtrl+R", "Global record shortcut\tCtrl+R"),
                cfg.hotkey,
            );
            add(
                11,
                tr("记住窗口位置和尺寸", "Remember position and size"),
                cfg.remember,
            );
            if cfg.skip_new_confirmation {
                add(
                    13,
                    tr("恢复新建时的放弃提醒", "Restore discard prompt for New"),
                    false,
                );
            }
        }
        let hwnd = self.hwnd;
        // 原生菜单对齐滚动后按钮的可见下沿。
        self.scroll = None;
        let Some(button) = self.sidebar.bounds_for_item(usize::from(save)) else {
            return;
        };
        let viewport = self.sidebar.bounds();
        let bottom = (button.bottom() + self.sidebar.offset().y).min(viewport.bottom());
        let anchor = f32::from(bottom - viewport.top());
        self.busy = true;
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            let id = hwnd.menu(&items, anchor);
            let shift = native::shift();
            let _ = this.update_in(cx, |s, w, cx| {
                s.busy = false;
                if id != 0 {
                    s.action(id, shift, w, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn action(&mut self, id: usize, shift: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.recording.is_some() {
            return;
        }
        match id {
            1 => self.confirm_discard(true, w, cx, move |s, _, cx| {
                s.film.clear();
                s.refresh_gif(cx);
                s.status.clear();
                s.dirty = false;
                if shift {
                    s.cfg.disk = true;
                    s.persist();
                }
            }),
            2 => self.open(None, w, cx),
            3..=5 => self.cfg.rate = id - 3,
            6 => self.select(w, cx),
            7 => self.full = !self.full,
            8 => self.cfg.cursor = !self.cfg.cursor,
            9 => self.cfg.disk = !self.cfg.disk,
            10 => {
                if let Some(manager) = &self.hotkeys {
                    let result = if self.cfg.hotkey {
                        manager.unregister(shortcut())
                    } else {
                        manager.register(shortcut())
                    };
                    match result {
                        Ok(()) => self.cfg.hotkey = !self.cfg.hotkey,
                        Err(err) => self.hwnd.error(&format!(
                            "{}: {err}",
                            tr("无法设置 Ctrl+R", "Cannot set Ctrl+R")
                        )),
                    }
                } else {
                    self.hwnd
                        .error(tr("无法初始化全局快捷键", "Global shortcuts unavailable"));
                }
            }
            11 => self.cfg.remember = !self.cfg.remember,
            13 => self.cfg.skip_new_confirmation = false,
            12 | 26 => {
                dialogs::settings(cx.weak_entity(), &self.cfg, self.hwnd.area(), id == 26, cx)
            }
            20..=25 | 27 => {
                self.cfg.mode = Mode::ALL[id - 20].0;
                self.save(Output::Gif, w, cx);
            }
            31 => {
                self.refresh_gif(cx);
                self.show_preview(w, cx);
            }
            32 => self.save(Output::Avi, w, cx),
            33 => self.save(Output::Mp4, w, cx),
            34 => self.save(Output::Gif, w, cx),
            35 => self.save(Output::Profile, w, cx),
            36 => self.save(Output::Webp, w, cx),
            _ => return,
        }
        self.persist();
        cx.notify();
    }
    fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if e.is_held {
            return;
        }
        let k = e.keystroke.key.as_str();
        let mods = e.keystroke.modifiers;
        if k == "escape" {
            if let Some(p) = &self.export {
                p.cancel.store(true, Relaxed);
            } else if let Some(rec) = &mut self.recording {
                rec.stop();
            } else if let Some(progress) = self.preparing() {
                progress.cancel.store(true, Relaxed);
            }
            return;
        }
        if k == "space" || (mods.control && k == "r" && !self.cfg.hotkey) {
            self.toggle(w, cx);
            return;
        }
        let id = if mods.control {
            match k {
                "n" => 1,
                "o" => 2,
                "d" => 6,
                "f" => 7,
                "c" => 8,
                "u" => 12,
                "s" => 34,
                "p" => 31,
                _ => 0,
            }
        } else {
            match k {
                "f1" => 3,
                "f2" => 4,
                "f3" => 5,
                _ => 0,
            }
        };
        self.action(id, mods.shift, w, cx);
    }
    fn action_button(
        &self,
        id: &'static str,
        icon: Icon,
        text: &'static str,
        command: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let disabled =
            self.busy || self.recording.is_some() || (command == 31 && self.film.is_empty());
        sidebar_button(disabled)
            .id(id)
            .child(
                sidebar_content(icon, disabled, false)
                    .pr(sidebar_inset())
                    .child(div().flex_1().text_center().child(text)),
            )
            .when(!disabled, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(rgb(0xe7f1ff)))
                    .active(|s| s.bg(rgb(0xd4e5fb)))
                    .on_click(cx.listener(move |s, _, w, cx| s.action(command, false, w, cx)))
            })
    }
    fn split(&self, save: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let recording = self.recording.is_some();
        let exporting = self.export.is_some();
        let disabled = if save {
            recording || self.film.is_empty() || (self.busy && !exporting)
        } else {
            self.busy
        };
        let text = if save {
            if exporting {
                tr("取消", "Cancel")
            } else {
                tr("保存", "Save")
            }
        } else if recording {
            tr("停止", "Stop")
        } else {
            tr("录制", "Rec")
        };
        let icon = match (save, recording, exporting) {
            (false, true, _) => Icon::Stop,
            (false, _, _) => Icon::Record,
            (true, _, true) => Icon::Cancel,
            _ => Icon::Save,
        };
        let accent = !save || exporting;
        let item = |id: &'static str, off: bool| {
            div()
                .id(id)
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .when(!off, |d| {
                    d.hover(|s| s.bg(rgb(if accent { 0xffedf1 } else { 0xe7f1ff })))
                        .active(|s| s.bg(rgb(if accent { 0xffd5df } else { 0xd4e5fb })))
                        .cursor_pointer()
                })
        };
        sidebar_button(disabled)
            .when(!save && recording, |d| {
                d.border_color(rgb(0xeb4362)).bg(rgb(0xffe6eb))
            })
            .id(if save { "save-split" } else { "record-split" })
            .on_aux_click(cx.listener(move |s, event: &ClickEvent, w, cx| {
                if event.is_right_click() {
                    s.popup(save, w, cx);
                }
            }))
            .child(
                item(if save { "save" } else { "record" }, disabled)
                    .flex_1()
                    .child(sidebar_content(icon, disabled, accent).child(text))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        if disabled {
                            return;
                        }
                        if !save {
                            s.toggle(w, cx);
                        } else if let Some(p) = &s.export {
                            p.cancel.store(true, Relaxed);
                        } else {
                            s.action(34, false, w, cx);
                        }
                    })),
            )
            .child(
                item(
                    if save { "save-menu" } else { "rec-menu" },
                    recording || self.busy,
                )
                .w(px(24.))
                .flex_none()
                .border_l_1()
                .border_color(rgb(0xcbd2dc))
                .child(Icon::Chevron.draw(
                    14.,
                    if recording || self.busy {
                        0xaab2bd
                    } else {
                        0x27374d
                    },
                ))
                .on_click(cx.listener(move |s, _, w, cx| s.popup(save, w, cx))),
            )
    }
}

fn sidebar_inset() -> Pixels {
    px(if ENGLISH.load(Relaxed) { 9. } else { 14. })
}

// 图标始终左对齐，文字由各按钮按是否带下拉箭头排版。
fn sidebar_content(icon: Icon, disabled: bool, accent: bool) -> Div {
    let color = if disabled {
        0x929ca9
    } else if accent {
        0xe12c53
    } else {
        0x314f74
    };
    div()
        .flex_1()
        .h_full()
        .flex()
        .items_center()
        .pl(sidebar_inset())
        .gap(px(5.))
        .whitespace_nowrap()
        .text_color(rgb(if disabled { 0x929ca9 } else { 0x182538 }))
        .child(icon.draw(16., color))
}

fn sidebar_button(disabled: bool) -> Div {
    div()
        .w_full()
        .h(px(BUTTON_HEIGHT))
        .flex_none()
        .flex()
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .rounded(px(5.))
        .overflow_hidden()
        .border_1()
        .border_color(rgb(if disabled { 0xcbd2dc } else { 0x9caabd }))
        .bg(rgb(if disabled { 0xf5f7fa } else { 0xffffff }))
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

// 内框与 Win32 镂空共用物理坐标，避免布局取整改变线宽。
fn capture_frame(shape: Option<WindowShape>, color: u32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |_, _, w, _| {
            let Some(a) = shape.and_then(|s| s.hole) else {
                return;
            };
            let scale = w.scale_factor();
            let physical = |n: i32| px(n as f32 / scale);
            let hole = Bounds::new(
                point(physical(a.x), physical(a.y)),
                size(physical(a.w), physical(a.h)),
            );
            w.paint_quad(fill(hole.dilate(physical(1)), rgb(color)));
        },
    )
    .absolute()
    .size_full()
}

impl Render for Recorder {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.animate_sidebar(window);
        self.hwnd.shape(&mut self.shape, true);
        let a = if self.full {
            self.hwnd.screen()
        } else {
            self.hwnd.area()
        };
        let recording = self.recording.is_some();
        let stats = if let Some(rec) = &self.recording {
            format!(
                "{} {} · {:.1} s",
                rec.count.load(Relaxed),
                tr("帧", "frames"),
                rec.started.elapsed().as_secs_f32()
            )
        } else if let Some(p) = self.export.as_deref().or_else(|| self.preparing()) {
            format!(
                "{} {}%",
                if self.export.is_some() {
                    tr("正在导出", "Exporting")
                } else {
                    tr("正在生成 GIF", "Preparing GIF")
                },
                p.done.load(Relaxed) * 100 / self.film.len().max(1)
            )
        } else {
            self.status.clone()
        };
        let label = format!(
            "{}{} × {}   ·   {} FPS{}     {}",
            if self.full {
                tr("全屏  ", "Full screen  ")
            } else {
                ""
            },
            a.w,
            a.h,
            self.cfg.fps[self.cfg.rate],
            if self.cfg.cursor {
                tr("  ·  鼠标", "  ·  Cursor")
            } else {
                ""
            },
            stats
        );
        let maximize = if window.is_maximized() {
            Icon::Restore
        } else {
            Icon::Maximize
        };
        let rim = if recording { 0xe32952 } else { 0x50637c };
        window_frame(0xf1f4f8, rim)
            .text_color(rgb(0x171b23))
            .font_family("Microsoft YaHei UI")
            .text_size(px(14.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_drop(cx.listener(|s, paths: &ExternalPaths, w, cx| {
                if let Some(p) = paths.0.first() {
                    s.open(Some(p.clone()), w, cx);
                }
            }))
            .child(
                div()
                    .w_full()
                    .h(px(TITLE - 1.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .bg(rgb(0xf9fafc))
                    .border_b_1()
                    .border_color(rgb(0xc6cfdb))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .pl(px(9.))
                            .gap_2()
                            .window_control_area(WindowControlArea::Drag)
                            .child(icons::logo())
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .whitespace_nowrap()
                                    .child("GifCam GPUI"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .pl_1()
                                    .text_size(px(12.))
                                    .text_color(rgb(0x505865))
                                    .child(label),
                            ),
                    )
                    .child(
                        window_control("min", Icon::Minimize)
                            .on_click(|_, w, _| w.minimize_window()),
                    )
                    .child(window_control("max", maximize).on_click(|_, w, _| w.zoom_window()))
                    .child(window_control("close", Icon::Close).on_click(cx.listener(
                        |s, _, w, cx| {
                            if s.can_close(w, cx) {
                                w.remove_window()
                            }
                        },
                    ))),
            )
            .child(
                div().flex_1().min_h_0().flex().justify_end().child(
                    div()
                        .id("sidebar")
                        .w(px(SIDE - 1.))
                        .h_full()
                        .min_h_0()
                        .overflow_hidden()
                        .track_scroll(&self.sidebar)
                        .on_scroll(cx.listener(Self::scroll_sidebar))
                        .on_mouse_down(MouseButton::Left, cx.listener(|s, _, _, _| s.scroll = None))
                        .pl(px(8.))
                        .pr(px(GAP))
                        .py(px(GAP))
                        .gap(px(GAP))
                        .flex()
                        .flex_col()
                        .justify_start()
                        .child(self.split(false, cx))
                        .child(self.split(true, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_h(px(BUTTON_HEIGHT * 2. + GAP))
                                .flex()
                                .flex_col()
                                .justify_end()
                                .gap(px(GAP))
                                .child(self.action_button(
                                    "preview",
                                    Icon::Preview,
                                    tr("预览", "Preview"),
                                    31,
                                    cx,
                                ))
                                .child(self.action_button(
                                    "settings",
                                    Icon::Settings,
                                    tr("设置", "Settings"),
                                    12,
                                    cx,
                                )),
                        ),
                ),
            )
            .child(capture_frame(self.shape, rim))
    }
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
