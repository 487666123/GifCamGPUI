use super::{Progress, Stat};
use anyhow::{Result, ensure};
use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
};

// FFmpeg 可能合并相同帧。只读取最终 WebP 的块头和时长，跳过压缩图像数据。
pub(super) fn stats(path: &Path, progress: &Progress) -> Result<Vec<Stat>> {
    let mut file = BufReader::new(File::open(path)?);
    let mut header = [0; 12];
    file.read_exact(&mut header)?;
    let invalid = crate::tr("WebP 文件不完整", "Incomplete WebP file");
    ensure!(
        &header[..4] == b"RIFF" && &header[8..] == b"WEBP",
        "{invalid}"
    );
    let end = 8 + u64::from(u32::from_le_bytes(header[4..8].try_into()?));
    ensure!(end <= file.get_ref().metadata()?.len(), "{invalid}");
    let mut frames = Vec::new();
    let mut pos = 12;
    while pos < end {
        progress.check()?;
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk)?;
        let len = u64::from(u32::from_le_bytes(chunk[4..].try_into()?));
        let bytes = 8 + len + len % 2;
        pos += bytes;
        ensure!(pos <= end, "{invalid}");
        match &chunk[..4] {
            b"ANMF" => {
                ensure!(len >= 16, "{invalid}");
                let mut frame = [0; 16];
                file.read_exact(&mut frame)?;
                let ms = u32::from_le_bytes([frame[12], frame[13], frame[14], 0]);
                frames.push(Stat {
                    bytes,
                    ms: ms.into(),
                    ..Default::default()
                });
            }
            // 静止画面可被编码成无动画头的单帧 WebP。
            b"VP8 " | b"VP8L" => frames.push(Stat {
                bytes,
                ..Default::default()
            }),
            _ => {}
        }
        file.seek(SeekFrom::Start(pos))?;
    }
    Ok(frames)
}
