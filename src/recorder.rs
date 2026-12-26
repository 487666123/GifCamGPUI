mod layout;
mod lifecycle;
mod output;
mod preferences;
mod recording;

use crate::{
    ENGLISH,
    capture::{CaptureMode, CaptureSource, Recording, StartMode},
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
use output::{CopyRequest, OutputJob};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

pub(crate) type OutputTask = Shared<Task<Result<Arc<EncodedFile>, String>>>;

pub(crate) enum ApplySettingsError {
    Shortcut(Binding),
    Persist(String),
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
        let cfg = settings.unwrap_or_else(|e| {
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
        hotkeys.restore(cfg.shortcuts, &mut status);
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
            // 新片首帧已经通过缓存及尺寸检查，可以释放旧片，避免两段同时占满内存。
            if rec.replacing_previous() && !self.film.is_empty() {
                self.film = Film::default();
                self.dirty = false;
            }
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
            let keys = self.effective_shortcuts();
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
                if let Err(binding) =
                    self.hotkeys
                        .apply_changes(self.cfg.shortcuts, keys, &mut self.status)
                {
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
