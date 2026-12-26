use crate::{
    ENGLISH,
    capture::{CaptureMode, CaptureSource, Recording},
    encode::{self, EncodedFile, FrameCache, Output, Progress},
    frames::{self, Film},
    native::{
        self, Area, DiscardChoice, Handle, Layout, SelectionBorder, TargetWindow, Toast,
        ToastMessage, TrayAction, WindowShape,
    },
    settings::{CloseAction, DefaultFormat, SavedSelection, Settings},
    shortcuts::{Binding, GlobalKeys, Shortcuts},
    tr,
    ui::{self, SidebarScroll, format_size},
};
use futures::future::{FutureExt as _, Shared};
use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use gpui::{prelude::*, *};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

pub(crate) type OutputTask = Shared<Task<Result<Arc<EncodedFile>, String>>>;

enum CopyRequest {
    Manual(u32),
    Automatic(u32),
}

struct OutputJob {
    cfg: Settings,
    progress: Arc<Progress>,
    task: OutputTask,
    copy_when_ready: Option<CopyRequest>,
    copied_at: Option<Instant>,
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
    Resume,
    Open,
    Rate(usize),
    CustomFps(u32),
    Select,
    RestoreRegion,
    FullScreen,
    PickWindow,
    SelectWindow(TargetWindow),
    Cursor,
    BorderOnly,
    Disk,
    Hotkey,
    Remember,
    RestoreNewConfirmation,
    RestoreExitConfirmation,
    Exit,
    Settings,
    Preview,
    Profile,
    SetDefaultFormat(DefaultFormat),
    SaveDefault,
    Copy,
    AutoCopy,
    Save(Output),
}

impl Shortcuts {
    pub(crate) fn commands(self) -> [(Binding, Command); 5] {
        [
            (self.select, Command::Select),
            (self.border, Command::BorderOnly),
            (self.new_recording, Command::New),
            (self.save, Command::SaveDefault),
            (self.preview, Command::Preview),
        ]
    }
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
    Selecting(Arc<AtomicBool>),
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
    pub fn stopping(&self) -> bool {
        matches!(self, Self::Recording(rec) if rec.stopping())
    }
    pub fn export(&self) -> Option<&Progress> {
        match self {
            Self::Exporting(p) => Some(p),
            _ => None,
        }
    }
}

pub(crate) struct Recorder {
    // hwnd 指向当前可见的控制界面，托盘和录制状态始终由主窗口持有。
    pub(crate) hwnd: Handle,
    pub(crate) main_hwnd: Handle,
    main_window: WindowHandle<Recorder>,
    toolbar: Option<Handle>,
    pub(crate) menu_arrows: std::rc::Rc<std::cell::Cell<[Area; 2]>>,
    pub(crate) focus: FocusHandle,
    pub(crate) sidebar: ScrollHandle,
    pub(crate) scroll: Option<SidebarScroll>,
    pub(crate) shape: Option<WindowShape>,
    pub(crate) cfg: Settings,
    saved: Settings,
    pub(crate) mode: CaptureMode,
    region: Area,
    border: Option<SelectionBorder>,
    positioning: bool,
    pub(crate) film: Film,
    pub(crate) operation: Operation,
    cache: FrameCache,
    output: Option<OutputJob>,
    clipboard: Option<Arc<EncodedFile>>,
    clipboard_at_stop: Option<u32>,
    toasts: Vec<Toast>,
    toast_animation: Option<Task<()>>,
    preview: Option<WindowHandle<ui::Preview>>,
    opening_preview: bool,
    pending_close: Option<CloseAction>,
    dirty: bool,
    pub(crate) status: String,
    hotkeys: GlobalKeys,
}

impl Recorder {
    pub(crate) fn new(
        settings: anyhow::Result<Settings>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let hwnd = Handle::new(w);
        hwnd.setup();
        w.set_window_title("GifCam GPUI");
        let focus = cx.focus_handle();
        focus.focus(w, cx);
        let mut status = String::new();
        let mut cfg = settings.unwrap_or_else(|e| {
            status = format!("设置读取失败，已使用默认值：{e}");
            Settings::default()
        });
        let saved = cfg.clone();
        ENGLISH.store(cfg.english, Relaxed);
        if !hwnd.install_tray() && status.is_empty() {
            status = tr("系统托盘图标暂不可用", "System tray icon unavailable").into();
        }
        let saved_area = cfg
            .position
            .filter(|_| cfg.remember)
            .and_then(Handle::saved_region);
        let region = saved_area.unwrap_or_else(|| {
            if hwnd.visible() {
                return hwnd.area();
            }
            // 隐藏创建时 GPUI 尚未应用窗口尺寸，不能用系统临时分配的客户区作为选区。
            let screen = hwnd.screen();
            let width = (640. * w.scale_factor()).round() as i32;
            let height = (360. * w.scale_factor()).round() as i32;
            Area {
                x: screen.x + (screen.w - width) / 2,
                y: screen.y + (screen.h - height) / 2,
                w: width,
                h: height,
            }
        });
        let mode = match cfg.selection {
            SavedSelection::Region => CaptureMode::Region,
            SavedSelection::Unselected => CaptureMode::Unselected,
            SavedSelection::Window { hwnd, pid, started } => {
                TargetWindow::from_saved(hwnd, pid, started)
                    .map_or(CaptureMode::Unselected, CaptureMode::Window)
            }
        };
        let arrange = mode != CaptureMode::Region || cfg.border_only || saved_area.is_some();
        let mut hotkeys = GlobalKeys::default();
        hotkeys.restore(&mut cfg.shortcuts, &mut status);
        let weak = cx.weak_entity();
        w.on_window_should_close(cx, move |w, cx| {
            // 标题栏、Alt+F4 和任务栏关闭都交给同一流程处理。
            weak.update(cx, |s, cx| s.request_close(w, cx)).is_err()
        });
        // GPUI 的实体可能关联到最近绘制它的预览或悬浮条。固定使用主窗口，
        // 避免关闭其他窗口后计时、托盘和快捷键一起失效。
        let main_window = w.window_handle().downcast::<Self>().unwrap();
        cx.spawn(async move |this, cx| {
            let mut wait = 32;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(wait))
                    .await;
                wait = match main_window.update(cx, Self::tick) {
                    Ok(delay) => delay,
                    Err(_) if this.upgrade().is_none() => break,
                    Err(_) => 32,
                };
            }
        })
        .detach();
        let mut recorder = Self {
            hwnd,
            main_hwnd: hwnd,
            main_window,
            toolbar: None,
            menu_arrows: Default::default(),
            focus,
            sidebar: ScrollHandle::new(),
            scroll: None,
            shape: None,
            cfg,
            saved,
            mode,
            region,
            border: None,
            positioning: false,
            film: Film::default(),
            operation: Operation::Idle,
            cache: FrameCache::default(),
            output: None,
            clipboard: None,
            clipboard_at_stop: None,
            toasts: Vec::new(),
            toast_animation: None,
            preview: None,
            opening_preview: false,
            pending_close: None,
            dirty: false,
            status,
            hotkeys,
        };
        if arrange {
            recorder.arrange(region, cx);
        }
        recorder
    }

    pub(crate) fn region_area(&self) -> Area {
        if self.layout() == Layout::Frame && !self.positioning && !self.hwnd.minimized() {
            self.hwnd.area()
        } else {
            self.region
        }
    }

    pub(crate) fn layout(&self) -> Layout {
        if self.mode == CaptureMode::Region && !self.cfg.border_only {
            Layout::Frame
        } else {
            Layout::Toolbar
        }
    }

    fn sync_shape(&mut self, cx: &mut Context<Self>) {
        let layout = self.layout();
        if self.positioning {
            return;
        }
        if layout == Layout::Frame {
            self.main_hwnd.shape(&mut self.shape, layout);
        }
        let recording = self.operation.recording();
        if layout != Layout::Toolbar
            || matches!(self.mode, CaptureMode::FullScreen | CaptureMode::Unselected)
            || matches!(self.operation, Operation::Selecting(_))
            || !self.hwnd.visible()
            || (self.hwnd.minimized() && !recording)
        {
            self.border = None;
            return;
        }
        let editable = self.operation.idle() && self.hwnd.enabled();
        if editable
            && (self
                .border
                .as_ref()
                .is_some_and(SelectionBorder::close_requested)
                || matches!(self.mode, CaptureMode::Window(target) if !target.exists()))
        {
            self.mode = CaptureMode::Unselected;
            self.border = None;
            self.persist();
            cx.notify();
            return;
        }
        if let CaptureMode::Window(target) = self.mode {
            if recording {
                self.border = None;
            } else if SelectionBorder::follow(&mut self.border, target, self.hwnd, editable) {
                cx.notify();
            }
            return;
        }
        if let Some(border) = &mut self.border {
            let dragging = border.dragging();
            if border.update(recording, editable).is_err() {
                self.border = None;
            } else {
                let finished = dragging && !border.dragging();
                if self.region != border.area() {
                    self.region = border.area();
                    cx.notify();
                }
                if finished {
                    self.persist();
                }
            }
        }
        if self.border.is_none() {
            self.border = SelectionBorder::new(self.region, recording, self.hwnd);
            if self.border.is_none() {
                self.hwnd.error(tr(
                    "无法创建选区边框，已恢复完整窗口。",
                    "Cannot create the selection border. Restoring the full window.",
                ));
                self.set_border_only(false, cx);
            }
        }
    }

    // 布局切换期间 Win32 仍可能返回旧的面板尺寸，此时始终使用选区快照。
    fn arrange(&mut self, region: Area, cx: &mut Context<Self>) {
        self.arrange_region(region, false, cx);
    }

    fn arrange_region(&mut self, region: Area, record: bool, cx: &mut Context<Self>) {
        self.remember_toolbar_position();
        self.region = region;
        self.border = None;
        self.scroll = None;
        self.sidebar.set_offset(Default::default());
        self.positioning = true;
        let main = self.main_hwnd;
        let previous = self.hwnd;
        let layout = self.layout();
        let toolbar = self.toolbar;
        // 首次打开或原显示器断开时，悬浮条跟随录制目标。
        let placement = match self.mode {
            CaptureMode::Region => region,
            CaptureMode::Window(target) if target.available() => target.bounds(),
            _ => previous.screen(),
        };
        // 全屏录制取悬浮条所在的屏幕，恢复位置时不能切换录制目标。
        let position = self.cfg.toolbar_position.filter(|&[x, y]| {
            self.mode != CaptureMode::FullScreen
                || ((placement.x..placement.x + placement.w).contains(&x)
                    && (placement.y..placement.y + placement.h).contains(&y))
        });
        let opening = (layout == Layout::Toolbar && toolbar.is_none())
            .then(|| ui::toolbar(cx.weak_entity(), cx));
        cx.spawn(async move |this, cx| {
            let toolbar = match opening {
                Some(task) => match task
                    .await
                    .and_then(|window| window.update(cx, |_, w, _| Handle::new(w)))
                {
                    Ok(handle) => {
                        // 在 GPUI 回调外修改样式和尺寸，让同步的 WM_SIZE 可以更新视口。
                        handle.setup_toolbar();
                        Some(handle)
                    }
                    Err(err) => {
                        let _ = this.update(cx, |s, cx| {
                            s.main_hwnd.error(&format!(
                                "{}: {err}",
                                tr("无法打开悬浮条", "Cannot open toolbar")
                            ));
                            s.set_border_only(false, cx);
                        });
                        return;
                    }
                },
                None => toolbar,
            };
            if this.upgrade().is_none() {
                return;
            }
            let hwnd = if layout == Layout::Toolbar {
                toolbar.expect("悬浮条已创建")
            } else {
                main
            };
            if previous != hwnd {
                previous.hide();
            }
            if layout == Layout::Toolbar {
                hwnd.arrange_toolbar(placement, position);
            } else {
                hwnd.fit(region);
            }
            if previous != hwnd || !hwnd.visible() {
                hwnd.reveal();
            }
            let _ = this.update(cx, |s, cx| {
                s.toolbar = toolbar;
                s.hwnd = hwnd;
                s.positioning = false;
                s.sync_shape(cx);
                s.persist();
                if record && !s.positioning && s.operation.idle() {
                    s.begin_recording(false, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn set_border_only(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let region = self.region_area();
        self.mode = CaptureMode::Region;
        self.cfg.border_only = enabled;
        self.arrange(region, cx);
        self.persist();
    }

    fn set_mode(&mut self, mode: CaptureMode, cx: &mut Context<Self>) {
        // 仅在确认选择后还原，浏览缩略图和取消选择都不改变其他应用的状态。
        if let CaptureMode::Window(target) = mode
            && !target.restore_for_selection()
        {
            if !self.hwnd.visible() {
                self.hwnd.show(true);
            }
            self.hwnd.error(tr(
                "无法还原目标窗口，请重新选择。",
                "Cannot restore the target window. Choose another window.",
            ));
            return;
        }
        let area = self.region_area();
        self.mode = mode;
        self.arrange(area, cx);
    }

    fn remember_toolbar_position(&mut self) {
        // 切换布局时模式可能已经改变，以实际使用的窗口句柄为准。
        if self.toolbar == Some(self.hwnd) && !self.positioning && !self.hwnd.minimized() {
            let area = self.hwnd.outer();
            if area.w > 0 && area.h > 0 {
                self.cfg.toolbar_position = Some([area.x, area.y]);
            }
        }
    }

    fn persist(&mut self) {
        self.cfg.selection = match self.mode {
            CaptureMode::Unselected => SavedSelection::Unselected,
            CaptureMode::Window(target) => target.saved(),
            CaptureMode::Region | CaptureMode::FullScreen => SavedSelection::Region,
        };
        self.remember_toolbar_position();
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

    pub(crate) fn suspend_shortcuts(&mut self) {
        self.hotkeys.suspend();
    }

    pub(crate) fn settings_closed(&mut self, position: [i32; 2], cx: &mut Context<Self>) {
        self.hotkeys
            .restore(&mut self.cfg.shortcuts, &mut self.status);
        self.cfg.settings_position = Some(position);
        self.persist();
        cx.notify();
    }

    pub(crate) fn apply_settings(
        &mut self,
        cfg: Settings,
        width: i32,
        height: i32,
        cx: &mut Context<Self>,
    ) -> Result<(), Binding> {
        self.hotkeys.apply(cfg.shortcuts)?;
        let area = self.region_area();
        let previous = std::mem::replace(&mut self.cfg, cfg);
        if previous.english != self.cfg.english {
            ENGLISH.store(self.cfg.english, Relaxed);
            self.status.clear();
        }
        let updated = Area {
            w: width,
            h: height,
            ..area
        };
        if self.mode != CaptureMode::Region {
            self.region = updated;
        } else if area != updated {
            self.arrange(updated, cx);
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
        if previous.shortcuts.save != self.cfg.shortcuts.save
            && let Some(preview) = self.preview
        {
            let _ = preview.update(cx, |_, w, cx| {
                Handle::new(w).print_screen(self.cfg.shortcuts.save.local_print_screen(), w, cx);
            });
        }
        cx.notify();
        Ok(())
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
    pub(crate) fn request_close(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.close_with(self.cfg.close_action, w, cx);
    }

    pub(crate) fn hide_to_tray(&mut self, remember: bool, cx: &mut Context<Self>) {
        if !self.main_hwnd.install_tray() {
            self.hwnd.error(tr(
                "无法创建系统托盘图标，已保留主窗口。",
                "Cannot create the system tray icon. The main window was kept open.",
            ));
            return;
        }
        self.hwnd.show(false);
        if remember {
            self.cfg.close_action = CloseAction::Tray;
        }
        if self.mode == CaptureMode::Region {
            self.stop_recording(cx);
        }
        // 预览是独立的顶层窗口，收起时释放预览，保留录制和编码缓存。
        self.close_preview(cx);
        self.border = None;
        self.persist();
    }

    fn close_with(&mut self, action: CloseAction, w: &mut Window, cx: &mut Context<Self>) {
        if action == CloseAction::Tray
            && matches!(
                self.operation,
                Operation::Idle | Operation::Recording(_) | Operation::Exporting(_)
            )
        {
            self.hide_to_tray(false, cx);
            return;
        }
        if self.operation.recording() {
            // 收到最后一批帧后再询问，避免把关闭提示录进画面。
            self.pending_close = Some(action);
            self.stop_recording(cx);
            return;
        }
        if let Some(p) = self.operation.export() {
            p.cancel.store(true, Relaxed);
            return;
        }
        if !self.operation.idle() {
            return;
        }
        if action == CloseAction::Exit {
            self.exit(false, w, cx);
            return;
        }
        self.operation = Operation::Confirming;
        let hwnd = self.hwnd;
        cx.spawn_in(w, async move |this, cx| {
            let choice = cx
                .background_spawn(async move { hwnd.choose_close() })
                .await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.operation = Operation::Idle;
                match choice {
                    Some((CloseAction::Tray, remember)) => s.hide_to_tray(remember, cx),
                    Some((CloseAction::Exit, remember)) => s.exit(remember, w, cx),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn exit(&mut self, remember: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.confirm_discard(DiscardReason::Exit, w, cx, move |s, w, cx| {
            // 在放弃未保存内容的提示中取消时，也不改变关闭偏好。
            if remember {
                s.cfg.close_action = CloseAction::Exit;
            }
            s.close_output(cx);
            s.persist();
            let main = s.main_window;
            if w.window_handle() == main.into() {
                w.remove_window();
            } else {
                cx.defer(move |cx| {
                    let _ = main.update(cx, |_, w, _| w.remove_window());
                });
            }
        });
    }
    fn tick(&mut self, w: &mut Window, cx: &mut Context<Self>) -> u64 {
        if !self.positioning
            && let Some(action) = self.main_hwnd.take_tray_action()
            && self.hwnd.enabled()
        {
            match action {
                TrayAction::ShowFull
                    if self.layout() == Layout::Toolbar && self.operation.idle() =>
                {
                    self.set_border_only(false, cx);
                }
                TrayAction::Reveal | TrayAction::ShowFull => {
                    let hwnd = self.hwnd;
                    cx.foreground_executor()
                        .spawn(async move { hwnd.reveal() })
                        .detach();
                }
                TrayAction::Record => self.toggle(w, cx),
                TrayAction::Select => self.action(Command::Select, false, w, cx),
                TrayAction::Settings => self.action(Command::Settings, false, w, cx),
                TrayAction::Exit => {
                    if self.operation.export().is_some() {
                        self.pending_close = Some(CloseAction::Exit);
                    }
                    self.close_with(CloseAction::Exit, w, cx);
                    return 32;
                }
            }
        }
        let before = self.shape;
        self.sync_shape(cx);
        if before != self.shape {
            cx.notify();
        }
        if let Operation::Recording(rec) = &mut self.operation {
            rec.displayed_level = rec.level.take().max(rec.displayed_level - 0.08);
            cx.notify();
        }
        if self.operation.idle()
            && let Some(action) = self.pending_close.take()
        {
            self.close_with(action, w, cx);
            return 32;
        }
        if self.operation.export().is_some() || self.preparing().is_some() {
            cx.notify();
        }
        if let Some(job) = &mut self.output
            && job
                .copied_at
                .is_some_and(|t| t.elapsed() >= Duration::from_millis(1200))
        {
            job.copied_at = None;
            cx.notify();
        }
        while let Ok(evt) = GlobalHotKeyEvent::receiver().try_recv() {
            if evt.state != HotKeyState::Pressed || !self.hwnd.enabled() {
                continue;
            }
            let keys = self.cfg.shortcuts;
            if keys.record.global && evt.id == keys.record.key.id() {
                self.record_shortcut(false, w, cx);
            } else if keys.resume.global && evt.id == keys.resume.key.id() {
                self.record_shortcut(true, w, cx);
            } else if keys.visibility.global && evt.id == keys.visibility.key.id() {
                self.toggle_visibility(cx);
            } else if let Some((_, command)) = keys
                .commands()
                .into_iter()
                .find(|(b, _)| b.global && b.key.id() == evt.id)
            {
                self.action(command, false, w, cx);
            }
        }
        if self.border.as_ref().is_some_and(SelectionBorder::dragging) {
            8
        } else if self.border.is_some() && self.operation.idle() {
            16
        } else if self.operation.recording() || self.hotkeys.enabled() {
            32
        } else if self.operation.export().is_some() {
            50
        } else {
            160
        }
    }
    pub(crate) fn toggle_visibility(&mut self, cx: &mut Context<Self>) {
        if self.positioning
            || !matches!(
                self.operation,
                Operation::Idle | Operation::Recording(_) | Operation::Exporting(_)
            )
        {
            return;
        }
        if self.hwnd.visible() && !self.hwnd.minimized() {
            self.hide_to_tray(false, cx);
        } else {
            self.reveal_controls(cx);
        }
    }

    fn reveal_controls(&self, cx: &mut Context<Self>) {
        let hwnd = self.hwnd;
        cx.spawn(async move |this, cx| {
            hwnd.reveal();
            let _ = this.update(cx, |s, cx| {
                s.sync_shape(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn record_shortcut(&mut self, resume: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.positioning || matches!(self.operation, Operation::Selecting(_)) {
            return;
        }
        let hwnd = self.hwnd;
        if !hwnd.visible() || hwnd.minimized() {
            // 快捷键首次只唤出控制界面；托盘的显式录制命令仍直接开始或停止。
            self.reveal_controls(cx);
            return;
        }
        if resume && self.operation.idle() {
            if self.mode == CaptureMode::Unselected {
                self.select(true, w, cx);
            } else {
                self.begin_recording(false, cx);
            }
        } else {
            self.toggle(w, cx);
        }
    }

    pub(crate) fn stop_recording(&mut self, cx: &mut Context<Self>) {
        if let Operation::Recording(rec) = &mut self.operation {
            if self.cfg.auto_copy {
                self.clipboard_at_stop
                    .get_or_insert_with(Handle::clipboard_sequence);
            }
            rec.stop();
            cx.notify();
        }
    }

    pub(crate) fn toggle(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.positioning {
            return;
        }
        if self.operation.recording() {
            self.stop_recording(cx);
            return;
        }
        if !self.operation.idle() {
            return;
        }
        if self.mode == CaptureMode::Unselected {
            self.select(false, w, cx);
        } else if !self.film.is_empty() {
            self.confirm_discard(DiscardReason::New, w, cx, |s, w, cx| s.start_new(w, cx));
        } else {
            self.start_new(w, cx);
        }
    }

    fn start_new(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.mode == CaptureMode::Region && (self.hwnd.minimized() || !self.hwnd.visible()) {
            let hwnd = self.hwnd;
            cx.spawn_in(w, async move |this, cx| {
                hwnd.reveal();
                let _ = this.update(cx, |s, cx| {
                    if s.operation.idle()
                        && s.mode == CaptureMode::Region
                        && hwnd.visible()
                        && !hwnd.minimized()
                    {
                        s.sync_shape(cx);
                        s.begin_recording(true, cx);
                    }
                });
            })
            .detach();
            return;
        }
        self.begin_recording(true, cx);
    }

    fn begin_recording(&mut self, fresh: bool, cx: &mut Context<Self>) {
        self.dismiss_toast();
        if let CaptureMode::Window(target) = self.mode
            && !target.available()
        {
            self.hwnd.error(tr(
                "请还原或重新选择要录制的窗口。",
                "Restore or reselect the window to record.",
            ));
            return;
        }
        if matches!(self.mode, CaptureMode::Window(_)) {
            // 窗口采集使用系统录制边框，不把待机框的尺寸写回独立选区。
            self.border = None;
        } else if let Some(border) = &mut self.border {
            // Ctrl 也可用于录制快捷键。首帧抓取前先移除选区内的拖动控件。
            if let Err(err) = border.update(true, false) {
                self.hwnd.error(&err.to_string());
                return;
            }
            self.region = border.area();
        }
        let source = match self.mode {
            CaptureMode::Unselected => return,
            CaptureMode::Region if self.cfg.border_only => CaptureSource::Screen(self.region),
            CaptureMode::Region => CaptureSource::Frame(self.hwnd),
            CaptureMode::FullScreen => CaptureSource::Screen(self.hwnd.screen()),
            CaptureMode::Window(target) => CaptureSource::Window(target),
        };
        if matches!(source, CaptureSource::Screen(_)) && !self.hwnd.exclude(true) {
            self.hwnd.error(tr(
                "无法从画面中排除控制面板，请改用完整录制框。",
                "Cannot exclude the control panel. Use the full recording frame.",
            ));
            return;
        }
        if let Some(preview) = self.preview {
            let _ = preview.update(cx, |_, w, _| Handle::new(w).exclude(true));
        }
        self.status.clear();
        // 采集启动成功后才释放旧录制，避免窗口不可用等错误导致内容丢失。
        let (film, cache) = if fresh {
            (Film::default(), FrameCache::default())
        } else {
            (self.film.clone(), self.cache.clone())
        };
        match Recording::start(source, self.cfg.clone(), film, cache) {
            Ok((rec, result)) => {
                if fresh {
                    self.clear_recording(cx);
                } else {
                    self.invalidate_output();
                }
                self.clipboard_at_stop = None;
                self.operation = Operation::Recording(rec);
                // 采集结束直接唤醒录制器，不依赖窗口是否可见或定时刷新是否执行。
                cx.spawn(async move |this, cx| {
                    let result = result.await.ok();
                    let _ = this.update(cx, |s, cx| s.recording_finished(result, cx));
                })
                .detach();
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
    fn recording_finished(
        &mut self,
        result: Option<(Film, anyhow::Result<()>)>,
        cx: &mut Context<Self>,
    ) {
        self.operation = Operation::Idle;
        self.hwnd.exclude(false);
        cx.notify();
        let Some((film, res)) = result else {
            self.cache = FrameCache::default();
            self.refresh_output(cx);
            self.status = tr("录制线程中断", "Recording interrupted").into();
            return;
        };
        let duration = film.duration_ms();
        let recorded = duration > self.film.duration_ms();
        self.film = film;
        self.dirty |= !self.film.is_empty();
        self.status = format!(
            "{} {} · {:.2} s",
            self.film.len(),
            tr("帧", "frames"),
            duration as f64 / 1000.
        );
        if let Err(e) = res {
            self.hwnd.error(&format!("{e:#}"));
        } else if recorded {
            self.show_message(ToastMessage::Recorded, cx);
        }
        self.refresh_output(cx);
        // 只给本次停录生成的成品登记请求，导入、切换格式和调整参数不触发。
        if self.cfg.auto_copy
            && recorded
            && let Some(job) = &mut self.output
        {
            let sequence = self
                .clipboard_at_stop
                .take()
                .unwrap_or_else(Handle::clipboard_sequence);
            job.copy_when_ready = Some(CopyRequest::Automatic(sequence));
        }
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
                        let mut area = s.region_area();
                        let screen = s.hwnd.screen();
                        if width as i32 + 120 < screen.w && height as i32 + 80 < screen.h {
                            area.w = width as i32;
                            area.h = height as i32;
                        }
                        s.mode = CaptureMode::Region;
                        s.arrange(area, cx);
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
    fn clear_recording(&mut self, cx: &mut Context<Self>) {
        self.close_output(cx);
        self.film = Film::default();
        self.cache = FrameCache::default();
        self.status.clear();
        self.dirty = false;
    }

    fn select(&mut self, resume: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_toast();
        let pick = Arc::new(AtomicBool::new(false));
        self.operation = Operation::Selecting(pick.clone());
        self.border = None;
        let hwnd = self.hwnd;
        let was_visible = !hwnd.minimized() && hwnd.visible();
        let confirm = !resume && self.dirty && !self.cfg.skip_new_confirmation;
        let shortcut = self.cfg.shortcuts.select;
        let current = match self.mode {
            CaptureMode::Window(target) => Some(target),
            _ => None,
        };
        cx.spawn_in(w, async move |this, cx| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(native::select(
                    shortcut,
                    &pick,
                    was_visible.then_some(hwnd),
                    current,
                ));
            });
            let result = cx.background_spawn(async move { rx.recv().ok() }).await;
            if was_visible
                && (!matches!(result, Some(Ok(Some(_))))
                    || (confirm && matches!(result, Some(Ok(Some(native::Selection::Region(..)))))))
            {
                hwnd.reveal();
            }
            let _ = this.update_in(cx, |s, w, cx| {
                s.operation = Operation::Idle;
                match result {
                    Some(Ok(Some(native::Selection::Window(target)))) => {
                        s.set_mode(CaptureMode::Window(target), cx);
                    }
                    Some(Ok(Some(native::Selection::Region(area, now)))) if resume => {
                        // 无选框时通过「继续」补选区域，已有录制仍可追加。
                        s.cfg.border_only = true;
                        s.mode = CaptureMode::Region;
                        s.arrange_region(area, now, cx);
                    }
                    Some(Ok(Some(native::Selection::Region(area, now)))) => {
                        // 框选成功后才新建。取消放弃时保留旧选区、录制、声音和预览。
                        s.confirm_discard(DiscardReason::New, w, cx, move |s, _, cx| {
                            s.clear_recording(cx);
                            s.cfg.border_only = s.layout() == Layout::Toolbar;
                            s.mode = CaptureMode::Region;
                            s.arrange_region(area, now, cx);
                        });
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
        self.close_preview(cx);
    }

    fn close_preview(&mut self, cx: &mut Context<Self>) {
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
            copy_when_ready: None,
            copied_at: None,
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                let Some(job) = s
                    .output
                    .as_mut()
                    .filter(|job| Arc::ptr_eq(&job.progress, &progress))
                else {
                    return;
                };
                // 只处理当前成品的复制请求，避免覆盖等待期间用户另行复制的内容。
                if let Some(CopyRequest::Manual(sequence) | CopyRequest::Automatic(sequence)) =
                    job.copy_when_ready.take()
                    && !progress.cancel.load(Relaxed)
                {
                    match &result {
                        Ok(file) => s.copy_file(file.clone(), Some(sequence), cx),
                        Err(_) => s.show_message(ToastMessage::EncodingFailed, cx),
                    }
                }
                if s.status.is_empty() {
                    s.status = match result {
                        Ok(file) => format!(
                            "{} {} · {:.2} s",
                            file.report.stats.len(),
                            tr("帧", "frames"),
                            s.film.duration_ms() as f64 / 1000.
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
                Handle::new(w).print_screen(self.cfg.shortcuts.save.local_print_screen(), w, cx);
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
        let opened_from_tray = !self.hwnd.visible();
        let window = ui::preview(size, self.main_window, w, cx);
        cx.spawn(async move |this, cx| {
            let result = window.await;
            let updated = this.update(cx, |s, cx| {
                s.opening_preview = false;
                match &result {
                    Ok(handle) if !opened_from_tray && !s.hwnd.visible() => {
                        let _ = handle.update(cx, |_, w, _| w.remove_window());
                    }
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

    pub(crate) fn copied(&self) -> bool {
        self.output
            .as_ref()
            .is_some_and(|job| job.copied_at.is_some())
    }

    fn dismiss_toast(&mut self) {
        self.toast_animation = None;
        self.toasts.clear();
    }

    fn show_message(&mut self, message: ToastMessage, cx: &mut Context<Self>) {
        if matches!(
            self.operation,
            Operation::Selecting(_) | Operation::Recording(_)
        ) {
            return;
        }
        if self
            .toasts
            .iter_mut()
            .any(|card| card.extend(self.hwnd, message))
        {
            return;
        }
        let Ok(card) = Toast::new(self.hwnd, message) else {
            self.status = message.text().into();
            return;
        };
        // 最新提示靠近任务栏，录制完成和自动复制可同时显示。
        self.toasts.insert(0, card);
        self.toasts.truncate(3);
        // 动画独立于主窗口刷新频率；停留期间不轮询，也不触发悬浮条重绘。
        self.toast_animation = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(Some(delay)) = this.update(cx, |s, _| {
                    let mut lift = 0;
                    let mut next = None;
                    s.toasts.retain(|card| {
                        let Some(delay) = card.advance(&mut lift) else {
                            return false;
                        };
                        next = Some(delay.min(next.unwrap_or(delay)));
                        true
                    });
                    next
                }) else {
                    break;
                };
                cx.background_executor().timer(delay).await;
            }
        }));
    }

    fn copy_file(&mut self, file: Arc<EncodedFile>, expected: Option<u32>, cx: &mut Context<Self>) {
        let message = match self.main_hwnd.copy_file(&file.path, expected) {
            Ok(false) => ToastMessage::Skipped,
            Ok(true) => {
                // 保留剪贴板引用的成品，新建或续录后仍可粘贴，无需再写一份文件。
                self.clipboard = Some(file);
                Toast::play_chime();
                ToastMessage::Copied
            }
            Err(_) => ToastMessage::Failed,
        };
        if let Some(job) = &mut self.output {
            job.copied_at = (message == ToastMessage::Copied).then(Instant::now);
        }
        self.show_message(message, cx);
    }

    fn copy_recording(&mut self, cx: &mut Context<Self>) {
        if self.film.is_empty() {
            return;
        }
        self.refresh_output(cx);
        let Some(job) = &mut self.output else {
            return;
        };
        if let Some(Ok(file)) = job.task.peek().cloned() {
            job.copy_when_ready = None;
            self.copy_file(file, None, cx);
        } else {
            job.copy_when_ready = Some(CopyRequest::Manual(Handle::clipboard_sequence()));
        }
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
            Film::default()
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
                        s.show_message(ToastMessage::Saved, cx);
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
        // 全局热键由主线程接收，连按时框选窗口可能尚未创建。
        if command == Command::Select
            && let Operation::Selecting(pick) = &self.operation
        {
            // 同一轮选择中，每次按键切换一次。连续两次未处理的切换相互抵消。
            pick.fetch_xor(true, Relaxed);
            return;
        }
        if self.positioning
            || !(self.operation.idle()
                || (command == Command::AutoCopy && self.operation.recording()))
        {
            return;
        }
        match command {
            Command::New => self.confirm_discard(DiscardReason::New, w, cx, move |s, _, cx| {
                s.clear_recording(cx);
                if shift {
                    s.cfg.disk = true;
                    s.persist();
                }
            }),
            Command::Resume => self.record_shortcut(true, w, cx),
            Command::Open => self.open(None, w, cx),
            Command::Rate(_) | Command::CustomFps(_) => {
                let previous = self.cfg.clone();
                if let Command::Rate(i) = command {
                    self.cfg.rate = i;
                    self.cfg.custom_fps = None;
                } else if let Command::CustomFps(fps) = command {
                    if let Some(i) = self.cfg.fps.iter().position(|&n| n == fps) {
                        self.cfg.rate = i;
                        self.cfg.custom_fps = None;
                    } else {
                        self.cfg.custom_fps = Some(fps.clamp(1, crate::settings::MAX_FPS));
                    }
                }
                if !self.cfg.same_output(&previous) {
                    self.refresh_output(cx);
                }
            }
            Command::Select => self.select(false, w, cx),
            Command::RestoreRegion => {
                // 还原尺寸在事件结束后执行，此时不能把面板尺寸当成录制区域写入配置。
                self.set_mode(CaptureMode::Region, cx);
                return;
            }
            Command::FullScreen => self.set_mode(CaptureMode::FullScreen, cx),
            Command::PickWindow => self.pick_window(w, cx),
            Command::SelectWindow(target) => self.set_mode(CaptureMode::Window(target), cx),
            Command::Cursor => self.cfg.cursor = !self.cfg.cursor,
            Command::BorderOnly => {
                self.set_border_only(self.layout() == Layout::Frame, cx);
                return;
            }
            Command::Disk => {
                self.cfg.disk = !self.cfg.disk;
                if self.cfg.disk {
                    self.cache = FrameCache::default();
                }
            }
            Command::Hotkey => {
                let mut keys = self.cfg.shortcuts;
                keys.record.global = !keys.record.global;
                if let Err(binding) = self.hotkeys.apply(keys) {
                    self.hwnd.error(&format!(
                        "{}: {}",
                        binding.name(),
                        tr("无法注册全局快捷键", "Cannot register global shortcut")
                    ));
                } else {
                    self.cfg.shortcuts = keys;
                }
            }
            Command::Remember => self.cfg.remember = !self.cfg.remember,
            Command::RestoreNewConfirmation => self.cfg.skip_new_confirmation = false,
            Command::RestoreExitConfirmation => self.cfg.skip_exit_confirmation = false,
            Command::Exit => {
                self.exit(false, w, cx);
                return;
            }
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
            Command::Copy => self.copy_recording(cx),
            Command::AutoCopy => {
                self.cfg.auto_copy = !self.cfg.auto_copy;
                if !self.cfg.auto_copy
                    && let Some(job) = &mut self.output
                    && matches!(job.copy_when_ready, Some(CopyRequest::Automatic(_)))
                {
                    job.copy_when_ready = None;
                }
            }
            Command::Save(out) => self.save(out, w, cx),
            Command::Profile => self.show_profile(cx),
        }
        self.persist();
        cx.notify();
    }
}
