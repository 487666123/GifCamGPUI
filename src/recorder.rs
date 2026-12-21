use crate::{
    ENGLISH,
    capture::{CaptureMode, Recording},
    encode::{self, EncodedFile, FrameCache, Output, Progress},
    frames::{self, Film},
    native::{self, Area, DiscardChoice, Handle, TargetWindow, WindowShape},
    settings::{DefaultFormat, Settings},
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

pub(crate) type OutputTask = Shared<Task<Result<Arc<EncodedFile>, String>>>;

struct OutputJob {
    cfg: Settings,
    progress: Arc<Progress>,
    task: OutputTask,
}

impl OutputJob {
    fn matches(&self, cfg: &Settings) -> bool {
        self.cfg.same_output(cfg)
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
    RestoreRegion,
    FullScreen,
    PickWindow,
    SelectWindow(TargetWindow),
    Cursor,
    Disk,
    Hotkey,
    Remember,
    RestoreNewConfirmation,
    RestoreExitConfirmation,
    Settings,
    Preview,
    Profile,
    SetDefaultFormat(DefaultFormat),
    SaveDefault,
    Save(Output),
}

#[derive(Clone, Copy, PartialEq)]
enum DiscardReason {
    New,
    Open,
    Exit,
}

// 前台操作互斥，后台动图生成和预览可以独立进行。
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
    pub(crate) mode: CaptureMode,
    region: Area,
    pub(crate) film: Film,
    pub(crate) operation: Operation,
    cache: FrameCache,
    output: Option<OutputJob>,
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
            mode: CaptureMode::Region,
            region: hwnd.area(),
            film: vec![],
            operation: Operation::Idle,
            cache: FrameCache::default(),
            output: None,
            preview: None,
            opening_preview: false,
            dirty: false,
            status,
            hotkeys,
        }
    }

    fn region_area(&self) -> Area {
        if self.mode == CaptureMode::Region {
            self.hwnd.area()
        } else {
            self.region
        }
    }

    fn set_mode(&mut self, mode: CaptureMode, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        let was_region = self.mode == CaptureMode::Region;
        if was_region {
            self.region = self.hwnd.area();
        }
        self.mode = mode;
        self.scroll = None;
        self.sidebar.set_offset(Default::default());
        let region = self.region;
        let hwnd = self.hwnd;
        if was_region || mode == CaptureMode::Region {
            // 调整原生窗口可能同步触发 GPUI 的尺寸消息，先退出当前事件。
            cx.foreground_executor()
                .spawn(async move {
                    hwnd.panel(mode != CaptureMode::Region);
                    if mode == CaptureMode::Region {
                        hwnd.fit(region);
                    }
                })
                .detach();
        }
        cx.notify();
    }

    fn persist(&mut self) {
        if self.cfg.remember && !self.hwnd.minimized() {
            self.cfg.position = Some(self.region_area().array());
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
            self.status.clear();
        }
        let hwnd = self.hwnd;
        let area = self.region_area();
        if self.mode != CaptureMode::Region {
            self.region = Area {
                w: width,
                h: height,
                ..area
            };
        } else if area.w != width || area.h != height {
            cx.foreground_executor()
                .spawn(async move {
                    hwnd.fit(native::Area {
                        w: width,
                        h: height,
                        ..area
                    });
                })
                .detach();
        }
        self.persist();
        if !self.cfg.same_gif(&previous) {
            self.cache = FrameCache::default();
        } else if previous.limit_mb != self.cfg.limit_mb {
            self.cache.resize(&self.cfg, frames::memory(&self.film));
        }
        if !self.cfg.same_output(&previous) {
            self.refresh_output(cx);
        }
        cx.notify();
    }
    fn confirm_discard(
        &mut self,
        reason: DiscardReason,
        w: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let skip = match reason {
            DiscardReason::New => self.cfg.skip_new_confirmation,
            DiscardReason::Exit => self.cfg.skip_exit_confirmation,
            DiscardReason::Open => false,
        };
        if !self.dirty || skip {
            then(self, w, cx);
            return;
        }
        self.operation = Operation::Confirming;
        let hwnd = self.hwnd;
        cx.spawn_in(w, async move |this, cx| {
            let choice = cx
                .background_spawn(
                    async move { hwnd.confirm_discard(reason != DiscardReason::Open) },
                )
                .await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.operation = Operation::Idle;
                match choice {
                    DiscardChoice::Cancel => {}
                    DiscardChoice::Discard => then(s, w, cx),
                    DiscardChoice::DiscardAndRemember => {
                        match reason {
                            DiscardReason::New => s.cfg.skip_new_confirmation = true,
                            DiscardReason::Exit => s.cfg.skip_exit_confirmation = true,
                            DiscardReason::Open => {}
                        }
                        s.persist();
                        then(s, w, cx);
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
            self.confirm_discard(DiscardReason::Exit, w, cx, |s, w, cx| {
                s.close_output(cx);
                s.persist();
                w.remove_window();
            });
            return false;
        }
        self.close_output(cx);
        self.persist();
        true
    }
    fn tick(&mut self, w: &mut Window, cx: &mut Context<Self>) -> u64 {
        let before = self.shape;
        self.hwnd
            .shape(&mut self.shape, self.mode == CaptureMode::Region);
        if before != self.shape {
            cx.notify();
        }
        if let Operation::Recording(rec) = &self.operation {
            match rec.result.try_recv() {
                Ok((film, res)) => {
                    self.operation = Operation::Idle;
                    self.film = film;
                    self.dirty |= !self.film.is_empty();
                    if self.mode == CaptureMode::FullScreen {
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
                    self.refresh_output(cx);
                }
                Err(TryRecvError::Disconnected) => {
                    self.operation = Operation::Idle;
                    self.cache = FrameCache::default();
                    self.hwnd.exclude(false);
                    self.status = tr("录制线程中断", "Recording interrupted").into();
                    self.refresh_output(cx);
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
        if self.hwnd.minimized() && self.mode == CaptureMode::Region {
            self.hwnd.show(true);
            return;
        }
        if let CaptureMode::Window(target) = self.mode
            && !target.available()
        {
            self.hwnd.error(tr(
                "请还原或重新选择要录制的窗口。",
                "Restore or reselect the window to record.",
            ));
            return;
        }
        if self.mode == CaptureMode::FullScreen && !self.hwnd.exclude(true) {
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
            self.mode,
            self.cfg.clone(),
            self.film.clone(),
            self.cache.clone(),
        ) {
            Ok(rec) => {
                self.invalidate_output();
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
                    Ok(film) => s.confirm_discard(DiscardReason::Open, w, cx, move |s, _, cx| {
                        let (width, height) = frames::dimensions(&film);
                        s.invalidate_output();
                        s.cache = FrameCache::default();
                        s.film = film;
                        s.dirty = false;
                        let area = s.region_area();
                        s.set_mode(CaptureMode::Region, cx);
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
                        s.refresh_output(cx);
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
                hwnd.panel(false);
                hwnd.fit(*a);
            }
            hwnd.show(true);
            let _ = this.update_in(cx, |s, w, cx| {
                s.operation = Operation::Idle;
                match result {
                    Some(Ok(Some((_, now)))) => {
                        s.mode = CaptureMode::Region;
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
        self.output
            .as_ref()
            .filter(|job| job.task.peek().is_none())
            .map(|job| &*job.progress)
    }

    pub(crate) fn output_size_label(&self) -> Option<String> {
        let file = self.output.as_ref()?.task.peek()?.as_ref().ok()?;
        Some(format!(
            "{} {}",
            file.report.format.name(),
            format_size(file.report.bytes)
        ))
    }

    fn close_output(&mut self, cx: &mut Context<Self>) {
        self.invalidate_output();
        if let Some(window) = self.preview.take() {
            let _ = window.update(cx, |_, w, _| w.remove_window());
        }
    }

    fn invalidate_output(&mut self) {
        // 保存对话框打开期间，已经提交的保存请求仍持有它自己的快照。
        if let Some(job) = self.output.take()
            && !matches!(
                self.operation,
                Operation::ChoosingPath | Operation::Exporting(_)
            )
            && job.task.peek().is_none()
        {
            job.progress.cancel.store(true, Relaxed);
        }
    }

    fn refresh_output(&mut self, cx: &mut Context<Self>) {
        if self.operation.recording() {
            return;
        }
        if self.film.is_empty() {
            self.close_output(cx);
            return;
        }
        if self
            .output
            .as_ref()
            .is_some_and(|job| job.matches(&self.cfg))
        {
            return;
        }
        self.invalidate_output();
        self.status.clear();
        let cfg = self.cfg.clone();
        let film = self.film.clone();
        let progress = Arc::new(Progress::default());
        let worker = progress.clone();
        let settings = cfg.clone();
        let cache = self.cache.clone();
        let task = cx
            .background_executor()
            .spawn(async move {
                EncodedFile::prepare(&film, &settings, &worker, &cache)
                    .map(Arc::new)
                    .map_err(|e| format!("{e:#}"))
            })
            .shared();
        self.output = Some(OutputJob {
            cfg,
            progress: progress.clone(),
            task: task.clone(),
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if !s
                    .output
                    .as_ref()
                    .is_some_and(|job| Arc::ptr_eq(&job.progress, &progress))
                {
                    return;
                }
                if s.status.is_empty() {
                    s.status = match result {
                        Ok(file) => format!(
                            "{} {} · {:.2} s",
                            file.report.stats.len(),
                            tr("帧", "frames"),
                            s.film.iter().map(|f| f.ms).sum::<u64>() as f64 / 1000.
                        ),
                        Err(_) if progress.cancel.load(Relaxed) => tr("已取消", "Canceled").into(),
                        Err(err) => {
                            format!(
                                "{} {}: {err}",
                                Output::from(s.cfg.default_format).name(),
                                tr("生成失败", "preparation failed")
                            )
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
                } else if let Some(job) = &self.output {
                    p.load(
                        job.task.clone(),
                        job.cfg.output_size(frames::dimensions(&self.film)),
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
        let Some(job) = &self.output else {
            return;
        };
        let size = job.cfg.output_size(frames::dimensions(&self.film));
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
        self.refresh_output(cx);
        let Some(job) = &self.output else { return };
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
        let is_default = out == Output::from(cfg.default_format);
        if is_default {
            self.refresh_output(cx);
        }
        let cached = self
            .output
            .as_ref()
            .filter(|_| is_default)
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
                    encode::export_once(&path, out, &film, &cfg, &progress)
                })
                .await
            };
            let time = start.elapsed().as_secs_f64();
            let _ = this.update(cx, |s, cx| {
                let cancel = s.operation.export().is_some_and(|p| p.cancel.load(Relaxed));
                s.operation = Operation::Idle;
                match result {
                    Ok(report) => {
                        s.status = format!("{} · {:.3} s", out.name(), time);
                        if ready {
                            s.status += tr(" · 复用缓存", " · Cached");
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
            Command::New => self.confirm_discard(DiscardReason::New, w, cx, move |s, _, cx| {
                s.film.clear();
                s.cache = FrameCache::default();
                s.refresh_output(cx);
                s.status.clear();
                s.dirty = false;
                if shift {
                    s.cfg.disk = true;
                    s.persist();
                }
            }),
            Command::Open => self.open(None, w, cx),
            Command::Rate(i) => {
                let previous = self.cfg.webp_fps();
                self.cfg.rate = i;
                if self.cfg.default_format == DefaultFormat::Webp && self.cfg.webp_fps() != previous
                {
                    self.refresh_output(cx);
                }
            }
            Command::Select => self.select(w, cx),
            Command::RestoreRegion => {
                // 还原尺寸在事件结束后执行，此时不能把面板尺寸当成录制区域写入配置。
                self.set_mode(CaptureMode::Region, cx);
                return;
            }
            Command::FullScreen => self.set_mode(CaptureMode::FullScreen, cx),
            Command::PickWindow => self.pick_window(w, cx),
            Command::SelectWindow(target) => self.set_mode(CaptureMode::Window(target), cx),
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
            Command::RestoreNewConfirmation => self.cfg.skip_new_confirmation = false,
            Command::RestoreExitConfirmation => self.cfg.skip_exit_confirmation = false,
            Command::Settings => ui::settings(cx.weak_entity(), &self.cfg, self.region_area(), cx),
            Command::Preview => {
                self.refresh_output(cx);
                self.show_preview(w, cx);
            }
            Command::SetDefaultFormat(format) => {
                if self.cfg.default_format != format {
                    self.cfg.default_format = format;
                    self.cache = FrameCache::default();
                    self.refresh_output(cx);
                }
            }
            Command::SaveDefault => self.save(self.cfg.default_format.into(), w, cx),
            Command::Save(out) => self.save(out, w, cx),
            Command::Profile => self.show_profile(cx),
        }
        self.persist();
        cx.notify();
    }
}
