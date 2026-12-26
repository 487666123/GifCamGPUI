use crate::{native::Com, settings::AudioSource, tr};
use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::{ErrorKind, Seek, SeekFrom, Write},
    os::windows::fs::FileExt,
    sync::{
        Arc,
        atomic::{AtomicU16, AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::{
    Media::Audio::*,
    System::{
        Com::*,
        Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
    },
};

pub const RATE: u32 = 48_000;
pub const BLOCK: usize = 4; // 每个采样时刻包含左右声道各一个 16 位样本。

// 每次刷新取走本周期内收到的最高电平；回环端点停止发包时自然回落。
#[derive(Default, Clone)]
pub struct Level(Arc<AtomicU16>);

impl Level {
    fn observe(&self, pcm: &[u8]) {
        let peak = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&s| i16::from_le_bytes(s).unsigned_abs())
            .max()
            .unwrap_or(0);
        self.0.fetch_max(peak, Relaxed);
    }

    pub fn take(&self) -> f32 {
        let peak = f32::from(self.0.swap(0, Relaxed)) / 32768.;
        // 将 -60 到 0 dBFS 映射到整个指示条，不改变采集的声音。
        (1. + peak.log10() / 3.).clamp(0., 1.)
    }
}

// 每段音频使用独占临时文件，最后一个句柄关闭时由 Windows 删除。
#[derive(Clone)]
pub struct Clip {
    file: Arc<File>,
    start: u64,
    end: u64,
    skip: u64,
    mixed: bool,
}

struct Track {
    file: File,
    frames: u64,
    bytes: u64,
    cache_bytes: Arc<AtomicU64>,
}

impl Track {
    fn write(&mut self, at: u64, pcm: &[u8]) -> std::io::Result<()> {
        // 时间戳回退时跳过重叠部分，避免短写破坏已经录好的样本。
        let overlap = self.frames.saturating_sub(at);
        if overlap >= (pcm.len() / BLOCK) as u64 {
            return Ok(());
        }
        let mut pcm = &pcm[overlap as usize * BLOCK..];
        let mut pos = (at + overlap) * BLOCK as u64;
        self.file.seek(SeekFrom::Start(pos))?;
        while !pcm.is_empty() {
            let n = match self.file.write(pcm) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            pos += n as u64;
            // 文件可能跳过静音段，按实际文件长度的增量统计。
            self.cache_bytes.fetch_add(pos - self.bytes, Relaxed);
            self.bytes = pos;
            // 只允许导出完整的双声道帧，后续写入失败时忽略残缺尾部。
            let end = pos / BLOCK as u64;
            if end > at {
                self.frames = end;
            }
            pcm = &pcm[n..];
        }
        Ok(())
    }
}

struct Worker {
    name: &'static str,
    stop: mpsc::Sender<()>,
    task: JoinHandle<(Track, Result<()>)>,
}

pub struct Capture {
    epoch: Instant,
    workers: Vec<Worker>,
    errors: Vec<String>,
}

impl Capture {
    fn failure(name: &str, kept: bool, error: impl std::fmt::Display) -> String {
        let status = if kept {
            tr("已保留有效录音", "Recorded audio kept")
        } else {
            tr("本段无有效录音", "No usable audio for this segment")
        };
        format!("{name}: {error:#} ({status})")
    }

    pub fn start(source: AudioSource, level: &Level, cache_bytes: &Arc<AtomicU64>) -> Self {
        let epoch = Instant::now();
        let mut capture = Self {
            epoch,
            workers: Vec::new(),
            errors: Vec::new(),
        };
        for device in [AudioSource::System, AudioSource::Microphone] {
            if source != device && source != AudioSource::Both {
                continue;
            }
            let (stop, rx) = mpsc::channel();
            let (ready, wait) = mpsc::channel();
            let name = device.label(crate::ENGLISH.load(std::sync::atomic::Ordering::Relaxed));
            let level = level.clone();
            let cache_bytes = cache_bytes.clone();
            match tempfile::tempfile().and_then(|file| {
                thread::Builder::new().name("wasapi".into()).spawn(move || {
                    let mut track = Track {
                        file,
                        frames: 0,
                        bytes: 0,
                        cache_bytes,
                    };
                    let result = listen(
                        device == AudioSource::System,
                        epoch,
                        rx,
                        ready,
                        &level,
                        &mut track,
                    );
                    (track, result)
                })
            }) {
                Ok(task) => {
                    capture.workers.push(Worker { name, stop, task });
                    // 两端使用同一时钟，设备准备完再开始采集第一帧。
                    let _ = wait.recv_timeout(Duration::from_secs(1));
                }
                Err(e) => capture.errors.push(Self::failure(name, false, e)),
            }
        }
        capture
    }

    pub fn finish(
        mut self,
        first: Option<Instant>,
        offset: u64,
        duration: u64,
        clips: &mut Vec<Clip>,
        cache_bytes: &mut u64,
    ) -> Result<()> {
        for worker in &self.workers {
            let _ = worker.stop.send(());
        }
        let skip = first.map_or(0, |t| samples(t.saturating_duration_since(self.epoch)));
        let start = samples(Duration::from_millis(offset));
        let length = if first.is_some() {
            samples(Duration::from_millis(duration))
        } else {
            0
        };
        let previous = clips.len();
        for worker in self.workers {
            let Ok((track, result)) = worker.task.join() else {
                self.errors.push(Self::failure(
                    worker.name,
                    false,
                    tr("音频线程中断", "Audio thread stopped"),
                ));
                continue;
            };
            // 正常结束的回环端点可能一直静音；异常时仅保留首帧之后有效的部分。
            let usable = if let Err(e) = result {
                let usable = length.min(track.frames.saturating_sub(skip));
                self.errors.push(Self::failure(worker.name, usable > 0, e));
                usable
            } else {
                length
            };
            if usable > 0 {
                // 混音时同一文件可能被拆成多个片段，只统计一次。
                *cache_bytes += track.bytes;
                clips.push(Clip {
                    file: Arc::new(track.file),
                    start,
                    end: start + usable,
                    skip,
                    mixed: false,
                });
            }
        }
        // 只混合本段两路重叠的部分，较长一路的剩余声音按原音量播放。
        if let [a, b] = &mut clips[previous..] {
            a.mixed = true;
            b.mixed = true;
            let (short, long) = if a.end <= b.end { (a, b) } else { (b, a) };
            if short.end < long.end {
                let tail = Clip {
                    start: short.end,
                    skip: skip + (short.end - start),
                    mixed: false,
                    ..long.clone()
                };
                long.end = short.end;
                clips.push(tail);
            }
        }
        ensure!(
            self.errors.is_empty(),
            "{}\n{}",
            tr("录音异常：", "Audio recording errors:"),
            self.errors.join("\n")
        );
        Ok(())
    }
}

fn samples(time: Duration) -> u64 {
    (time.as_nanos() * u128::from(RATE) / 1_000_000_000) as u64
}

fn listen(
    system: bool,
    epoch: Instant,
    stop: mpsc::Receiver<()>,
    ready: mpsc::Sender<()>,
    level: &Level,
    track: &mut Track,
) -> Result<()> {
    let _com = Com::init()?;
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices
            .GetDefaultAudioEndpoint(if system { eRender } else { eCapture }, eMultimedia)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        // WASAPI 共享模式负责设备采样率和声道转换；系统声只打开默认播放端点的回环。
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * BLOCK as u32,
            nBlockAlign: BLOCK as u16,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut flags =
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if system {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &format, None)?;
        let reader: IAudioCaptureClient = client.GetService()?;
        let (mut freq, mut counter) = (0, 0);
        QueryPerformanceFrequency(&mut freq)?;
        QueryPerformanceCounter(&mut counter)?;
        let origin = (i128::from(counter) * 10_000_000 / i128::from(freq)) as u64
            - (epoch.elapsed().as_nanos() / 100) as u64;
        client.Start()?;
        let _ = ready.send(());
        let mut written = 0u64;
        loop {
            let mut ending = !matches!(
                stop.recv_timeout(Duration::from_millis(8)),
                Err(mpsc::RecvTimeoutError::Timeout)
            );
            if ending {
                client.Stop()?;
            }
            while reader.GetNextPacketSize()? > 0 {
                let (mut data, mut count, mut flags, mut stamp) = (std::ptr::null_mut(), 0, 0, 0);
                reader.GetBuffer(&mut data, &mut count, &mut flags, None, Some(&mut stamp))?;
                let now = samples(epoch.elapsed());
                let mut at =
                    stamp.saturating_sub(origin).saturating_mul(u64::from(RATE)) / 10_000_000;
                if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0
                    || stamp < origin
                    || at > now + u64::from(RATE) / 5
                {
                    at = now.saturating_sub(u64::from(count));
                }
                // 回环端点在静音期间可能完全不发包。按时钟补齐空隙，忽略毫秒级抖动。
                if written == 0 || written.abs_diff(at) > u64::from(RATE) / 100 {
                    written = at;
                }
                let result = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 == 0 && !data.is_null()
                {
                    let bytes = std::slice::from_raw_parts(data, count as usize * BLOCK);
                    level.observe(bytes);
                    track
                        .write(written, bytes)
                        .context(tr("音频写入失败", "Failed to write audio"))
                } else {
                    Ok(())
                };
                let released = reader.ReleaseBuffer(count);
                result?;
                released?;
                written += u64::from(count);
                // 写盘慢时队列可能一直非空，收到停止信号后只读完已缓存的包。
                if !ending && !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                    client.Stop()?;
                    ending = true;
                }
            }
            if ending {
                break;
            }
        }
    }
    Ok(())
}

// 导出按时间顺序读取。未录音的片段补静音，两路同时存在时等权混音。
pub struct Mixer<'a> {
    clips: &'a [Clip],
    scratch: Vec<u8>,
}

impl<'a> Mixer<'a> {
    pub fn new(clips: &'a [Clip]) -> Self {
        Self {
            clips,
            scratch: Vec::new(),
        }
    }

    pub fn read(&mut self, start: u64, output: &mut [u8]) -> Result<()> {
        output.fill(0);
        let end = start + (output.len() / BLOCK) as u64;
        while self.clips.first().is_some_and(|clip| clip.end <= start) {
            self.clips = &self.clips[1..];
        }
        for clip in self.clips.iter().take_while(|clip| clip.start < end) {
            // 后台默认编码和单次导出可能并行，读取时显式指定文件偏移。
            let offset = (clip.skip + start.saturating_sub(clip.start)) * BLOCK as u64;
            let a = clip.start.saturating_sub(start) as usize * BLOCK;
            let b = (end.min(clip.end) - start) as usize * BLOCK;
            let out = &mut output[a..b];
            self.scratch.resize(out.len(), 0);
            let mut n = 0;
            while n < out.len() {
                let got = clip
                    .file
                    .seek_read(&mut self.scratch[n..], offset + n as u64)?;
                if got == 0 {
                    break;
                }
                n += got;
            }
            if !clip.mixed {
                out[..n].copy_from_slice(&self.scratch[..n]);
                continue;
            }
            for (dst, src) in out
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(self.scratch[..n].as_chunks::<2>().0)
            {
                *dst = i16::from_le_bytes(*dst)
                    .saturating_add(i16::from_le_bytes(*src) / 2)
                    .to_le_bytes();
            }
        }
        Ok(())
    }
}
