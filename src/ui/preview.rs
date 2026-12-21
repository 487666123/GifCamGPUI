use super::{dialog, format_size, header, window_frame};
use crate::{
    Recorder,
    encode::{EncodedFile, Output},
    frames::swap_rb,
    native::{Handle, WindowShape},
    recorder::{Command, OutputTask},
    tr,
};
use gpui::{prelude::*, *};
use image::{
    AnimationDecoder,
    codecs::{gif::GifDecoder, webp::WebPDecoder},
};
use std::{
    fs::File,
    io::BufReader,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

pub struct Preview {
    owner: AnyWindowHandle,
    shape: Option<WindowShape>,
    focus: FocusHandle,
    title: String,
    current: Option<Arc<RenderImage>>,
    playback: Option<Task<()>>,
    dimensions: (u32, u32),
    size: Size<Pixels>,
}

fn preview_size((width, height): (u32, u32), w: &Window, cx: &App) -> Size<Pixels> {
    // 图片尺寸是物理像素，窗口客户区使用逻辑像素，另外预留标题栏和边框。
    let available = w
        .display(cx)
        .map(|d| d.visible_bounds().size)
        .unwrap_or_else(|| size(px(962.), px(660.)));
    let scale = ((f32::from(available.width) - 2.).max(1.) / width as f32)
        .min((f32::from(available.height) - 40.).max(1.) / height as f32)
        .min(1. / w.scale_factor());
    size(
        px((width as f32 * scale).ceil().max(310.) + 2.),
        px((height as f32 * scale).ceil().max(100.) + 40.),
    )
}

pub fn preview(
    dimensions: (u32, u32),
    parent: &Window,
    cx: &mut App,
) -> Task<anyhow::Result<WindowHandle<Preview>>> {
    let owner = parent.window_handle();
    let size = preview_size(dimensions, parent, cx);
    let mut opts = dialog(cx, size.width.into(), size.height.into());
    opts.display_id = parent.display(cx).map(|d| d.id());
    opts.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
        opts.display_id,
        size,
        cx,
    )));
    // Windows 上模态对话框会禁用主窗口，预览期间需要允许续录和调整参数。
    opts.kind = WindowKind::Normal;
    cx.open_window(opts, move |w, cx| {
        Handle::new(w).setup();
        let focus = cx.focus_handle();
        focus.focus(w, cx);
        cx.new(|cx: &mut Context<Preview>| {
            cx.observe_window_bounds(w, Preview::fit).detach();
            cx.observe_window_display(w, Preview::fit).detach();
            Preview {
                owner,
                shape: None,
                focus,
                title: String::new(),
                current: None,
                playback: None,
                dimensions,
                size,
            }
        })
    })
}

impl Preview {
    fn fit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let size = preview_size(self.dimensions, w, cx);
        if self.size != size {
            self.size = size;
            w.resize(size);
            cx.notify();
        }
    }

    pub fn pause(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        // 丢弃旧任务会断开解码队列，避免旧帧覆盖刷新后的画面。
        self.playback = None;
        if let Some(old) = self.current.take() {
            let _ = w.drop_image(old);
        }
        self.title = tr(
            "录制中，停止后刷新预览",
            "Recording · Preview will refresh when stopped",
        )
        .into();
        cx.notify();
    }

    pub fn load(
        &mut self,
        task: OutputTask,
        dimensions: (u32, u32),
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pause(w, cx);
        Handle::new(w).exclude(false);
        w.set_window_title(tr("GifCam GPUI · 预览", "GifCam GPUI · Preview"));
        self.dimensions = dimensions;
        self.fit(w, cx);
        self.title = tr("正在生成预览…", "Preparing preview…").into();
        self.playback = Some(cx.spawn_in(w, async move |this, cx| {
            let file = match task.await {
                Ok(file) => file,
                Err(err) => {
                    let _ = this.update(cx, |p, cx| p.failed(&err, cx));
                    return;
                }
            };
            let (width, height) = dimensions;
            if this
                .update(cx, |p, cx| {
                    p.title = format!(
                        "{}    {width} × {height}     {}",
                        file.report.format.name(),
                        format_size(file.report.bytes)
                    );
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            // 直接解码待保存的动图，限制队列以免把长录屏全部展开到内存。
            let (tx, rx) = mpsc::sync_channel(2);
            let worker = std::thread::Builder::new()
                .name("preview".into())
                .spawn(move || {
                    if let Err(err) = decode(&file, &tx) {
                        let _ = tx.send(Err(format!("{err:#}")));
                    }
                });
            if let Err(err) = worker {
                let _ = this.update(cx, |p, cx| p.failed(&err.to_string(), cx));
                return;
            }
            loop {
                let start = Instant::now();
                let delay = match rx.try_recv() {
                    Ok(Ok((img, ms))) => {
                        if this
                            .update_in(cx, |s, w, cx| {
                                if let Some(old) = s.current.replace(img) {
                                    let _ = w.drop_image(old);
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                        ms
                    }
                    Ok(Err(error)) => {
                        let _ = this.update(cx, |p, cx| p.failed(&error, cx));
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => 5,
                    Err(_) => break,
                };
                cx.background_executor()
                    .timer(Duration::from_millis(delay as u64).saturating_sub(start.elapsed()))
                    .await;
            }
        }));
    }

    fn failed(&mut self, error: &str, cx: &mut Context<Self>) {
        self.title = format!("{}: {error}", tr("预览失败", "Preview failed"));
        cx.notify();
    }
}

type PreviewFrame = Result<(Arc<RenderImage>, u32), String>;

fn decode(file: &EncodedFile, tx: &mpsc::SyncSender<PreviewFrame>) -> anyhow::Result<()> {
    loop {
        let reader = BufReader::new(File::open(&file.path)?);
        let frames = match file.report.format {
            Output::Gif => GifDecoder::new(reader)?.into_frames(),
            Output::Webp => {
                let decoder = WebPDecoder::new(reader)?;
                if decoder.has_animation() {
                    decoder.into_frames()
                } else {
                    let image = image::DynamicImage::from_decoder(decoder)?.into_rgba8();
                    image::Frames::new(Box::new(std::iter::once(Ok(image::Frame::new(image)))))
                }
            }
            _ => anyhow::bail!("{}", tr("不支持此预览格式", "Unsupported preview format")),
        };
        let mut count = 0;
        for frame in frames {
            let mut frame = frame?;
            swap_rb(frame.buffer_mut());
            let (num, den) = frame.delay().numer_denom_ms();
            let image = Arc::new(RenderImage::new(vec![frame]));
            if tx.send(Ok((image, (num / den).max(10)))).is_err() {
                return Ok(());
            }
            count += 1;
        }
        anyhow::ensure!(
            count > 0,
            "{}",
            tr("动图没有可用帧", "Animation contains no frames")
        );
        if count == 1 {
            return Ok(());
        }
    }
}

impl Render for Preview {
    fn render(&mut self, w: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Handle::new(w).shape(&mut self.shape, false);
        let owner = self.owner;
        let dpi = w.scale_factor();
        let (width, height) = self.dimensions;
        window_frame(0x1b1c20, 0x50637c)
            .track_focus(&self.focus)
            .on_key_down(move |e, w, cx| {
                if e.keystroke.key == "escape" {
                    w.remove_window()
                } else if !e.is_held
                    && e.keystroke.modifiers.control
                    && e.keystroke.key == "s"
                    && let Some(main) = owner.downcast::<Recorder>()
                {
                    cx.defer(move |cx| {
                        let _ = main.update(cx, |s, w, cx| {
                            if s.hwnd.enabled() {
                                s.action(Command::SaveDefault, false, w, cx);
                            }
                        });
                    });
                }
            })
            .child(header(self.title.clone()))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .justify_center()
                    .items_center()
                    .when_some(self.current.clone(), |d, img_data| {
                        d.child(
                            img(img_data)
                                .size_full()
                                .max_w(px(width as f32 / dpi))
                                .max_h(px(height as f32 / dpi))
                                .object_fit(ObjectFit::Contain),
                        )
                    }),
            )
    }
}
