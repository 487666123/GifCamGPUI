use super::{Customize, Dropdown, Field};
use crate::{icons::Icon, settings::ScaleFilter};
use gpui::{prelude::*, *};

impl Customize {
    fn export_row() -> Div {
        div().flex().w_full().items_end().gap(px(10.))
    }

    fn export_column() -> Div {
        div().min_w_0().flex().flex_col().gap(px(6.))
    }

    fn field(&self, i: Field, unit: &'static str, cx: &mut Context<Self>) -> Div {
        Self::export_column()
            .flex_1()
            .child(self.field_details(i).0)
            .child(div().flex().w_full().child(self.number(i, unit, cx)))
    }

    pub(super) fn gif_options(&self, cx: &mut Context<Self>) -> Div {
        let hint = match self.active {
            Some(Field::Colors) => self.label(
                "2 – 256 色。减少颜色通常能缩小文件，但渐变可能出现色带。",
                "2–256 colors. Fewer colors can reduce file size but may cause banding.",
            ),
            Some(Field::Scale) => self.label(
                "10% – 100%，先按所选算法缩小，再按最近邻放大比例导出。",
                "10–100%. The selected filter downsizes the GIF before nearest-neighbor upscaling.",
            ),
            Some(Field::Upscale) => self.label(
                "100% 不放大，最高 1000%。200% 将缩放后的宽高各放大一倍。",
                "100% keeps the scaled size. 200% doubles both dimensions. Maximum: 1000%.",
            ),
            Some(Field::Fps) => self.label(
                "0 表示不额外限帧。GIF 最多 100 FPS，超出时按时间轴抽帧。",
                "0 adds no limit. GIF samples at most 100 FPS to preserve timing.",
            ),
            _ if self.mode.fixed_colors().is_some() => self.label(
                "固定调色板使用 256 色，黑白使用 2 色。选择其他算法可调整颜色上限。",
                "Fixed palette uses 256 colors and monochrome uses 2. Other modes allow a custom limit.",
            ),
            _ if self.value(Field::Scale, cx) == Some(100) => self.label(
                "导出缩放为 100% 时跳过缩小。放大始终使用最近邻算法。",
                "At 100% scale, downscaling is skipped. Upscaling always uses nearest neighbor.",
            ),
            _ => match self.filter {
                ScaleFilter::Nearest => self.label(
                    "适合像素画，缩小文字和细线时可能出现锯齿。",
                    "Best for pixel art. Text and thin lines may look jagged.",
                ),
                ScaleFilter::Triangle => self.label(
                    "缩放较快，画面平滑，文字边缘略柔和。",
                    "Fast and smooth, with slightly softer text edges.",
                ),
                ScaleFilter::CatmullRom => self.label(
                    "文字和图标边缘较清晰，适合录制桌面操作。",
                    "Keeps text and icons sharp for desktop recordings.",
                ),
                ScaleFilter::Lanczos3 => self.label(
                    "保留更多细节，缩放较慢，高对比边缘可能出现光晕。",
                    "Preserves fine detail. Slower, with possible halos along high-contrast edges.",
                ),
            },
        };
        let wide = || Self::export_column().flex_grow(2.).flex_basis(px(10.));
        Self::page()
            .child(
                Self::export_row()
                    .child(
                        wide()
                            .child(Self::heading(
                                Icon::Palette,
                                self.label("调色算法", "Palette algorithm"),
                            ))
                            .child(self.dropdown(Dropdown::Palette, cx)),
                    )
                    .child(self.field(Field::Colors, self.label("色", ""), cx)),
            )
            .child(
                Self::export_row()
                    .child(self.field(Field::Scale, "%", cx))
                    .child(
                        wide()
                            .child(self.label("缩小算法", "Downscaling filter"))
                            .child(self.dropdown(Dropdown::Filter, cx)),
                    ),
            )
            .child(
                Self::export_row()
                    .child(self.field(Field::Upscale, "%", cx))
                    .child(self.field(Field::Fps, "FPS", cx)),
            )
            .child(Self::hint(hint))
    }

    pub(super) fn webp_options(&self, cx: &mut Context<Self>) -> Div {
        let hint = match self.active {
            Some(Field::WebpScale) => self.label(
                "10% – 100%，按比例缩小画面。100% 保留原始尺寸。",
                "10–100%. Reduce the dimensions or keep the original size at 100%.",
            ),
            Some(Field::WebpFps) => self.label(
                "0 表示沿用录制帧率。设置较低的上限可以减少帧数。",
                "0 uses the recording frame rate. A lower cap reduces the frame count.",
            ),
            Some(Field::WebpCompression) => self.label(
                "0 – 6。等级越高，编码通常越慢，文件可能更小。",
                "0–6. Higher levels usually take longer and may produce smaller files.",
            ),
            _ if self.lossless => self.label(
                "无损模式保留缩放后画面的颜色。质量值越高，编码器会花更多时间压缩。",
                "Lossless preserves colors after scaling. Higher quality increases compression effort.",
            ),
            _ => self.label(
                "图像质量 0 – 100。降低质量通常能缩小文件，但文字和细节可能变模糊。",
                "Quality: 0–100. Lower values usually reduce file size but can blur text and details.",
            ),
        };
        Self::page()
            .child(
                Self::export_column()
                    .child(Self::heading(
                        Icon::Palette,
                        self.label("压缩模式", "Compression mode"),
                    ))
                    .child(self.dropdown(Dropdown::WebpMode, cx)),
            )
            .child(
                Self::export_row()
                    .child(self.field(Field::WebpQuality, "", cx))
                    .child(self.field(Field::WebpCompression, "", cx)),
            )
            .child(
                Self::export_row()
                    .child(self.field(Field::WebpScale, "%", cx))
                    .child(self.field(Field::WebpFps, "FPS", cx)),
            )
            .child(Self::hint(hint))
    }

    pub(super) fn mp4_options(&self, cx: &mut Context<Self>) -> Div {
        let hint = match self.active {
            Some(Field::Mp4Bitrate) => self.label(
                "0 表示自动。可指定 1 – 80 Mbps，码率越高通常越清晰，文件也越大。实际码率随画面变化。",
                "0 is automatic. Choose 1–80 Mbps. A higher target usually improves detail and increases file size. Actual bitrate varies.",
            ),
            Some(Field::Mp4Scale) => self.label(
                "10% – 100%。导出后长边最多 3840 像素，短边最多 2160 像素。奇数宽高会补成偶数。",
                "10–100%. Up to 3840 × 2160 in either orientation. Odd dimensions are padded to even numbers.",
            ),
            Some(Field::Mp4Fps) => self.label(
                "0 表示沿用录制帧率。调低上限可减少视频帧数，声音随画面同步。",
                "0 uses the recording frame rate. Lower limits reduce the frame count and keep audio in sync.",
            ),
            Some(Field::Mp4KeySeconds) => self.label(
                "1 – 10 秒。间隔越短，拖动进度条时越容易快速定位，文件通常也越大。",
                "1–10 seconds. Shorter intervals can improve seeking and usually increase file size.",
            ),
            _ => self.label(
                "开启硬件加速后优先使用 NVIDIA NVENC。不可用或关闭时使用 CPU。可在「帧统计」中查看实际编码器。",
                "Hardware acceleration prefers NVIDIA NVENC. If unavailable or disabled, encoding uses the CPU. Profile shows the encoder used.",
            ),
        };
        let select = |label: &'static str, kind, cx: &mut Context<Self>| {
            Self::export_column()
                .flex_1()
                .child(label)
                .child(self.dropdown(kind, cx))
        };
        Self::page()
            .child(
                Self::export_row()
                    .child(select(
                        self.label("H.264 编码偏好", "H.264 preset"),
                        Dropdown::VideoPreset,
                        cx,
                    ))
                    .child(self.field(Field::Mp4Bitrate, "Mbps", cx)),
            )
            .child(
                Self::export_row()
                    .child(self.field(Field::Mp4Scale, "%", cx))
                    .child(self.field(Field::Mp4Fps, "FPS", cx)),
            )
            .child(
                Self::export_row()
                    .child(select(
                        self.label("AAC 音频", "AAC audio"),
                        Dropdown::Mp4Audio,
                        cx,
                    ))
                    .child(self.field(Field::Mp4KeySeconds, self.label("秒", "s"), cx)),
            )
            .child(
                div().flex().child(
                    Self::checkbox(
                        "mp4-hardware",
                        &self.hardware_focus,
                        self.hardware_acceleration,
                        self.label(
                            "硬件加速（NVIDIA NVENC）",
                            "Hardware acceleration (NVIDIA NVENC)",
                        ),
                    )
                    .px(px(6.))
                    .h(px(30.))
                    .rounded(px(6.))
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.hardware_focus.focus(w, cx);
                        s.hardware_acceleration = !s.hardware_acceleration;
                        cx.notify();
                    })),
                ),
            )
            .child(Self::hint(hint))
    }
}
