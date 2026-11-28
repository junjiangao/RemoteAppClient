use super::{bitmap, fast_path, invalid};
use std::io;

pub const MAX_FAST_UPDATE: u32 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: usize,
    pub top: usize,
    pub right: usize,
    pub bottom: usize,
}

impl Rect {
    pub fn intersect(self, other: Self) -> Option<Self> {
        let result = Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        };
        (result.left < result.right && result.top < result.bottom).then_some(result)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Viewport {
    pub x: i32,
    pub y: i32,
    pub width: u16,
    pub height: u16,
}

impl Viewport {
    pub fn desktop(bounds: Rect) -> Self {
        Self {
            x: 0,
            y: 0,
            width: bounds.right as u16,
            height: bounds.bottom as u16,
        }
    }

    pub fn framebuffer_rect(self) -> Rect {
        Rect {
            left: self.x.max(0) as usize,
            top: self.y.max(0) as usize,
            right: (i64::from(self.x) + i64::from(self.width)).max(0) as usize,
            bottom: (i64::from(self.y) + i64::from(self.height)).max(0) as usize,
        }
    }
}

pub struct Graphics {
    pub bounds: Rect,
    pub pixels: Vec<u32>,
    damage: Option<Rect>,
    bitmap: bitmap::Bitmap,
    fragments: Vec<u8>,
    collecting: bool,
    reported_orders: bool,
}

impl Graphics {
    pub fn new(width: u16, height: u16, bpp: u16) -> io::Result<Self> {
        let width = usize::from(width);
        let height = usize::from(height);
        if width == 0 || height == 0 || width > 8192 || height > 8192 || width * height > 33_554_432
        {
            return Err(invalid("RDP desktop exceeds the framebuffer size limit"));
        }
        if !matches!(bpp, 15 | 16 | 24 | 32) {
            return Err(invalid(format!(
                "native rendering does not support {} bpp",
                bpp
            )));
        }
        Ok(Self {
            bounds: Rect {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            pixels: vec![0; width * height],
            damage: None,
            bitmap: bitmap::Bitmap::default(),
            fragments: Vec::new(),
            collecting: false,
            reported_orders: false,
        })
    }

    pub fn take_damage(&mut self) -> Option<Rect> {
        self.damage.take()
    }

    pub fn use_window_orders(&mut self) {
        self.reported_orders = true;
    }

    pub fn slow_path(&mut self, packet: &[u8]) -> io::Result<()> {
        match packet.get(..2) {
            Some([0, 0]) => {
                let count = packet
                    .get(4..6)
                    .ok_or_else(|| invalid("truncated Orders Update"))?;
                if count != [0, 0] {
                    self.report_orders();
                }
                Ok(())
            }
            Some([1, 0]) => self.rectangles(packet),
            Some([3, 0]) => Ok(()), // Synchronize Update
            _ => Err(invalid("unsupported slow-path graphics update")),
        }
    }

    pub fn fast_path(&mut self, mut packet: &[u8]) -> io::Result<()> {
        while !packet.is_empty() {
            let update = fast_path::take(&mut packet)?;
            if update.kind != 1 {
                if update.kind == 0
                    && matches!(update.fragment, 0 | 2)
                    && update.data.get(..2) != Some(&[0, 0])
                {
                    self.report_orders();
                }
                continue;
            }
            if update.compressed {
                return Err(invalid("unexpected bulk-compressed bitmap update"));
            }
            match (update.fragment, self.collecting) {
                (0, false) => self.rectangles(update.data)?,
                (2, false) => {
                    self.fragments.extend_from_slice(update.data);
                    self.collecting = true;
                }
                (1 | 3, true)
                    if self.fragments.len() + update.data.len() <= MAX_FAST_UPDATE as usize =>
                {
                    self.fragments.extend_from_slice(update.data);
                    if update.fragment == 1 {
                        let mut complete = std::mem::take(&mut self.fragments);
                        self.collecting = false;
                        self.rectangles(&complete)?;
                        complete.clear();
                        self.fragments = complete;
                    }
                }
                _ => {
                    return Err(invalid(
                        "invalid sequence or size of bitmap update fragments",
                    ))
                }
            }
        }
        Ok(())
    }

    fn report_orders(&mut self) {
        if !self.reported_orders {
            eprintln!(
                "RDP server sent drawing orders. The native preview displays bitmap updates only."
            );
            self.reported_orders = true;
        }
    }

    fn rectangles(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        let header = bitmap::take(&mut bytes, 4)?;
        if header[..2] != [1, 0] {
            return Err(invalid("invalid RDP Bitmap Update type"));
        }
        let count = u16::from_le_bytes([header[2], header[3]]);
        for _ in 0..count {
            let header = bitmap::take(&mut bytes, 18)?;
            let word = |index| u16::from_le_bytes([header[index], header[index + 1]]);
            let left = usize::from(word(0));
            let top = usize::from(word(2));
            let right = usize::from(word(4)) + 1;
            let bottom = usize::from(word(6)) + 1;
            let width = usize::from(word(8));
            let height = usize::from(word(10));
            let data = bitmap::take(&mut bytes, usize::from(word(16)))?;
            if left >= right || top >= bottom || right - left > width || bottom - top > height {
                return Err(invalid("invalid RDP bitmap destination rectangle"));
            }
            let right = right.min(self.bounds.right);
            let bottom = bottom.min(self.bounds.bottom);
            if left >= right || top >= bottom {
                continue;
            }
            self.bitmap
                .decode(data, width, height, word(12), word(14))?;
            let stride = self.bounds.right;
            let copy_width = right - left;
            for y in top..bottom {
                let src = (height - 1 - (y - top)) * width;
                let dst = y * stride + left;
                self.pixels[dst..dst + copy_width]
                    .copy_from_slice(&self.bitmap.pixels[src..src + copy_width]);
            }
            let region = Rect {
                left,
                top,
                right,
                bottom,
            };
            self.damage = Some(self.damage.map_or(region, |dirty| Rect {
                left: dirty.left.min(left),
                top: dirty.top.min(top),
                right: dirty.right.max(right),
                bottom: dirty.bottom.max(bottom),
            }));
        }
        if !bytes.is_empty() {
            return Err(invalid("trailing data in RDP Bitmap Update"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Graphics, Rect};

    #[test]
    fn reassembles_a_padded_bitmap_and_clips_its_destination() {
        let mut graphics = Graphics::new(3, 3, 24).unwrap();
        let mut bitmap: Vec<u8> = [1u16, 1, 1, 1, 3, 2, 3, 2, 24, 0, 24]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        bitmap.extend([255, 0, 0, 255, 0, 0, 255, 0, 0, 1, 2, 3]);
        bitmap.extend([0, 0, 255, 0, 0, 255, 0, 0, 255, 4, 5, 6]);
        let split = 9;
        let mut first = vec![0x21, split as u8, 0];
        first.extend_from_slice(&bitmap[..split]);
        let mut last = vec![0x11, (bitmap.len() - split) as u8, 0];
        last.extend_from_slice(&bitmap[split..]);

        assert!(graphics.fast_path(&last).is_err());
        graphics.fast_path(&first).unwrap();
        assert_eq!(graphics.take_damage(), None);
        graphics.fast_path(&last).unwrap();
        assert_eq!(
            graphics.pixels,
            [0, 0, 0, 0, 0xff0000, 0xff0000, 0, 0x0000ff, 0x0000ff]
        );
        assert_eq!(
            graphics.take_damage(),
            Some(Rect {
                left: 1,
                top: 1,
                right: 3,
                bottom: 3
            })
        );
    }
}
