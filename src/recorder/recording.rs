use super::*;

impl Recorder {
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
                self.begin_recording(StartMode::Append, cx);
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
                        s.begin_recording(StartMode::Fresh, cx);
                    }
                });
            })
            .detach();
            return;
        }
        self.begin_recording(StartMode::Fresh, cx);
    }

    pub(super) fn begin_recording(&mut self, mode: StartMode, cx: &mut Context<Self>) {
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
        // 线程创建成功不代表已有首帧。录制器继续持有原片，直到第一帧入库。
        let (film, cache) = if mode == StartMode::Fresh {
            (Film::default(), FrameCache::default())
        } else {
            (self.film.clone(), self.cache.clone())
        };
        match Recording::start(source, mode, self.cfg.clone(), film, cache.clone()) {
            Ok((rec, result)) => {
                self.invalidate_output();
                self.cache = cache;
                self.clipboard_at_stop = None;
                self.operation = Operation::Recording(rec);
                // 采集结束直接唤醒录制器，不依赖窗口是否可见或定时刷新是否执行。
                cx.spawn(async move |this, cx| {
                    let result = result.await.ok();
                    let _ = this.update(cx, |s, cx| s.recording_finished(mode, result, cx));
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
        mode: StartMode,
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
        let recorded = match mode {
            StartMode::Fresh => !film.is_empty(),
            StartMode::Append => duration > self.film.duration_ms(),
        };
        if recorded {
            self.film = film;
            self.dirty = true;
        }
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
    pub(super) fn clear_recording(&mut self, cx: &mut Context<Self>) {
        self.close_output(cx);
        self.film = Film::default();
        self.cache = FrameCache::default();
        self.status.clear();
        self.dirty = false;
    }
}
