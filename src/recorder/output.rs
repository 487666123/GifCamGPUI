use super::*;

pub(super) enum CopyRequest {
    Manual(u32),
    Automatic(u32),
}

pub(super) struct OutputJob {
    cfg: Settings,
    progress: Arc<Progress>,
    task: OutputTask,
    pub(super) copy_when_ready: Option<CopyRequest>,
    pub(super) copied_at: Option<Instant>,
}

impl OutputJob {
    fn matches(&self, cfg: &Settings) -> bool {
        self.cfg.same_output(cfg)
            && !self.progress.cancel.load(Relaxed)
            && match self.task.peek() {
                None => true,
                Some(Err(_)) => false,
                // 临时成品可能已被移走或清理，下次保存、复制或预览时从原片重新生成。
                Some(Ok(file)) => file
                    .path
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.len() == file.report.bytes),
            }
    }
}

impl Recorder {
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

    pub(super) fn close_output(&mut self, cx: &mut Context<Self>) {
        self.invalidate_output();
        self.close_preview(cx);
    }

    pub(super) fn close_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(window) = self.preview.take() {
            let _ = window.update(cx, |_, w, _| w.remove_window());
        }
    }

    pub(super) fn invalidate_output(&mut self) {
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

    pub(super) fn refresh_output(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn sync_preview_shortcut(&self, cx: &mut Context<Self>) {
        if let Some(preview) = self.preview {
            let mask = self.effective_shortcuts().save.local_print_screen();
            let _ = preview.update(cx, |_, w, cx| Handle::new(w).print_screen(mask, w, cx));
        }
    }

    pub(super) fn update_preview(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = self.preview else {
            return;
        };
        if handle
            .update(cx, |p, w, cx| {
                Handle::new(w).print_screen(
                    self.effective_shortcuts().save.local_print_screen(),
                    w,
                    cx,
                );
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

    pub(super) fn show_preview(&mut self, w: &Window, cx: &mut Context<Self>) {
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

    pub(super) fn show_profile(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn dismiss_toast(&mut self) {
        self.toast_animation = None;
        self.toasts.clear();
    }

    pub(super) fn show_message(&mut self, message: ToastMessage, cx: &mut Context<Self>) {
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

    pub(super) fn copy_recording(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn save(&mut self, out: Output, w: &mut Window, cx: &mut Context<Self>) {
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
                .map_or_else(
                    || Arc::new(Progress::default()),
                    |(_, p)| {
                        p.reserve_copy();
                        p.clone()
                    },
                );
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
}
