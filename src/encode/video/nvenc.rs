use super::{AvcFrame, VideoPreset};
use anyhow::{Result, ensure};
use mp4::{AvcConfig, Mp4Sample};
use rusty_nvenc::{
    Config, D3d11Device, D3d11Texture, Encoder, PixelFormat, Preset, RateControl, TextureFrame,
};
use std::{fmt, ops::Range};

// 只标记硬件路径中的错误，防止因封装或存储失败而重复编码。
#[derive(Debug)]
pub(super) struct Failed;

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NVIDIA NVENC")
    }
}

// 禁用 B 帧，按提交顺序回收纹理。保留两帧延迟，让上传与编码并行。
const TEXTURES: usize = 3;

pub(super) struct Nvenc {
    encoder: Encoder,
    textures: Vec<D3d11Texture>,
    slot: usize,
    pending: usize,
    next_pts: u64,
}

impl Nvenc {
    pub(super) fn new(
        (w, h): (u32, u32),
        fps: u32,
        bitrate: u32,
        preset: VideoPreset,
    ) -> Result<Self> {
        // 双显卡笔记本的默认显示设备可能是核显，显式使用 NVIDIA 的 D3D11 设备。
        let device = D3d11Device::create()?;
        let mut cfg = Config::h264(w, h);
        cfg.pixel_format = PixelFormat::Bgra8;
        cfg.frame_rate = (fps, 1);
        cfg.preset = match preset {
            VideoPreset::Fast => Preset::P2,
            VideoPreset::Balanced => Preset::P4,
            VideoPreset::Quality => Preset::P5,
        };
        cfg.rate_control = RateControl::vbr(bitrate, bitrate * 2);
        // 关键帧由实际时间轴指定，静止画面只提交一次也能保持定位间隔。
        cfg.gop_length = Some(Config::INFINITE_GOP);
        cfg.b_frames = Some(0);
        cfg.output_delay = Some((TEXTURES - 1) as u32);
        let encoder = Encoder::with_d3d11(&cfg, &device)?;
        let textures = (0..TEXTURES)
            .map(|_| device.create_texture(cfg.pixel_format, w, h))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            encoder,
            textures,
            slot: 0,
            pending: 0,
            next_pts: 0,
        })
    }

    pub(super) fn submit(&mut self, pixels: &[u8], frames: Range<u64>, key: bool) -> Result<()> {
        ensure!(self.pending < TEXTURES, "NVENC: texture queue full");
        let texture = &self.textures[self.slot];
        texture.write(pixels, texture.width() as usize * 4)?;
        let mut frame = TextureFrame::new(texture, frames.start);
        frame.duration = frames.end - frames.start;
        frame.force_keyframe = key;
        self.encoder.send_texture(&frame)?;
        self.slot = (self.slot + 1) % TEXTURES;
        self.pending += 1;
        Ok(())
    }

    pub(super) fn receive(&mut self) -> Result<Option<(AvcConfig, Mp4Sample)>> {
        let sample = self
            .encoder
            .receive_packet_with(|packet| {
                let mut frame = AvcFrame::default();
                for nal in openh264::nal_units(packet.data) {
                    // 分割器按三字节起始码分割，四字节起始码的首个零会落在上一段末尾。
                    let end = nal.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
                    frame.push(&nal[..end])?;
                }
                frame.sample(packet.pts, packet.duration.try_into()?)
            })?
            .transpose()?;
        if let Some((_, packet)) = &sample {
            ensure!(
                self.pending > 0 && packet.start_time == self.next_pts && packet.duration > 0,
                "NVENC: invalid sample timing"
            );
            self.pending -= 1;
            self.next_pts += u64::from(packet.duration);
        }
        Ok(sample)
    }

    pub(super) fn finish(&mut self) -> Result<()> {
        self.encoder.finish()?;
        Ok(())
    }

    pub(super) fn check_end(&self, count: u64) -> Result<()> {
        ensure!(
            self.pending == 0 && self.next_pts == count,
            "NVENC: incomplete stream"
        );
        Ok(())
    }
}
