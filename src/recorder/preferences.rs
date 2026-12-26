use super::*;

impl Recorder {
    pub(super) fn persist(&mut self) {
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

    pub(crate) fn effective_shortcuts(&self) -> Shortcuts {
        // 暂停注册期间不能把原本全局的截图键改注册到前台窗口，否则关闭设置时会互相抢占。
        if matches!(self.operation, Operation::Settings) {
            return self.cfg.shortcuts;
        }
        self.hotkeys.effective(self.cfg.shortcuts)
    }

    pub(super) fn open_settings(&mut self, cx: &mut Context<Self>) {
        // 从托盘打开时系统可能只禁用隐藏的主窗口，悬浮条仍会收到操作。
        self.operation = Operation::Settings;
        self.hotkeys.suspend();
        let opening = ui::settings(cx.weak_entity(), &self.cfg, self.region_area(), cx);
        cx.spawn(async move |this, cx| {
            if let Err(error) = opening.await {
                let _ = this.update(cx, |s, cx| {
                    s.settings_closed(None, cx);
                    s.hwnd.error(&error.to_string());
                });
            }
        })
        .detach();
    }

    pub(crate) fn settings_closed(&mut self, position: Option<[i32; 2]>, cx: &mut Context<Self>) {
        self.operation = Operation::Idle;
        self.hotkeys.restore(self.cfg.shortcuts, &mut self.status);
        self.sync_preview_shortcut(cx);
        if let Some(position) = position {
            self.cfg.settings_position = Some(position);
            self.persist();
        }
        cx.notify();
    }

    pub(crate) fn apply_settings(
        &mut self,
        mut cfg: Settings,
        width: i32,
        height: i32,
        cx: &mut Context<Self>,
    ) -> Result<(), ApplySettingsError> {
        // 确认新键位可用、配置落盘后再更新界面。无关设置不受临时键位冲突影响。
        if cfg.shortcuts != self.cfg.shortcuts {
            self.hotkeys
                .apply_changes(self.cfg.shortcuts, cfg.shortcuts, &mut self.status)
                .map_err(ApplySettingsError::Shortcut)?;
        }
        let area = self.region_area();
        let updated = Area {
            w: width,
            h: height,
            ..area
        };
        if cfg.remember && !self.hwnd.minimized() {
            cfg.position = Some(updated.array());
        }
        if cfg != self.saved {
            if let Err(error) = cfg.save() {
                self.hotkeys.suspend();
                return Err(ApplySettingsError::Persist(error.to_string()));
            }
            self.saved = cfg.clone();
        }
        let previous = std::mem::replace(&mut self.cfg, cfg);
        if previous.english != self.cfg.english {
            ENGLISH.store(self.cfg.english, Relaxed);
            self.status.clear();
        }
        if self.mode != CaptureMode::Region {
            self.region = updated;
        } else if area != updated {
            self.arrange(updated, cx);
        }
        if !self.cfg.same_gif(&previous) {
            self.cache = FrameCache::default();
        } else if previous.limit_mb != self.cfg.limit_mb {
            self.cache.resize(&self.cfg, frames::memory(&self.film));
        }
        if !self.cfg.same_output(&previous) {
            self.refresh_output(cx);
        }
        cx.notify();
        Ok(())
    }
}
