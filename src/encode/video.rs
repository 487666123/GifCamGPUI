use super::Progress;
use crate::{
    frames::{Shot, dimensions},
    tr,
};
use anyhow::{Context, Result, ensure};
use mp4::{AvcConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig};
use openh264::{
    OpenH264API, Timestamp,
    encoder::{BitRate, EncodedBitStream, Encoder, EncoderConfig, FrameRate, IntraFramePeriod},
    formats::{BgraSliceU8, YUVBuffer},
};
use oxideav_avi::muxer::{self, AviKind, RiffSegmentLimit};
use oxideav_core::{CodecId, CodecParameters, Packet, PixelFormat, Rational, StreamInfo, TimeBase};
use std::{
    fs::File,
    io::{BufWriter, Write},
    ops::Range,
    sync::atomic::Ordering::Relaxed,
};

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
        let end = ((elapsed * u64::from(fps) + 500) / 1000).max(1);
        if written < end {
            emit(shot, written..end)?;
            written = end;
        }
        progress.done.fetch_add(1, Relaxed);
    }
    Ok(written)
}

pub(super) fn avi(file: &File, film: &[Shot], fps: u32, progress: &Progress) -> Result<()> {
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
    let mut muxer = muxer::open_with_kind(
        Box::new(file.try_clone()?),
        &[stream],
        AviKind::OpenDml(RiffSegmentLimit::OneGiB),
    )?;
    muxer.write_header()?;
    // 行对齐和大文件分段由 AVI 封装库处理。
    let mut packet = Packet::new(0, time_base, vec![0; (w * h * 3) as usize])
        .with_duration(1)
        .with_keyframe(true);
    timeline(film, fps, progress, |shot, frames| {
        let img = shot.canvas((w, h))?;
        for (dst, src) in packet
            .data
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(img.as_chunks::<4>().0)
        {
            dst.copy_from_slice(&src[..3]);
        }
        for i in frames {
            progress.check()?;
            packet.pts = Some(i as i64);
            packet.dts = packet.pts;
            muxer.write_packet(&packet)?;
        }
        Ok(())
    })?;
    muxer.write_trailer()?;
    Ok(())
}

pub(super) fn mp4(file: &File, film: &[Shot], fps: u32, progress: &Progress) -> Result<()> {
    let (w, h) = dimensions(film);
    ensure!(
        w.max(h) <= 3840 && w.min(h) <= 2160,
        "{}",
        tr(
            "MP4 长边不能超过 3840 像素，短边不能超过 2160 像素。",
            "MP4 supports up to 3840 × 2160 or 2160 × 3840 pixels."
        )
    );
    // H.264 的 4:2:0 输入要求偶数宽高，极小画面补足一个宏块。
    let (w, h) = (w.max(16).next_multiple_of(2), h.max(16).next_multiple_of(2));
    let config = EncoderConfig::new()
        .max_frame_rate(FrameRate::from_hz(fps.min(60) as f32))
        .bitrate(BitRate::from_bps(
            (w * h * fps / 6).clamp(256_000, 80_000_000),
        ))
        .skip_frames(false)
        .intra_frame_period(IntraFramePeriod::from_num_frames(2 * fps));
    let mut encoder = Encoder::with_api_config(OpenH264API::from_source(), config)?;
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
            timescale: fps,
        },
    )?;
    let size = (w as usize, h as usize);
    let mut yuv = YUVBuffer::new(size.0, size.1);
    timeline(film, fps, progress, |shot, frames| {
        let img = shot.canvas((w, h))?;
        yuv.read_bgra8(BgraSliceU8::new(img.as_raw(), size));
        for i in frames {
            progress.check()?;
            let time = Timestamp::from_millis(i * 1000 / u64::from(fps));
            let stream = encoder.encode_at(&yuv, time)?;
            let (mut avc, sample) = avc_sample(&stream, i)?;
            if i == 0 {
                ensure!(
                    avc.seq_param_set.len() >= 4 && !avc.pic_param_set.is_empty() && sample.is_sync,
                    "{}",
                    tr("缺少 H.264 首帧参数", "Missing initial H.264 parameters")
                );
                avc.width = w as u16;
                avc.height = h as u16;
                writer.add_track(&TrackConfig {
                    timescale: fps,
                    ..avc.into()
                })?;
            }
            writer.write_sample(1, &sample)?;
        }
        Ok(())
    })?;
    writer.write_end()?;
    writer.into_writer().flush()?;
    Ok(())
}

// OpenH264 输出 Annex B；MP4 的 avc1 轨道将参数集放到轨道头，帧内用大端长度代替起始码。
fn avc_sample(stream: &EncodedBitStream<'_>, index: u64) -> Result<(AvcConfig, Mp4Sample)> {
    let mut config = AvcConfig::default();
    let mut bytes = Vec::new();
    let mut is_sync = false;
    let invalid = tr("无效的 H.264 视频帧", "Invalid H.264 frame");
    for l in 0..stream.num_layers() {
        let layer = stream.layer(l).context(invalid)?;
        for n in 0..layer.nal_count() {
            let nal = layer.nal_unit(n).context(invalid)?;
            let data = nal
                .strip_prefix(&[0, 0, 0, 1])
                .or_else(|| nal.strip_prefix(&[0, 0, 1]))
                .context(invalid)?;
            let kind = data.first().context(invalid)? & 31;
            match kind {
                7 => config.seq_param_set = data.to_vec(),
                8 => config.pic_param_set = data.to_vec(),
                _ => {
                    is_sync |= kind == 5;
                    bytes.extend_from_slice(&(data.len() as u32).to_be_bytes());
                    bytes.extend_from_slice(data);
                }
            }
        }
    }
    ensure!(!bytes.is_empty(), "{invalid}");
    Ok((
        config,
        Mp4Sample {
            start_time: index,
            duration: 1,
            rendering_offset: 0,
            is_sync,
            bytes: bytes.into(),
        },
    ))
}
