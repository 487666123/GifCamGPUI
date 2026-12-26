use super::{Cached, FrameReader, Options, Shot, index_frame};
use anyhow::Result;
use gif::{DisposalMethod, Frame};
use std::{borrow::Cow, collections::HashMap, sync::Arc};

// 保留每像素一个字节的索引，用于比较调色后的画面。透明色固定在索引 0。
pub(super) struct Indexed {
    pub pixels: Vec<u8>,
    pub palette: Vec<u8>,
    pub visible: usize,
}

impl Indexed {
    // 最近邻只复制像素，直接放大调色后的索引，避免对重复颜色再次量化。
    pub(super) fn upscale(&mut self, from: (u32, u32), to: (u32, u32)) {
        let (sw, sh) = (from.0 as usize, from.1 as usize);
        let (w, h) = (to.0 as usize, to.1 as usize);
        let nearest = |i: usize, src: usize, dst: usize| (2 * i + 1) * src / (2 * dst);
        let columns: Vec<_> = (0..w).map(|x| nearest(x, sw, w)).collect();
        let mut pixels = Vec::with_capacity(w * h);
        for y in 0..h {
            let start = nearest(y, sh, h) * sw;
            let row = &self.pixels[start..start + sw];
            pixels.extend(columns.iter().map(|&x| row[x]));
        }
        self.visible = if self.transparent() {
            pixels.iter().filter(|&&index| index != 0).count()
        } else {
            pixels.len()
        };
        self.pixels = pixels;
    }

    fn transparent(&self) -> bool {
        self.visible < self.pixels.len()
    }

    fn colors(&self) -> &[[u8; 3]] {
        self.palette.as_chunks::<3>().0
    }

    fn rgba(&self) -> [u32; 256] {
        let mut table = [0; 256];
        for (i, &[r, g, b]) in self.colors().iter().enumerate() {
            table[i] = u32::from_be_bytes([255, r, g, b]);
        }
        if self.transparent() {
            table[0] = 0;
        }
        table
    }
}

pub(super) fn lzw(indices: &[u8]) -> Vec<u8> {
    let mut frame = Frame {
        buffer: Cow::Borrowed(indices),
        ..Frame::default()
    };
    frame.make_lzw_pre_encoded();
    frame.buffer.into_owned()
}

#[derive(Clone)]
pub(super) struct Prepared<'a> {
    pub image: Arc<Indexed>,
    pub cached: Option<&'a [u8]>,
}

impl<'a> Prepared<'a> {
    pub fn new(
        reader: &mut FrameReader,
        shot: &Shot,
        options: Options,
        cached: Option<&'a Cached>,
    ) -> Result<Self> {
        if let Some(cache) = cached {
            return Ok(Self {
                image: cache.image.clone(),
                cached: Some(&cache.lzw),
            });
        }
        Ok(Self {
            image: Arc::new(index_frame(reader, shot, options)?),
            cached: None,
        })
    }
}

fn table_bytes(colors: usize) -> usize {
    colors.max(2).next_power_of_two() * 3
}

// 按样本中可省去的局部表字节数选择共享表；只做精确颜色映射。
#[derive(Default)]
pub(super) struct SharedPalette {
    pub bytes: Vec<u8>,
    indices: HashMap<[u8; 3], u8>,
}

impl SharedPalette {
    pub fn choose(samples: &[Prepared<'_>], limit: usize) -> Self {
        let mut best = Self::default();
        let mut best_gain = 0;
        let mut consider = |colors: &[[u8; 3]]| {
            if colors.is_empty() || colors.len() > limit {
                return;
            }
            let indices: HashMap<_, _> = colors
                .iter()
                .copied()
                .enumerate()
                .map(|(i, c)| (c, i as u8))
                .collect();
            let saved: usize = samples
                .iter()
                .map(|s| s.image.colors())
                .filter(|pal| pal.iter().all(|c| indices.contains_key(c)))
                .map(|pal| table_bytes(pal.len()))
                .sum();
            let gain = saved.saturating_sub(table_bytes(colors.len()));
            // 首帧总要写入完整调色板，可直接将它放到文件头供后续区域复用。
            if gain > best_gain || best.bytes.is_empty() {
                best_gain = gain;
                best = Self {
                    bytes: colors.as_flattened().to_vec(),
                    indices,
                };
            }
        };
        let mut frequency = HashMap::new();
        for sample in samples {
            let colors = sample.image.colors();
            consider(colors);
            for &color in colors {
                *frequency.entry(color).or_insert(0usize) += 1;
            }
        }
        // 取各帧常用颜色的并集，兼顾画面底色相同、局部颜色不同的录屏。
        let mut common: Vec<_> = frequency.keys().copied().collect();
        common.sort_unstable_by_key(|c| (std::cmp::Reverse(frequency[c]), *c));
        common.truncate(limit);
        for n in [2, 4, 8, 16, 32, 64, 128, 256] {
            consider(&common[..n.min(common.len())]);
            if n >= common.len() {
                break;
            }
        }
        best
    }

    // 先检查局部色表。只要缺一种颜色就沿用原编码，无须扫描整张索引图。
    fn try_share(&self, frame: &mut Frame<'_>, pixels: &[u8]) {
        let Some(palette) = &frame.palette else {
            return;
        };
        if self.bytes.is_empty() {
            return;
        }
        let mut map = [0u8; 256];
        let mut identity = true;
        for (i, color) in palette.as_chunks::<3>().0.iter().enumerate() {
            let Some(&index) = self.indices.get(color) else {
                return;
            };
            map[i] = index;
            identity &= index as usize == i;
        }
        if identity {
            frame.palette = None;
            return;
        }
        // 全局索引可能更大，抵消省下的局部色表。比较实际压缩字节数再决定。
        let mapped: Vec<_> = pixels.iter().map(|&i| map[i as usize]).collect();
        let candidate = lzw(&mapped);
        if data_bytes(&candidate) <= cost(frame) {
            frame.buffer = Cow::Owned(candidate);
            frame.palette = None;
        }
    }
}

#[derive(Clone, Copy)]
struct Rect {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
}

impl Rect {
    fn full((width, height): (u32, u32)) -> Self {
        Self {
            left: 0,
            top: 0,
            width: width as usize,
            height: height as usize,
        }
    }

    // 只为矩形内实际使用的颜色分配连续索引，保持区域内全部像素不透明。
    fn crop(self, image: &Indexed, stride: usize) -> (Vec<u8>, Vec<u8>) {
        let mut indices = Vec::with_capacity(self.width * self.height);
        let mut palette = Vec::new();
        let mut map = [None; 256];
        let colors = image.colors();
        for y in self.top..self.top + self.height {
            let start = y * stride + self.left;
            for &i in &image.pixels[start..start + self.width] {
                let index = map[i as usize].get_or_insert_with(|| {
                    let next = (palette.len() / 3) as u8;
                    palette.extend_from_slice(&colors[i as usize]);
                    next
                });
                indices.push(*index);
            }
        }
        (indices, palette)
    }
}

// 不同帧的调色板顺序可能不同，必须比较真实颜色。没有变化时只累加延时。
fn changed_rect(current: &Indexed, old: &Indexed, opt: Options) -> Option<Rect> {
    let full = Rect::full(opt.size);
    let w = full.width;
    let (a, b) = (current.rgba(), old.rgba());
    let same_palette = a == b;
    let differs = |(&i, &j): (&u8, &u8)| a[i as usize] != b[j as usize];
    let rows = current
        .pixels
        .chunks_exact(w)
        .zip(old.pixels.chunks_exact(w));
    let row_changed =
        |(x, y): (&[u8], &[u8])| !(same_palette && x == y) && x.iter().zip(y).any(differs);
    let top = rows.clone().position(row_changed)?;
    // 含透明背景的源图需要在帧间清空整个画布，不能局部覆盖。
    if opt.alpha {
        return Some(full);
    }
    let bottom = full.height - rows.clone().rev().position(row_changed)?;
    let (mut left, mut right) = (w, 0);
    for (x, y) in rows.skip(top).take(bottom - top) {
        if same_palette && x == y {
            continue;
        }
        let pairs = x.iter().zip(y);
        if left > 0 {
            left = pairs.clone().take(left).position(differs).unwrap_or(left);
        }
        if right < w {
            right = w - pairs
                .rev()
                .take(w - right)
                .position(differs)
                .unwrap_or(w - right);
        }
        if left == 0 && right == w {
            break;
        }
    }
    Some(Rect {
        left,
        top,
        width: right - left,
        height: bottom - top,
    })
}

// 计入调色板的补齐字节和 LZW 数据块的长度字段。固定帧头对所有候选相同。
fn data_bytes(data: &[u8]) -> usize {
    data.len() + (data.len() - 1).div_ceil(255)
}

fn cost(frame: &Frame<'_>) -> usize {
    data_bytes(&frame.buffer)
        + frame
            .palette
            .as_ref()
            .map_or(0, |p| table_bytes(p.len() / 3))
}

pub(super) struct Block<'a> {
    pub frame: Frame<'a>,
    pub colors: usize,
    pub transparent: f32,
}

impl<'a> Prepared<'a> {
    fn full_frame(&self, opt: Options, global: &SharedPalette) -> Frame<'a> {
        let image = &self.image;
        Frame {
            width: opt.size.0 as u16,
            height: opt.size.1 as u16,
            transparent: image.transparent().then_some(0),
            dispose: if opt.alpha {
                DisposalMethod::Background
            } else {
                DisposalMethod::Keep
            },
            palette: (global.bytes != image.palette).then(|| image.palette.clone()),
            buffer: self
                .cached
                .map_or_else(|| Cow::Owned(lzw(&image.pixels)), Cow::Borrowed),
            ..Frame::default()
        }
    }

    pub fn encode(
        &self,
        previous: Option<&Indexed>,
        opt: Options,
        global: &SharedPalette,
    ) -> Option<Block<'a>> {
        let image = &self.image;
        let rect = match previous {
            Some(prev) => changed_rect(image, prev, opt)?,
            None => Rect::full(opt.size),
        };
        let frame = if rect.width * rect.height == image.pixels.len() {
            let mut full = self.full_frame(opt, global);
            global.try_share(&mut full, &image.pixels);
            full
        } else {
            let (indices, palette) = rect.crop(image, opt.size.0 as usize);
            let mut cropped = Frame {
                left: rect.left as u16,
                top: rect.top as u16,
                width: rect.width as u16,
                height: rect.height as u16,
                dispose: DisposalMethod::Keep,
                palette: Some(palette),
                buffer: Cow::Owned(lzw(&indices)),
                ..Frame::default()
            };
            global.try_share(&mut cropped, &indices);
            // 有预编码结果时，若整帧更小则直接复用。
            if self.cached.is_some() {
                let full = self.full_frame(opt, global);
                if cost(&full) < cost(&cropped) {
                    cropped = full;
                }
            }
            cropped
        };
        let colors = frame.palette.as_ref().unwrap_or(&global.bytes).len() / 3
            - usize::from(image.transparent());
        Some(Block {
            frame,
            colors,
            transparent: 100. * (1. - image.visible as f32 / image.pixels.len() as f32),
        })
    }
}
