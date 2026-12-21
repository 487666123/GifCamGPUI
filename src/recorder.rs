use crate::{
    ENGLISH,
    capture::Recording,
    encode::{self, FrameCache, GifFile, Output, Progress},
    frames::{self, Film},
    native::{self, DiscardChoice, Handle, WindowShape},
    settings::{Mode, Settings},
    tr,
    ui::{self, SidebarScroll, format_size},
};
use futures::future::{FutureExt as _, Shared};
use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers as HotModifiers},
};
use gpui::{prelude::*, *};
use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering::Relaxed, mpsc::TryRecvError},
    time::{Duration, Instant},
};

pub(crate) type GifTask = Shared<Task<Result<Arc<GifFile>, String>>>;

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

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Command {
    New,
    Open,
    Rate(usize),
    Select,
    FullScreen,
    Cursor,
    Disk,
    Hotkey,
    Remember,
    RestoreConfirmation,
    Settings,
    Palette(Mode),
    Preview,
    Profile,
    Save(Output),
}

// 前台操作互斥，后台 GIF 准备和预览可以独立进行。
pub(crate) enum Operation {
    Idle,
    Confirming,
    Opening,
    Selecting,
    Menu,
    ChoosingPath,
    Recording(Recording),
    Exporting(Arc<Progress>),
}

impl Operation {
    pub fn idle(&self) -> bool {
        matches!(self, Self::Idle)
    }
    pub fn recording(&self) -> bool {
        matches!(self, Self::Recording(_))
    }
    pub fn export(&self) -> Option<&Progress> {
        match self {
            Self::Exporting(p) => Some(p),
            _ => None,
        }
    }
}

pub(crate) struct Recorder {
    pub(crate) hwnd: Handle,
    pub(crate) focus: FocusHandle,
    pub(crate) sidebar: ScrollHandle,
    pub(crate) scroll: Option<SidebarScroll>,
    pub(crate) shape: Option<WindowShape>,
    pub(crate) cfg: Settings,
    saved: Settings,
    pub(crate) full: bool,
    pub(crate) film: Film,
    pub(crate) operation: Operation,
    cache: FrameCache,
    gif: Option<GifJob>,
    preview: Option<WindowHandle<ui::Preview>>,
    opening_preview: bool,
    dirty: bool,
    pub(crate) status: String,
    hotkeys: Option<GlobalHotKeyManager>,
}

fn shortcut() -> HotKey {
    HotKey::new(Some(HotModifiers::CONTROL), Code::KeyR)
}

impl Recorder {
    pub(crate) fn new(w: &mut Window, cx: &mut Context<Self>) -> Self {
        let hwnd = Handle::new(w);
        hwnd.setup();
        w.set_window_title("GifCam GPUI");
        let focus = cx.focus_handle();
        focus.focus(w, cx);
        let mut status = String::new();
        let mut cfg = Settings::load().unwrap_or_else(|e| {
            status = format!("设置读取失败，已使用默认值：{e}");
            Settings::default()
        });
        let saved = cfg.clone();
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
            saved,
            full: false,
            film: vec![],
            operation: Operation::Idle,
            cache: FrameCache::default(),
            gif: None,
            preview: None,
            opening_preview: false,
            dirty: false,
            status,
            hotkeys,
        }
    }

    fn persist(&mut self) {
        if self.cfg.remember && !self.hwnd.minimized() {
            self.cfg.position = Some(self.hwnd.area().array());
        }
        if self.cfg != self.saved {
            match self.cfg.save() {
                Ok(()) => self.saved = self.cfg.clone(),
                Err(e) => {
                    self.status = format!("{}: {e}", tr("保存设置失败", "Could not save settings"))
                }
            }
        }
    }

    pub(crate) fn apply_settings(
        &mut self,
        cfg: Settings,
        width: i32,
        height: i32,
        cx: &mut Context<Self>,
    ) {
        let previous = std::mem::replace(&mut self.cfg, cfg);
        if previous.english != self.cfg.english {
            ENGLISH.store(self.cfg.english, Relaxed);
            gpui_component::set_locale(if self.cfg.english { "en" } else { "zh-CN" });
            self.status.clear();
        }
        let hwnd = self.hwnd;
        let area = hwnd.area();
        if area.w != width || area.h != height {
            cx.foreground_executor()
                .spawn(async move {
                    hwnd.fit(native::Area {
                        w: width,
                        h: height,
                        ..area
                    });
                })
                .detach();
            self.full = false;
        }
        self.persist();
        if !self.cfg.same_gif(&previous) {
            self.cache = FrameCache::default();
            self.refresh_gif(cx);
        } else if previous.limit_mb != self.cfg.limit_mb {
            self.cache.resize(&self.cfg, frames::memory(&self.film));
        }
        cx.notify();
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
        self.operation = Operation::Confirming;
        let hwnd = self.hwnd;
        cx.spawn_in(w, async move |this, cx| {
            let choice = cx
                .background_spawn(async move { hwnd.confirm_discard(new_recording) })
                .await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.operation = Operation::Idle;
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
    pub(crate) fn can_close(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Operation::Recording(rec) = &mut self.operation {
            rec.stop();
            return false;
        }
        if let Some(p) = self.operation.export() {
            p.cancel.store(true, Relaxed);
            return false;
        }
        if !self.operation.idle() {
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
        if let Operation::Recording(rec) = &self.operation {
            match rec.result.try_recv() {
                Ok((film, res)) => {
                    self.operation = Operation::Idle;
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
                    self.operation = Operation::Idle;
                    self.cache = FrameCache::default();
                    self.hwnd.exclude(false);
                    self.status = tr("录制线程中断", "Recording interrupted").into();
                    self.refresh_gif(cx);
                }
                Err(TryRecvError::Empty) => {}
            }
            cx.notify();
        }
        if self.operation.export().is_some() || self.preparing().is_some() {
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
        if self.operation.recording() || self.cfg.hotkey {
            32
        } else if self.operation.export().is_some() {
            50
        } else {
            160
        }
    }
    pub(crate) fn toggle(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Operation::Recording(rec) = &mut self.operation {
            rec.stop();
            cx.notify();
            return;
        }
        if !self.operation.idle() {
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
        match Recording::start(
            self.hwnd,
            self.full,
            self.cfg.clone(),
            self.film.clone(),
            self.cache.clone(),
        ) {
            Ok(rec) => {
                self.invalidate_gif();
                self.operation = Operation::Recording(rec);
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
    pub(crate) fn open(&mut self, path: Option<PathBuf>, w: &mut Window, cx: &mut Context<Self>) {
        if !self.operation.idle() {
            return;
        }
        let dialog = rfd::AsyncFileDialog::new()
            .set_parent(w)
            .add_filter("GIF", &["gif"]);
        let cfg = self.cfg.clone();
        self.operation = Operation::Opening;
        cx.spawn_in(w, async move |this, cx| {
            let path = match path {
                Some(p) => Some(p),
                None => dialog.pick_file().await.map(|f| f.path().to_owned()),
            };
            let Some(path) = path else {
                let _ = this.update(cx, |s, cx| {
                    s.operation = Operation::Idle;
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
                s.operation = Operation::Idle;
                s.status.clear();
                match result {
                    Ok(film) => s.confirm_discard(false, w, cx, move |s, _, cx| {
                        let (width, height) = frames::dimensions(&film);
                        s.invalidate_gif();
                        s.cache = FrameCache::default();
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
        self.operation = Operation::Selecting;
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
                s.operation = Operation::Idle;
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
    pub(crate) fn preparing(&self) -> Option<&Progress> {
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
            && !matches!(
                self.operation,
                Operation::ChoosingPath | Operation::Exporting(_)
            )
            && job.task.peek().is_none()
        {
            job.progress.cancel.store(true, Relaxed);
        }
    }

    fn refresh_gif(&mut self, cx: &mut Context<Self>) {
        if self.operation.recording() {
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
        let cache = self.cache.clone();
        let task = cx
            .background_executor()
            .spawn(async move {
                GifFile::prepare(&film, &settings, &worker, &cache)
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
                if s.operation.idle() {
                    s.status = match result {
                        Ok(file) => format!(
                            "{} {} · {:.2} s · {}",
                            file.report.stats.len(),
                            tr("帧", "frames"),
                            s.film.iter().map(|f| f.ms).sum::<u64>() as f64 / 1000.,
                            format_size(file.report.bytes)
                        ),
                        Err(_) if progress.cancel.load(Relaxed) => tr("已取消", "Canceled").into(),
                        Err(err) => {
                            format!("{}: {err}", tr("GIF 生成失败", "GIF preparation failed"))
                        }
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
                if self.operation.recording() {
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
        let window = ui::preview(size, w, cx);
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

    fn show_profile(&mut self, cx: &mut Context<Self>) {
        self.refresh_gif(cx);
        let Some(job) = &self.gif else { return };
        if let Some(Ok(file)) = job.task.peek() {
            ui::profile(file.report.clone(), cx);
            return;
        }
        let task = job.task.clone();
        let progress = job.progress.clone();
        self.operation = Operation::Exporting(progress.clone());
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.operation = Operation::Idle;
                if progress.cancel.load(Relaxed) {
                    s.status = tr("已取消", "Canceled").into();
                } else {
                    match result {
                        Ok(file) => ui::profile(file.report.clone(), cx),
                        Err(err) => s.hwnd.error(&err),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save(&mut self, out: Output, w: &mut Window, cx: &mut Context<Self>) {
        if !self.operation.idle() || self.film.is_empty() {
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
        self.operation = Operation::ChoosingPath;
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            let path = if let Some(f) = dialog.save_file().await {
                let p = f.path().to_owned();
                if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) {
                    let _ = this.update(cx, |s, cx| {
                        s.operation = Operation::Idle;
                        s.hwnd.error(&format!(
                            "{} .{ext}",
                            tr("文件扩展名应为", "Expected file extension:")
                        ));
                        cx.notify();
                    });
                    return;
                }
                p
            } else {
                let _ = this.update(cx, |s, cx| {
                    s.operation = Operation::Idle;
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
                    s.operation = Operation::Exporting(progress.clone());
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
            let result = if let Some((task, _)) = cached {
                match task.await {
                    Ok(file) => {
                        cx.background_spawn(async move { file.save(&path, &progress) })
                            .await
                    }
                    Err(err) => Err(anyhow::Error::msg(err)),
                }
            } else {
                cx.background_spawn(async move {
                    encode::export_video(&path, out, &film, &cfg, &progress)
                })
                .await
            };
            let time = start.elapsed().as_secs_f64();
            let _ = this.update(cx, |s, cx| {
                let cancel = s.operation.export().is_some_and(|p| p.cancel.load(Relaxed));
                s.operation = Operation::Idle;
                match result {
                    Ok(report) => {
                        s.status = format!("{} · {:.3} s", format_size(report.bytes), time);
                        if ready {
                            s.status += tr(" · 复用 GIF", " · Cached GIF");
                        } else if out == Output::Gif {
                            s.status += &format!(
                                " · {} {}/{}",
                                tr("预编码", "Cached"),
                                report.cached,
                                report.selected
                            );
                        }
                        s.dirty = false;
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

    pub(crate) fn action(
        &mut self,
        command: Command,
        shift: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.operation.idle() {
            return;
        }
        match command {
            Command::New => self.confirm_discard(true, w, cx, move |s, _, cx| {
                s.film.clear();
                s.cache = FrameCache::default();
                s.refresh_gif(cx);
                s.status.clear();
                s.dirty = false;
                if shift {
                    s.cfg.disk = true;
                    s.persist();
                }
            }),
            Command::Open => self.open(None, w, cx),
            Command::Rate(i) => self.cfg.rate = i,
            Command::Select => self.select(w, cx),
            Command::FullScreen => self.full = !self.full,
            Command::Cursor => self.cfg.cursor = !self.cfg.cursor,
            Command::Disk => {
                self.cfg.disk = !self.cfg.disk;
                if self.cfg.disk {
                    self.cache = FrameCache::default();
                }
            }
            Command::Hotkey => {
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
            Command::Remember => self.cfg.remember = !self.cfg.remember,
            Command::RestoreConfirmation => self.cfg.skip_new_confirmation = false,
            Command::Settings | Command::Palette(Mode::Custom) => ui::settings(
                cx.weak_entity(),
                &self.cfg,
                self.hwnd.area(),
                command != Command::Settings,
                cx,
            ),
            Command::Palette(mode) => {
                if mode != self.cfg.mode {
                    self.cache = FrameCache::default();
                }
                self.cfg.mode = mode;
                self.save(Output::Gif, w, cx);
            }
            Command::Preview => {
                self.refresh_gif(cx);
                self.show_preview(w, cx);
            }
            Command::Save(out) => self.save(out, w, cx),
            Command::Profile => self.show_profile(cx),
        }
        self.persist();
        cx.notify();
    }
}
