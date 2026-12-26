use super::Progress;
use crate::{
    audio::{BLOCK, Clip, Mixer, RATE},
    native::Com,
    tr,
};
use anyhow::{Context, Result, ensure};
use mp4::{Mp4Sample, Mp4Writer};
use std::{
    io::{Seek, Write},
    mem::ManuallyDrop,
    ptr,
};
use windows::Win32::{
    Media::MediaFoundation::*,
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
};

const FRAME: u64 = 1024;

struct Runtime;
impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

// Windows 自带的 AAC-LC 编码器每次输出一个不含 ADTS 头的 MP4 音频样本。
pub(super) struct Encoder<'a> {
    transform: IMFTransform,
    info: MFT_OUTPUT_STREAM_INFO,
    mixer: Mixer<'a>,
    input: u64,
    output: u64,
    _runtime: Runtime,
    _com: Com,
}

fn media_type(bitrate: Option<u32>) -> Result<IMFMediaType> {
    unsafe {
        let media = MFCreateMediaType()?;
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        media.SetGUID(
            &MF_MT_SUBTYPE,
            if bitrate.is_some() {
                &MFAudioFormat_AAC
            } else {
                &MFAudioFormat_PCM
            },
        )?;
        media.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        media.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        media.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        if let Some(bitrate) = bitrate {
            media.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bitrate / 8)?;
            media.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
        } else {
            media.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, BLOCK as u32)?;
            media.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE * BLOCK as u32)?;
        }
        Ok(media)
    }
}

impl<'a> Encoder<'a> {
    pub fn new(clips: &'a [Clip], bitrate: u32) -> Result<Self> {
        let com = Com::init()?;
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
            let runtime = Runtime;
            let transform: IMFTransform =
                CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER)?;
            transform.SetInputType(0, &media_type(None)?, 0)?;
            transform.SetOutputType(0, &media_type(Some(bitrate))?, 0)?;
            let info = transform.GetOutputStreamInfo(0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                transform,
                info,
                mixer: Mixer::new(clips),
                input: 0,
                output: 0,
                _runtime: runtime,
                _com: com,
            })
        }
    }

    fn feed(&mut self, count: u64) -> Result<()> {
        let mut pcm = [0u8; FRAME as usize * BLOCK];
        if count != 0 {
            self.mixer
                .read(self.input, &mut pcm[..count as usize * BLOCK])?;
        }
        let time = |n: u64| (n * 10_000_000 / u64::from(RATE)) as i64;
        unsafe {
            let buffer = MFCreateMemoryBuffer(pcm.len() as u32)?;
            let mut data = ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            ptr::copy_nonoverlapping(pcm.as_ptr(), data, pcm.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(pcm.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time(self.input))?;
            sample.SetSampleDuration(time(self.input + FRAME) - time(self.input))?;
            self.transform.ProcessInput(0, &sample, 0)?;
        }
        self.input += FRAME;
        Ok(())
    }

    fn receive(&self) -> Result<Option<IMFSample>> {
        unsafe {
            let mut out = MFT_OUTPUT_DATA_BUFFER::default();
            if self.info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateAlignedMemoryBuffer(
                    self.info.cbSize.max(4096),
                    self.info.cbAlignment.saturating_sub(1),
                )?)?;
                out.pSample = ManuallyDrop::new(Some(sample));
            }
            let result = self
                .transform
                .ProcessOutput(0, std::slice::from_mut(&mut out), &mut 0);
            // 包括需要更多输入的路径，手动接回 COM 对象所有权。
            let sample = ManuallyDrop::into_inner(out.pSample);
            drop(ManuallyDrop::into_inner(out.pEvents));
            match result {
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
                Err(e) => Err(e.into()),
                Ok(()) => Ok(Some(sample.context("AAC: missing output sample")?)),
            }
        }
    }

    fn drain<W: Write + Seek>(&mut self, writer: &mut Mp4Writer<W>, limit: u64) -> Result<()> {
        while let Some(sample) = self.receive()? {
            if self.output >= limit || unsafe { sample.GetSampleTime().unwrap_or_default() } < 0 {
                continue;
            }
            let bytes = unsafe {
                let buffer = sample.ConvertToContiguousBuffer()?;
                let mut data = ptr::null_mut();
                let mut len = 0;
                buffer.Lock(&mut data, None, Some(&mut len))?;
                let bytes = std::slice::from_raw_parts(data, len as usize).to_vec();
                buffer.Unlock()?;
                bytes
            };
            let duration = FRAME.min(limit - self.output);
            writer.write_sample(
                2,
                &Mp4Sample {
                    start_time: self.output,
                    duration: duration as u32,
                    rendering_offset: 0,
                    is_sync: true,
                    bytes: bytes.into(),
                },
            )?;
            self.output += duration;
        }
        Ok(())
    }

    pub fn write_until<W: Write + Seek>(
        &mut self,
        writer: &mut Mp4Writer<W>,
        end: u64,
        progress: &Progress,
    ) -> Result<()> {
        while self.input + FRAME <= end {
            progress.check()?;
            self.feed(FRAME)?;
            self.drain(writer, self.input)?;
        }
        Ok(())
    }

    pub fn finish<W: Write + Seek>(
        &mut self,
        writer: &mut Mp4Writer<W>,
        end: u64,
        progress: &Progress,
    ) -> Result<()> {
        progress.check()?;
        if self.input < end {
            self.feed(end - self.input)?;
            self.drain(writer, end)?;
        }
        // 给有编码延迟的设备补一帧静音，写入时仍以视频结束位置为界。
        if self.output < end {
            self.feed(0)?;
            self.drain(writer, end)?;
        }
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        }
        self.drain(writer, end)?;
        ensure!(
            self.output == end,
            "{}",
            tr("AAC 音轨不完整", "Incomplete AAC audio track")
        );
        Ok(())
    }
}
