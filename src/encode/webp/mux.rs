use super::{Frame, Progress, Rect, Stat, webp};
use crate::tr;
use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::{BufWriter, Seek, Write},
};

pub(super) const MAX_MS: u64 = 0xff_ffff;
const HEADER_SIZE: usize = 12 + 18 + 14;

// WebPEncode 输出独立的静态 RIFF。ANMF 只嵌入 ALPH、VP8 或 VP8L 块及其对齐字节。
fn image_chunks(data: &[u8]) -> Result<&[u8]> {
    let invalid = tr("WebP 文件不完整", "Incomplete WebP file");
    ensure!(
        data.starts_with(b"RIFF")
            && data.get(8..12) == Some(b"WEBP")
            && data.len().is_multiple_of(2)
            && u32::from_le_bytes(data[4..8].try_into()?) as usize == data.len() - 8,
        "{invalid}"
    );
    let chunks = &data[12..];
    let image = if chunks.starts_with(b"VP8X") {
        ensure!(chunks.starts_with(b"VP8X\x0a\0\0\0"), "{invalid}");
        chunks.get(18..).context(invalid)?
    } else {
        chunks
    };
    ensure!(
        image.starts_with(b"ALPH") || image.starts_with(b"VP8 ") || image.starts_with(b"VP8L"),
        "{invalid}"
    );
    Ok(image)
}

fn put24(dest: &mut [u8], value: usize) {
    dest.copy_from_slice(&value.to_le_bytes()[..3]);
}

pub(super) struct Writer<'a> {
    file: BufWriter<&'a File>,
    bytes: u64,
    alpha: bool,
    stats: Vec<Stat>,
}

impl<'a> Writer<'a> {
    pub(super) fn new(file: &'a File) -> Self {
        Self {
            file: BufWriter::new(file),
            bytes: 0,
            alpha: false,
            stats: Vec::new(),
        }
    }

    fn frame(&mut self, frame: &Frame, ms: u64, dispose: bool) -> Result<()> {
        if self.bytes == 0 {
            // 保留 RIFF、VP8X 和 ANIM 的位置，写完所有帧后只回填一次文件头。
            self.file.write_all(&[0; HEADER_SIZE])?;
            self.bytes = HEADER_SIZE as u64;
        }
        let image = image_chunks(frame.bytes())?;
        let bytes = 24 + image.len() as u64;
        self.bytes += bytes;
        ensure!(
            self.bytes - 8 <= 0xffff_fffe,
            "{}",
            tr(
                "WebP 文件超过 RIFF 大小上限",
                "WebP exceeds the RIFF size limit"
            )
        );
        // 即使压缩块本身完全不透明，清除上帧也可能让透明背景露出。
        self.alpha |= frame.alpha || dispose;
        let mut header = [0; 24];
        header[..4].copy_from_slice(b"ANMF");
        header[4..8].copy_from_slice(&((bytes - 8) as u32).to_le_bytes());
        let rect = frame.rect;
        put24(&mut header[8..11], rect.x / 2);
        put24(&mut header[11..14], rect.y / 2);
        put24(&mut header[14..17], rect.w - 1);
        put24(&mut header[17..20], rect.h - 1);
        put24(&mut header[20..23], ms as usize);
        header[23] = u8::from(dispose) | (u8::from(!frame.blend) << 1);
        self.file.write_all(&header)?;
        self.file.write_all(image)?;
        self.stats.push(Stat {
            bytes,
            ms,
            ..Default::default()
        });
        Ok(())
    }

    pub(super) fn push(
        &mut self,
        frame: &Frame,
        dispose: bool,
        config: webp::WebPConfig,
        progress: &Progress,
    ) -> Result<()> {
        progress.check()?;
        if frame.ms <= MAX_MS {
            return self.frame(frame, frame.ms, dispose);
        }
        // 24 位时长溢出时，用透明混合帧延续画面，无需重复大帧或再次叠加半透明像素。
        let hold = Frame::encode(Rect::full(1, 1), &mut [0], true, 0, config)?;
        let mut left = frame.ms;
        while left > 0 {
            progress.check()?;
            let ms = if left > MAX_MS { 14_400_000 } else { left };
            self.frame(if left == frame.ms { frame } else { &hold }, ms, false)?;
            left -= ms;
        }
        Ok(())
    }

    pub(super) fn finish(
        mut self,
        last: &Frame,
        canvas: Rect,
        config: webp::WebPConfig,
        progress: &Progress,
    ) -> Result<Vec<Stat>> {
        if self.stats.is_empty() {
            // 唯一画面始终覆盖整个画布，直接使用静态文件；静态 WebP 没有延时字段。
            let data = last.bytes();
            self.stats.push(Stat {
                bytes: image_chunks(data)?.len() as u64,
                ..Default::default()
            });
            self.file.write_all(data)?;
        } else {
            self.push(last, false, config, progress)?;
            let mut header = [0; HEADER_SIZE];
            header[..4].copy_from_slice(b"RIFF");
            header[4..8].copy_from_slice(&((self.bytes - 8) as u32).to_le_bytes());
            header[8..16].copy_from_slice(b"WEBPVP8X");
            header[16] = 10;
            header[20] = 0x02 | if self.alpha { 0x10 } else { 0 };
            put24(&mut header[24..27], canvas.w - 1);
            put24(&mut header[27..30], canvas.h - 1);
            // ANIM 数据全零表示透明背景、无限循环。
            header[30..34].copy_from_slice(b"ANIM");
            header[34] = 6;
            self.file.rewind()?;
            self.file.write_all(&header)?;
        }
        self.file.flush()?;
        Ok(self.stats)
    }
}
