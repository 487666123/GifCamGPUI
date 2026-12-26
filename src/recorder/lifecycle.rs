use super::*;

impl Recorder {
    pub(super) fn confirm_discard(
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

    pub(super) fn close_with(
        &mut self,
        action: CloseAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn exit(&mut self, remember: bool, w: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn reveal_controls(&self, cx: &mut Context<Self>) {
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
}
