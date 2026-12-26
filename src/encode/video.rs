use super::{Output, Progress, Report, Stat, aac};
use crate::{
    audio::{BLOCK as AUDIO_BLOCK, Mixer, RATE},
    frames::{Film, FrameReader, Shot, dimensions},
    settings::{Settings, VideoPreset, scale_size},
    tr,
};
use anyhow::{Context, Result, ensure};
use mp4::{AvcConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig};
use openh264::{
    OpenH264API, Timestamp,
    encoder::{
        BitRate, Complexity, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode,
    },
    formats::{BgraSliceU8, YUVBuffer},
};
use oxideav_avi::muxer::{self, AviKind, RiffSegmentLimit};
use oxideav_core::{CodecId, CodecParameters, Packet, PixelFormat, Rational, StreamInfo, TimeBase};
use rayon::prelude::*;
use std::{
    fs::File,
    io::{BufWriter, Write},
    ops::Range,
    sync::atomic::Ordering::Relaxed,
};

#[cfg(target_arch = "x86_64")]
mod nvenc;

fn frame_end(elapsed: u64, fps: u32) -> u64 {
    ((elapsed * u64::from(fps) + 500) / 1000).max(1)
}

// 按累计时长取整，避免逐帧舍入造成时长漂移。相同画面只读取一次。
pub(super) fn timeline(
    film: &[Shot],
    fps: u32,
    progress: &Progress,
    mut emit: impl FnMut(&Shot, Range<u64>) -> Result<()>,
) -> Result<u64> {
    let (mut elapsed, mut written) = (0, 0);
    for shot in film {
        progress.check()?;
        elapsed += shot.ms;
        let end = frame_end(elapsed, fps);
        if written < end {
            emit(shot, written..end)?;
            written = end;
        }
        progress.done.fetch_add(1, Relaxed);
    }
    Ok(written)
}

fn audio_time(frame: u64, fps: u32) -> u64 {
    (frame * u64::from(RATE) + u64::from(fps) / 2) / u64::from(fps)
}

pub(super) fn avi(file: &File, film: &Film, fps: u32, progress: &Progress) -> Result<()> {
    let (w, h) = dimensions(film);
    let time_base = TimeBase::from_rate(fps);
    let mut params = CodecParameters::video(CodecId::new("rawvideo"));
    params.width = Some(w);
    params.height = Some(h);
    params.pixel_format = Some(PixelFormat::Bgr24);
    params.frame_rate = Some(Rational::new(fps.into(), 1));
    let stream = StreamInfo {
        index: 0,
        time_base,
        duration: None,
        start_time: Some(0),
        params,
    };
    let mut streams = vec![stream];
    let mut mixer = Mixer::new(&film.audio);
    let audio_base = TimeBase::from_rate(RATE);
    let mut audio = Packet::new(1, audio_base, Vec::new()).with_keyframe(true);
    if !film.audio.is_empty() {
        let mut params = CodecParameters::audio(CodecId::new("pcm_s16le"));
        params.channels = Some(2);
        params.sample_rate = Some(RATE);
        streams.push(StreamInfo {
            index: 1,
            time_base: audio_base,
            duration: None,
            start_time: Some(0),
            params,
        });
    }
    let mut muxer = muxer::open_with_kind(
        Box::new(file.try_clone()?),
        &streams,
        AviKind::OpenDml(RiffSegmentLimit::OneGiB),
    )?;
    muxer.write_header()?;
    // 行对齐和大文件分段由 AVI 封装库处理。
    let mut packet = Packet::new(0, time_base, vec![0; (w * h * 3) as usize])
        .with_duration(1)
        .with_keyframe(true);
    let mut repeat = Packet::new(0, time_base, Vec::new()).with_duration(1);
    let last = frame_end(film.duration_ms(), fps) - 1;
    let mut reader = FrameReader::default();
    timeline(film, fps, progress, |shot, frames| {
        let img = reader.canvas(shot, (w, h))?;
        // 大画面分块去掉透明通道，复用同一帧的数据包。
        const BLOCK: usize = 128 * 1024;
        packet
            .data
            .as_chunks_mut::<3>()
            .0
            .par_chunks_mut(BLOCK)
            .zip(img.as_chunks::<4>().0.par_chunks(BLOCK))
            .for_each(|(out, pixels)| {
                for (dst, src) in out.iter_mut().zip(pixels) {
                    dst.copy_from_slice(&src[..3]);
                }
            });
        // AVI 的零长度视频块表示延续上一画面。每秒至少保留一张完整帧方便定位。
        let start = frames.start;
        for i in frames {
            progress.check()?;
            let current = if i == last || (i - start).is_multiple_of(u64::from(fps)) {
                &mut packet
            } else {
                &mut repeat
            };
            current.pts = Some(i as i64);
            current.dts = current.pts;
            muxer.write_packet(current)?;
            if !film.audio.is_empty() {
                let start = audio_time(i, fps);
                let count = audio_time(i + 1, fps) - start;
                audio.data.resize(count as usize * AUDIO_BLOCK, 0);
                mixer.read(start, &mut audio.data)?;
                audio.pts = Some(start as i64);
                audio.dts = audio.pts;
                audio.duration = Some(count as i64);
                muxer.write_packet(&audio)?;
            }
        }
        Ok(())
    })?;
    muxer.write_trailer()?;
    Ok(())
}

pub(super) fn mp4(file: &File, film: &Film, cfg: &Settings, progress: &Progress) -> Result<Report> {
    let options = &cfg.mp4;
    let fps = cfg.capped_fps(options.fps);
    let (w, h) = options.size(dimensions(film));
    ensure!(
        crate::settings::Mp4Settings::valid_size((w, h)),
        "{}",
        tr(
            "MP4 长边不能超过 3840 像素，短边不能超过 2160 像素。请在「MP4 导出」中降低缩放比例。",
            "MP4 supports up to 3840 × 2160 or 2160 × 3840. Reduce the scale in MP4 export."
        )
    );
    let key_frames = options.key_seconds * fps;
    let (control, bitrate) = if options.bitrate_mbps == 0 {
        (
            RateControlMode::Quality,
            (w * h * fps / 6).clamp(256_000, 80_000_000),
        )
    } else {
        (RateControlMode::Bitrate, options.bitrate_mbps * 1_000_000)
    };
    #[cfg(target_arch = "x86_64")]
    if options.hardware_acceleration
        && let Ok(gpu) = nvenc::Nvenc::new((w, h), fps, bitrate, options.preset)
    {
        use std::io::Seek;
        let encoder = H264::Nvidia(Box::new(gpu));
        match write_mp4(file, film, cfg, progress, encoder) {
            // 只在显卡编码失败时重做。磁盘、音轨错误以及用户取消直接返回。
            Err(error) if error.is::<nvenc::Failed>() => {
                progress.check()?;
                file.set_len(0)?;
                (&*file).rewind()?;
                progress.done.store(0, Relaxed);
            }
            result => return result,
        }
    }
    let mut config = EncoderConfig::new()
        .max_frame_rate(FrameRate::from_hz(fps.min(60) as f32))
        .complexity(match options.preset {
            VideoPreset::Fast => Complexity::Low,
            VideoPreset::Balanced => Complexity::Medium,
            VideoPreset::Quality => Complexity::High,
        })
        .rate_control_mode(control)
        .bitrate(BitRate::from_bps(bitrate))
        .skip_frames(false)
        .intra_frame_period(IntraFramePeriod::from_num_frames(key_frames));
    // 默认单切片会把 OpenH264 限制到单线程。小画面保留单切片，避免线程调度开销。
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
    if threads > 1 && w.min(h) >= 128 && w * h >= 640 * 360 {
        config = config
            .num_threads(threads as u16)
            .max_slice_len((w * h / 16).max(32 * 1024));
    }
    let encoder = H264::Software {
        encoder: Box::new(Encoder::with_api_config(
            OpenH264API::from_source(),
            config,
        )?),
        yuv: YUVBuffer::new(w as usize, h as usize),
    };
    write_mp4(file, film, cfg, progress, encoder)
}

enum H264 {
    Software {
        encoder: Box<Encoder>,
        yuv: YUVBuffer,
    },
    #[cfg(target_arch = "x86_64")]
    Nvidia(Box<nvenc::Nvenc>),
}

fn write_mp4(
    file: &File,
    film: &Film,
    cfg: &Settings,
    progress: &Progress,
    mut codec: H264,
) -> Result<Report> {
    let options = &cfg.mp4;
    let fps = cfg.capped_fps(options.fps);
    let (w, h) = options.size(dimensions(film));
    let audio_bps = options.audio_kbps * 1000;
    let with_audio = audio_bps > 0 && !film.audio.is_empty();
    let mut writer = Mp4Writer::write_start(
        BufWriter::new(file),
        &Mp4Config {
            major_brand: "isom".parse()?,
            minor_version: 512,
            compatible_brands: vec![
                "isom".parse()?,
                "iso2".parse()?,
                "avc1".parse()?,
                "mp41".parse()?,
            ],
            // 容器时基同时整除视频帧率和音频采样率，避免逐包舍入造成漂移。
            timescale: if with_audio { fps * RATE } else { fps },
        },
    )?;
    let size = (w as usize, h as usize);
    let mut padding = Vec::new();
    let mut padded_size = None;
    let key_interval = u64::from(options.key_seconds * fps);
    let mut stats = Vec::with_capacity(film.len());
    let mut audio = if !with_audio {
        None
    } else {
        Some(aac::Encoder::new(&film.audio, audio_bps).context(tr(
            "无法初始化 AAC 音频编码器",
            "Cannot initialize AAC encoder",
        ))?)
    };
    // 显卡可能延后返回帧，音轨、统计和封装都跟随实际输出样本的时间戳。
    let mut write = |(mut avc, sample): (AvcConfig, Mp4Sample)| -> Result<()> {
        progress.check()?;
        let i = sample.start_time;
        let end = i + u64::from(sample.duration);
        if i == 0 {
            avc.width = w as u16;
            avc.height = h as u16;
            writer.add_track(&TrackConfig {
                timescale: fps,
                ..avc.into()
            })?;
            if audio.is_some() {
                writer.add_track(&TrackConfig {
                    timescale: RATE,
                    ..mp4::AacConfig {
                        bitrate: audio_bps,
                        ..Default::default()
                    }
                    .into()
                })?;
            }
        }
        writer.write_sample(1, &sample)?;
        stats.push(Stat {
            bytes: sample.bytes.len() as u64,
            ms: (end * 1000 / u64::from(fps)) - (i * 1000 / u64::from(fps)),
            ..Default::default()
        });
        if let Some(audio) = &mut audio {
            audio.write_until(&mut writer, audio_time(end, fps), progress)?;
        }
        Ok(())
    };
    let mut reader = FrameReader::default();
    let count = timeline(film, fps, progress, |shot, frames| {
        let img = reader.pixels(shot)?;
        let scaled;
        let img = if options.scale == 100 {
            img
        } else {
            let (sw, sh) = scale_size(img.dimensions(), options.scale);
            scaled = image::imageops::resize(img, sw, sh, image::imageops::FilterType::Triangle);
            &scaled
        };
        let pixels = if img.dimensions() == (w, h) {
            img.as_raw()
        } else {
            // 奇数宽高只需补黑边。复用已补齐的画布，源尺寸变化时才清空余下区域。
            if padded_size != Some(img.dimensions()) {
                if padding.is_empty() {
                    padding.resize(size.0 * size.1 * 4, 0);
                } else {
                    padding.fill(0);
                }
                padded_size = Some(img.dimensions());
            }
            if img.width() == w {
                let len = img.width() as usize * img.height() as usize * 4;
                padding[..len].copy_from_slice(&img.as_raw()[..len]);
            } else {
                let row_bytes = img.width() as usize * 4;
                for (dst, src) in padding
                    .chunks_exact_mut(size.0 * 4)
                    .zip(img.as_raw().chunks_exact(row_bytes))
                {
                    dst[..row_bytes].copy_from_slice(src);
                }
            }
            &padding
        };
        // 同一画面使用 MP4 样本时长表示，在指定的关键帧间隔处分段。
        let mut i = frames.start;
        while i < frames.end {
            progress.check()?;
            let key = i.is_multiple_of(key_interval);
            let end = frames.end.min(i + key_interval - i % key_interval);
            match &mut codec {
                H264::Software { encoder, yuv } => {
                    if i == frames.start {
                        yuv.read_bgra8(BgraSliceU8::new(pixels, size));
                    }
                    if i != 0 && key {
                        encoder.force_intra_frame();
                    }
                    let time = Timestamp::from_millis(i * 1000 / u64::from(fps));
                    let stream = encoder.encode_at(yuv, time)?;
                    let mut frame = AvcFrame::default();
                    let invalid = tr("无效的 H.264 视频帧", "Invalid H.264 frame");
                    for l in 0..stream.num_layers() {
                        let layer = stream.layer(l).context(invalid)?;
                        for n in 0..layer.nal_count() {
                            frame.push(layer.nal_unit(n).context(invalid)?)?;
                        }
                    }
                    write(frame.sample(i, (end - i) as u32)?)?;
                }
                #[cfg(target_arch = "x86_64")]
                H264::Nvidia(gpu) => {
                    gpu.submit(pixels, i..end, key).context(nvenc::Failed)?;
                    if let Some(sample) = gpu.receive().context(nvenc::Failed)? {
                        write(sample)?;
                    }
                }
            }
            i = end;
        }
        Ok(())
    })?;
    let encoder = match &mut codec {
        H264::Software { .. } => "CPU · OpenH264",
        #[cfg(target_arch = "x86_64")]
        H264::Nvidia(gpu) => {
            progress.check()?;
            gpu.finish().context(nvenc::Failed)?;
            while let Some(sample) = gpu.receive().context(nvenc::Failed)? {
                write(sample)?;
            }
            gpu.check_end(count).context(nvenc::Failed)?;
            "GPU · NVIDIA NVENC"
        }
    };
    if let Some(audio) = &mut audio {
        audio.finish(&mut writer, audio_time(count, fps), progress)?;
    }
    writer.write_end()?;
    writer.into_writer().flush()?;
    Ok(Report {
        format: Output::Mp4,
        encoder: Some(encoder),
        stats,
        ..Default::default()
    })
}

// 两种编码器都输出 Annex B。avc1 轨道的参数集放在轨道头，帧内用大端长度代替起始码。
#[derive(Default)]
struct AvcFrame {
    config: AvcConfig,
    bytes: Vec<u8>,
    is_sync: bool,
}

impl AvcFrame {
    fn push(&mut self, nal: &[u8]) -> Result<()> {
        let invalid = tr("无效的 H.264 视频帧", "Invalid H.264 frame");
        let data = nal
            .strip_prefix(&[0, 0, 0, 1])
            .or_else(|| nal.strip_prefix(&[0, 0, 1]))
            .context(invalid)?;
        let kind = data.first().context(invalid)? & 31;
        match kind {
            7 => self.config.seq_param_set = data.to_vec(),
            8 => self.config.pic_param_set = data.to_vec(),
            _ => {
                self.is_sync |= kind == 5;
                self.bytes
                    .extend_from_slice(&(data.len() as u32).to_be_bytes());
                self.bytes.extend_from_slice(data);
            }
        }
        Ok(())
    }
    fn sample(self, index: u64, duration: u32) -> Result<(AvcConfig, Mp4Sample)> {
        let Self {
            config,
            bytes,
            is_sync,
        } = self;
        ensure!(
            !bytes.is_empty(),
            "{}",
            tr("无效的 H.264 视频帧", "Invalid H.264 frame")
        );
        if index == 0 {
            ensure!(
                config.seq_param_set.len() >= 4 && !config.pic_param_set.is_empty() && is_sync,
                "{}",
                tr("缺少 H.264 首帧参数", "Missing initial H.264 parameters")
            );
        }
        Ok((
            config,
            Mp4Sample {
                start_time: index,
                duration,
                rendering_offset: 0,
                is_sync,
                bytes: bytes.into(),
            },
        ))
    }
}
