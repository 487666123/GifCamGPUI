use super::{dialog, format_size, header, window_frame};
use crate::{
    Recorder,
    encode::{EncodedFile, Output},
    frames::swap_rb,
    icons::Icon,
    native::{Handle, Layout, VideoPlayer, WindowShape},
    recorder::{Command, OutputTask},
    tr,
};
use gpui::{prelude::*, *};
use image::{
    AnimationDecoder,
    codecs::{gif::GifDecoder, webp::WebPDecoder},
};
use std::{
    cell::Cell,
    fs::File,
    io::BufReader,
    rc::Rc,
    sync::{Arc, mpsc},
    time::Instant,
};

pub struct Preview {
    owner: WindowHandle<Recorder>,
    shape: Option<WindowShape>,
    focus: FocusHandle,
    title: String,
    current: Option<Arc<RenderImage>>,
    video: Option<VideoPlayer>,
    animation: Option<AnimationStream>,
    timeline: Timeline,
    track: Rc<Cell<Bounds<Pixels>>>,
    playback: Option<Task<()>>,
    dimensions: (u32, u32),
    size: Size<Pixels>,
}

#[derive(Default)]
struct Timeline {
    duration: u64,
    position: u64,
    paused: bool,
    dragging: bool,
    clock: Option<(Instant, u64)>,
}

struct AnimationStream {
    frames: mpsc::Receiver<PreviewFrame>,
    seek: mpsc::Sender<(u64, u64)>,
    generation: u64,
    next_ms: u64,
}

fn preview_size((width, height): (u32, u32), w: &Window, cx: &App) -> Size<Pixels> {
    // 图片尺寸是物理像素，窗口客户区使用逻辑像素，预留标题栏、播放条和边框。
    let available = w
        .display(cx)
        .map(|d| d.visible_bounds().size)
        .unwrap_or_else(|| size(px(962.), px(660.)));
    let chrome = 40. + VideoPlayer::CONTROLS_HEIGHT;
    let scale = ((f32::from(available.width) - 2.).max(1.) / width as f32)
        .min((f32::from(available.height) - chrome).max(1.) / height as f32)
        .min(1. / w.scale_factor());
    size(
        px((width as f32 * scale).ceil().max(310.) + 2.),
        px((height as f32 * scale).ceil().max(100.) + chrome),
    )
}

pub fn preview(
    dimensions: (u32, u32),
    owner: WindowHandle<Recorder>,
    parent: &Window,
    cx: &mut App,
) -> Task<anyhow::Result<WindowHandle<Preview>>> {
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
            cx.observe_window_activation(w, |s, w, cx| {
                if !w.is_window_active() {
                    s.finish_drag(cx);
                }
            })
            .detach();
            Preview {
                owner,
                shape: None,
                focus,
                title: String::new(),
                current: None,
                video: None,
                animation: None,
                timeline: Timeline::default(),
                track: Default::default(),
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
        if let Some(video) = &self.video {
            video.fit(Handle::new(w));
        }
    }

    pub fn pause(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        // 丢弃旧任务会断开解码队列，避免旧帧覆盖刷新后的画面。
        self.playback = None;
        self.video = None;
        self.animation = None;
        self.timeline = Timeline::default();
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
            let duration = file.report.stats.iter().map(|s| s.ms).sum::<u64>();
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
            if file.report.format == Output::Mp4 {
                let opened = this.update_in(cx, |p, w, cx| {
                    match VideoPlayer::new(Handle::new(w), file, dimensions) {
                        Ok((video, errors)) => {
                            p.video = Some(video);
                            p.timeline.duration = duration;
                            cx.notify();
                            Some(errors)
                        }
                        Err(err) => {
                            p.failed(&err.to_string(), cx);
                            None
                        }
                    }
                });
                if let Ok(Some(errors)) = opened
                    && let Ok(error) = errors.await
                {
                    let _ = this.update(cx, |p, cx| p.failed(&error, cx));
                }
                return;
            }
            // 直接解码待保存的动图，限制队列以免把长录屏全部展开到内存。
            let (tx, rx) = mpsc::sync_channel(2);
            let (seek, requests) = mpsc::channel();
            let animated = file.report.stats.len() > 1;
            let worker = std::thread::Builder::new()
                .name("preview".into())
                .spawn(move || {
                    if let Err(err) = decode(&file, &tx, requests) {
                        let _ = tx.send(Err(format!("{err:#}")));
                    }
                });
            if let Err(err) = worker {
                let _ = this.update(cx, |p, cx| p.failed(&err.to_string(), cx));
                return;
            }
            let _ = this.update(cx, |p, cx| {
                p.timeline.duration = if animated { duration } else { 0 };
                p.animation = Some(AnimationStream {
                    frames: rx,
                    seek,
                    generation: 0,
                    next_ms: 0,
                });
                cx.notify();
            });
        }));
    }

    fn failed(&mut self, error: &str, cx: &mut Context<Self>) {
        self.timeline = Timeline::default();
        self.animation = None;
        self.video = None;
        self.title = format!("{}: {error}", tr("预览失败", "Preview failed"));
        cx.notify();
    }

    fn advance(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let t = &mut self.timeline;
        let playing = !t.paused && !t.dragging && t.duration > 0;
        if playing {
            w.request_animation_frame();
        }
        if let Some(video) = &self.video {
            // 以播放器的音视频时钟为准，避免进度条与实际播放时间漂移。
            if playing && let Some(ms) = video.position() {
                t.position = ms.min(t.duration);
            }
            return;
        }
        let Some(stream) = &mut self.animation else {
            return;
        };
        if playing && stream.next_ms != 0 {
            let (start, base) = *t.clock.get_or_insert_with(|| (Instant::now(), t.position));
            t.position = base + start.elapsed().as_millis() as u64;
        }
        // 每次最多消费预取队列中的几帧。拖动后丢弃定位之前的解码结果。
        for _ in 0..3 {
            if stream.next_ms != 0 && t.position < stream.next_ms {
                break;
            }
            match stream.frames.try_recv() {
                Ok(Ok((generation, image, end))) if generation == stream.generation => {
                    if stream.next_ms >= t.duration && t.duration != 0 {
                        t.position %= t.duration;
                        t.clock = None;
                    }
                    stream.next_ms = end;
                    if let Some(old) = self.current.replace(image) {
                        let _ = w.drop_image(old);
                    }
                    if t.duration == 0 {
                        self.animation = None;
                        return;
                    }
                }
                Ok(Ok(_)) => continue,
                Ok(Err(error)) => {
                    self.failed(&error, cx);
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(_) => {
                    self.animation = None;
                    self.timeline = Timeline::default();
                    return;
                }
            }
        }
        if !playing && stream.next_ms == 0 {
            w.request_animation_frame();
        }
        if playing && stream.next_ms > 0 && t.position >= stream.next_ms {
            // 解码跟不上时停在当前帧末尾，避免积累延迟后连续跳过多轮。
            t.position = stream.next_ms;
            t.clock = None;
        }
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.timeline.duration == 0 || self.timeline.dragging {
            return;
        }
        if self.video.as_ref().is_some_and(|v| v.position().is_none()) {
            return;
        }
        if let Some(video) = &self.video
            && let Err(err) = video.set_playing(self.timeline.paused)
        {
            self.failed(&err.to_string(), cx);
            return;
        }
        self.timeline.paused = !self.timeline.paused;
        self.timeline.clock = None;
        cx.notify();
    }

    fn scrub(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let bounds = self.track.get();
        let t = &mut self.timeline;
        if t.duration == 0 || bounds.size.width <= px(0.) {
            return;
        }
        let ratio = ((x - bounds.left()) / bounds.size.width).clamp(0., 1.);
        let ms = ((ratio as f64 * t.duration as f64).round() as u64).min(t.duration - 1);
        if t.dragging && ms == t.position {
            return;
        }
        if let Some(video) = &self.video {
            if !t.dragging && video.position().is_none() {
                return;
            }
            let pause = if !t.dragging && !t.paused {
                video.set_playing(false)
            } else {
                Ok(())
            };
            if let Err(err) = pause.and_then(|_| video.seek(ms)) {
                self.failed(&err.to_string(), cx);
                return;
            }
        } else if let Some(stream) = &mut self.animation {
            stream.generation += 1;
            stream.next_ms = 0;
            let _ = stream.seek.send((stream.generation, ms));
        }
        t.dragging = true;
        t.position = ms;
        t.clock = None;
        cx.notify();
    }

    fn finish_drag(&mut self, cx: &mut Context<Self>) {
        if !self.timeline.dragging {
            return;
        }
        self.timeline.dragging = false;
        if !self.timeline.paused
            && let Some(video) = &self.video
            && let Err(err) = video.set_playing(true)
        {
            self.failed(&err.to_string(), cx);
        }
        cx.notify();
    }

    fn controls(&self, cx: &mut Context<Self>) -> Div {
        let t = &self.timeline;
        let fraction = (t.position as f32 / t.duration.max(1) as f32).min(1.);
        let track = self.track.clone();
        let time = |ms: u64| format!("{:02}:{:02}.{}", ms / 60000, ms / 1000 % 60, ms / 100 % 10);
        let icon = if t.paused { Icon::Play } else { Icon::Pause };
        div()
            .flex_none()
            .h(px(VideoPlayer::CONTROLS_HEIGHT))
            .w_full()
            .bg(rgb(0xf5f7fa))
            .flex()
            .items_center()
            .px(px(10.))
            .gap(px(12.))
            .when(t.duration > 0, |d| {
                d.child(
                    div()
                        .id("play-pause")
                        .size(px(30.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(0xe1ebf7)))
                        .child(icon.draw(18., 0x213752))
                        .on_click(cx.listener(|s, _, _, cx| s.toggle(cx))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(px(30.))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .on_children_prepainted(move |bounds, _, _| {
                            if let Some(b) = bounds.first() {
                                track.set(*b);
                            }
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, e: &MouseDownEvent, _, cx| s.scrub(e.position.x, cx)),
                        )
                        .child(
                            div()
                                .relative()
                                .w_full()
                                .h(px(4.))
                                .rounded(px(2.))
                                .bg(rgb(0xcbd6e5))
                                .child(
                                    div()
                                        .w(relative(fraction))
                                        .h_full()
                                        .rounded(px(2.))
                                        .bg(rgb(0x2776dc)),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .top(px(-4.))
                                        .left(relative(fraction))
                                        .ml(px(-6.))
                                        .size(px(12.))
                                        .rounded(px(6.))
                                        .bg(rgb(0x2776dc)),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .font_family("Consolas")
                        .text_size(px(12.))
                        .text_color(rgb(0x354762))
                        .child(format!("{} / {}", time(t.position), time(t.duration))),
                )
            })
    }
}

type PreviewFrame = Result<(u64, Arc<RenderImage>, u64), String>;

fn decode(
    file: &EncodedFile,
    tx: &mpsc::SyncSender<PreviewFrame>,
    requests: mpsc::Receiver<(u64, u64)>,
) -> anyhow::Result<()> {
    let (mut generation, mut target) = (0, 0);
    'replay: loop {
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
        let mut end = 0;
        for frame in frames {
            // 动图帧可能依赖前帧。向前跳转继续合成，向后跳转从头解码，始终只保留最近请求。
            // 跳过目标之前的帧时不会发送图像，需主动检查预览是否已关闭或刷新。
            let mut latest = None;
            loop {
                match requests.try_recv() {
                    Ok(request) => latest = Some(request),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                }
            }
            if let Some(request) = latest {
                (generation, target) = request;
                if target < end {
                    continue 'replay;
                }
            }
            let mut frame = frame?;
            let Some(stat) = file.report.stats.get(count) else {
                anyhow::bail!("{}", tr("动图帧数异常", "Unexpected animation frame count"));
            };
            end += stat.ms;
            count += 1;
            if end <= target && file.report.stats.len() > 1 {
                continue;
            }
            target = 0;
            swap_rb(frame.buffer_mut());
            let image = Arc::new(RenderImage::new(vec![frame]));
            if tx.send(Ok((generation, image, end))).is_err() {
                return Ok(());
            }
        }
        anyhow::ensure!(
            count == file.report.stats.len() && count > 0,
            "{}",
            tr("动图帧数异常", "Unexpected animation frame count")
        );
        if count == 1 {
            return Ok(());
        }
    }
}

impl Render for Preview {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Handle::new(w).shape(&mut self.shape, Layout::Panel);
        self.advance(w, cx);
        let owner = self.owner;
        let dpi = w.scale_factor();
        let (width, height) = self.dimensions;
        let release = |s: &mut Self, e: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>| {
            if s.timeline.dragging {
                s.scrub(e.position.x, cx);
                s.finish_drag(cx);
            }
        };
        window_frame(0x1b1c20, 0x50637c)
            .track_focus(&self.focus)
            .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, _, cx| {
                if s.timeline.dragging {
                    if e.dragging() {
                        s.scrub(e.position.x, cx);
                    } else {
                        s.finish_drag(cx);
                    }
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(release))
            .on_mouse_up_out(MouseButton::Left, cx.listener(release))
            .on_key_down(cx.listener(move |s, e: &KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" {
                    w.remove_window()
                } else if e.keystroke.key == "space"
                    && !e.keystroke.modifiers.modified()
                    && !e.is_held
                {
                    s.toggle(cx);
                } else if !e.is_held
                    && let Some(key) = crate::shortcuts::from_stroke(&e.keystroke)
                    && owner.read(cx).is_ok_and(|s| {
                        let save = s.effective_shortcuts().save;
                        !save.global && save.key == key
                    })
                {
                    cx.defer(move |cx| {
                        let _ = owner.update(cx, |s, w, cx| {
                            if s.hwnd.enabled() {
                                s.action(Command::SaveDefault, false, w, cx);
                            }
                        });
                    });
                }
            }))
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
            .child(self.controls(cx))
    }
}
