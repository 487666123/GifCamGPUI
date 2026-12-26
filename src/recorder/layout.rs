use super::*;

impl Recorder {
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

    pub(super) fn sync_shape(&mut self, cx: &mut Context<Self>) {
        let layout = self.layout();
        if self.positioning {
            return;
        }
        if layout == Layout::Frame {
            self.main_hwnd.shape(&mut self.shape, layout);
            // 最小化后客户区坐标失效，保留最后一次移动、缩放后的实际选区。
            if !self.main_hwnd.minimized() {
                let area = self.main_hwnd.area();
                if area.w > 0 && area.h > 0 {
                    self.region = area;
                }
            }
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
    pub(super) fn arrange(&mut self, region: Area, cx: &mut Context<Self>) {
        self.arrange_region(region, None, cx);
    }

    fn arrange_region(&mut self, region: Area, record: Option<StartMode>, cx: &mut Context<Self>) {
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
                if let Some(mode) = record
                    && !s.positioning
                    && s.operation.idle()
                {
                    s.begin_recording(mode, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn set_border_only(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let region = self.region_area();
        self.mode = CaptureMode::Region;
        self.cfg.border_only = enabled;
        self.arrange(region, cx);
        self.persist();
    }

    pub(super) fn set_mode(&mut self, mode: CaptureMode, cx: &mut Context<Self>) {
        // 仅在确认选择后还原，浏览缩略图和取消选择都不改变其他应用的状态。
        if let CaptureMode::Window(target) = mode
            && !target.restore_for_selection()
        {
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

    pub(super) fn remember_toolbar_position(&mut self) {
        // 切换布局时模式可能已经改变，以实际使用的窗口句柄为准。
        if self.toolbar == Some(self.hwnd) && !self.positioning && !self.hwnd.minimized() {
            let area = self.hwnd.outer();
            if area.w > 0 && area.h > 0 {
                self.cfg.toolbar_position = Some([area.x, area.y]);
            }
        }
    }

    pub(super) fn select(&mut self, resume: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_toast();
        let pick = Arc::new(AtomicBool::new(false));
        self.operation = Operation::Selecting(pick.clone());
        self.border = None;
        let hwnd = self.hwnd;
        let was_visible = !hwnd.minimized() && hwnd.visible();
        let confirm = !resume && self.dirty && !self.cfg.skip_new_confirmation;
        let shortcut = self.effective_shortcuts().select;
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
                        if was_visible && !s.positioning {
                            // 缩略图确认后目标已消失，只还原进入框选前可见的界面。
                            hwnd.show(true);
                        }
                    }
                    Some(Ok(Some(native::Selection::Region(area, now)))) if resume => {
                        // 无选框时通过「继续」补选区域，已有录制仍可追加。
                        s.cfg.border_only = true;
                        s.mode = CaptureMode::Region;
                        s.arrange_region(area, now.then_some(StartMode::Append), cx);
                    }
                    Some(Ok(Some(native::Selection::Region(area, now)))) => {
                        // 框选成功后才新建。取消放弃时保留旧选区、录制、声音和预览。
                        s.confirm_discard(DiscardReason::New, w, cx, move |s, _, cx| {
                            if !now {
                                s.clear_recording(cx);
                            }
                            s.cfg.border_only = s.layout() == Layout::Toolbar;
                            s.mode = CaptureMode::Region;
                            s.arrange_region(area, now.then_some(StartMode::Fresh), cx);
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
}
