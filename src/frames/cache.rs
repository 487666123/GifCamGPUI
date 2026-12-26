use super::Shot;
use crate::tr;
use anyhow::{Result, ensure};
use image::RgbaImage;
use lz4_flex::block;
use std::{borrow::Cow, fs::File, io::Write, ops::Range, os::windows::fs::FileExt, sync::Arc};

const TILE: usize = 64;
const KEY_INTERVAL: usize = 60;

// 每段硬盘录制只创建一个匿名临时文件，最后一个快照释放时自动删除。
enum Storage {
    Memory(Box<[u8]>),
    Disk {
        file: Arc<File>,
        offset: u64,
        len: usize,
    },
}

pub(super) struct Packet {
    data: Storage,
    raw_len: usize,
    // 关键帧没有前驱。差分帧只保存变化块的左上角像素位置，边缘块按实际尺寸存储。
    previous: Option<Arc<Packet>>,
    tiles: Box<[u32]>,
}

impl Shot {
    pub(super) fn cache_bytes(&self) -> u64 {
        // 只计当前帧的压缩数据和差分索引，前驱帧已单独计入。
        let len = match &self.packet.data {
            Storage::Memory(bytes) => bytes.len(),
            Storage::Disk { len, .. } => *len,
        };
        (len + size_of_val(&*self.packet.tiles)) as u64
    }

    pub fn memory(&self) -> usize {
        match &self.packet.data {
            Storage::Disk { .. } => 0,
            Storage::Memory(bytes) => {
                bytes.len()
                    + size_of_val(&*self.packet.tiles)
                    + size_of::<Packet>()
                    + size_of::<Self>()
                    + 2 * size_of::<usize>()
            }
        }
    }
}

// 编码和还原共用同一套行范围，宽高不整除块大小时也不写入行尾填充。
fn rows(start: usize, width: usize, height: usize) -> impl Iterator<Item = Range<usize>> {
    let bytes = TILE.min(width - start % width) * 4;
    let lines = TILE.min(height - start / width);
    (0..lines).map(move |i| {
        let pos = (start + i * width) * 4;
        pos..pos + bytes
    })
}

pub struct FrameWriter {
    file: Option<Arc<File>>,
    offset: u64,
    last: RgbaImage,
    previous: Option<Arc<Packet>>,
    depth: usize,
    delta_bytes: usize,
    changed: Vec<u8>,
    compressed: Vec<u8>,
}

impl FrameWriter {
    pub fn new(disk: bool, last: Option<&Shot>) -> Result<Self> {
        // 续录时先与上一段末帧去重。首个不同画面独立存储，允许切换缓存介质。
        let mut reader = FrameReader::default();
        if let Some(shot) = last {
            reader.pixels(shot)?;
        }
        Ok(Self {
            file: if disk {
                Some(Arc::new(tempfile::tempfile()?))
            } else {
                None
            },
            offset: 0,
            last: reader.image,
            previous: None,
            depth: 0,
            delta_bytes: 0,
            changed: Vec::new(),
            compressed: Vec::new(),
        })
    }

    fn changes(&self, pixels: &[u8]) -> Vec<u32> {
        let (w, h) = (self.last.width() as usize, self.last.height() as usize);
        let old = self.last.as_raw();
        let mut tiles = Vec::new();
        let mut bytes = 0;
        for y in (0..h).step_by(TILE) {
            let band = y * w * 4..(y + TILE).min(h) * w * 4;
            if pixels[band.clone()] == old[band] {
                continue;
            }
            for x in (0..w).step_by(TILE) {
                let start = y * w + x;
                if rows(start, w, h).any(|r| pixels[r.clone()] != old[r]) {
                    bytes += TILE.min(w - x) * TILE.min(h - y) * 4;
                    // 大范围变化直接存整帧，限制随机读取时需要回放的差分总量。
                    if bytes >= pixels.len() / 2 || self.delta_bytes + bytes > pixels.len() {
                        return Vec::new();
                    }
                    tiles.push(start as u32);
                }
            }
        }
        tiles
    }

    pub fn store(
        &mut self,
        (w, h): (u32, u32),
        pixels: &[u8],
        ms: u64,
        alpha: bool,
    ) -> Result<Option<Shot>> {
        ensure!(
            w > 0
                && h > 0
                && w <= 65535
                && h <= 65535
                && pixels.len() == w as usize * h as usize * 4,
            "{}",
            tr("画面尺寸无效", "Invalid frame size")
        );
        let same_size = self.last.dimensions() == (w, h);
        if same_size && self.last.as_raw() == pixels {
            return Ok(None);
        }
        let tiles = if same_size && self.previous.is_some() && self.depth + 1 < KEY_INTERVAL {
            self.changes(pixels)
        } else {
            Vec::new()
        };
        let raw = if tiles.is_empty() {
            self.previous = None;
            self.depth = 0;
            self.delta_bytes = 0;
            if !same_size {
                self.last = RgbaImage::new(w, h);
            }
            self.last.as_mut().copy_from_slice(pixels);
            pixels
        } else {
            self.changed.clear();
            for &start in &tiles {
                for row in rows(start as usize, w as usize, h as usize) {
                    self.changed.extend_from_slice(&pixels[row.clone()]);
                    self.last.as_mut()[row.clone()].copy_from_slice(&pixels[row]);
                }
            }
            self.depth += 1;
            self.delta_bytes += self.changed.len();
            &self.changed[..]
        };
        let required = block::get_maximum_output_size(raw.len());
        if self.compressed.len() < required {
            self.compressed.resize(required, 0);
        }
        let n = block::compress_into(raw, &mut self.compressed)?;
        let bytes = if n < raw.len() {
            &self.compressed[..n]
        } else {
            raw
        };
        let data = if let Some(file) = &self.file {
            file.as_ref().write_all(bytes)?;
            let offset = self.offset;
            self.offset += bytes.len() as u64;
            Storage::Disk {
                file: file.clone(),
                offset,
                len: bytes.len(),
            }
        } else {
            Storage::Memory(bytes.into())
        };
        let packet = Arc::new(Packet {
            data,
            raw_len: raw.len(),
            previous: self.previous.take(),
            tiles: tiles.into_boxed_slice(),
        });
        self.previous = Some(packet.clone());
        Ok(Some(Shot {
            packet,
            w,
            h,
            ms,
            alpha,
        }))
    }
}

#[derive(Default)]
pub struct FrameReader {
    current: Option<Arc<Packet>>,
    image: RgbaImage,
    input: Vec<u8>,
    changed: Vec<u8>,
}

impl Packet {
    fn unpack(&self, input: &mut Vec<u8>, output: &mut [u8]) -> Result<()> {
        let invalid = tr("帧缓存损坏", "Corrupt frame cache");
        ensure!(output.len() == self.raw_len, "{invalid}");
        let bytes = match &self.data {
            Storage::Memory(bytes) => &bytes[..],
            Storage::Disk { file, offset, len } => {
                // 多个导出任务可并发读取同一录制段，不能依赖文件的当前游标。
                let raw = *len == self.raw_len;
                let target = if raw {
                    &mut *output
                } else {
                    if input.len() < *len {
                        input.resize(*len, 0);
                    }
                    &mut input[..*len]
                };
                let mut read = 0;
                while read < *len {
                    let n = file.seek_read(&mut target[read..], offset + read as u64)?;
                    ensure!(n != 0, "{invalid}");
                    read += n;
                }
                if raw {
                    return Ok(());
                }
                &input[..*len]
            }
        };
        if bytes.len() == output.len() {
            output.copy_from_slice(bytes);
        } else {
            ensure!(
                block::decompress_into(bytes, output)? == output.len(),
                "{invalid}"
            );
        }
        Ok(())
    }
}

impl FrameReader {
    pub fn pixels(&mut self, shot: &Shot) -> Result<&RgbaImage> {
        // 顺序导出只应用新增的变化块。抽帧或随机访问最多回溯到最近的关键帧。
        let mut pending = Vec::new();
        let mut next = Some(&shot.packet);
        while let Some(packet) = next {
            if self
                .current
                .as_ref()
                .is_some_and(|p| Arc::ptr_eq(p, packet))
            {
                break;
            }
            pending.push(packet);
            next = packet.previous.as_ref();
        }
        self.current = None;
        if self.image.dimensions() != (shot.w, shot.h) {
            self.image = RgbaImage::new(shot.w, shot.h);
        }
        for packet in pending.into_iter().rev() {
            if packet.previous.is_none() {
                packet.unpack(&mut self.input, self.image.as_mut())?;
            } else {
                self.changed.resize(packet.raw_len, 0);
                packet.unpack(&mut self.input, &mut self.changed)?;
                let mut bytes = &self.changed[..];
                for &start in &packet.tiles {
                    for row in rows(start as usize, shot.w as usize, shot.h as usize) {
                        let (part, rest) = bytes.split_at(row.len());
                        self.image.as_mut()[row].copy_from_slice(part);
                        bytes = rest;
                    }
                }
            }
        }
        self.current = Some(shot.packet.clone());
        Ok(&self.image)
    }

    pub fn canvas(&mut self, shot: &Shot, size: (u32, u32)) -> Result<Cow<'_, RgbaImage>> {
        let img = self.pixels(shot)?;
        if img.dimensions() == size {
            return Ok(Cow::Borrowed(img));
        }
        let mut out = RgbaImage::from_pixel(size.0, size.1, image::Rgba([0, 0, 0, 255]));
        image::imageops::replace(&mut out, img, 0, 0);
        Ok(Cow::Owned(out))
    }
}
