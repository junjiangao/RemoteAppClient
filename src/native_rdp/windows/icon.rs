use std::collections::BTreeMap;
use std::rc::Rc;

#[derive(PartialEq, Eq)]
pub struct Icon {
    pub width: u16,
    pub height: u16,
    pub pixels: Vec<u32>,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Icons {
    small: Option<Rc<Icon>>,
    large: Option<Rc<Icon>>,
}

impl Icons {
    pub fn set(&mut self, large: bool, icon: Rc<Icon>) -> bool {
        let slot = if large {
            &mut self.large
        } else {
            &mut self.small
        };
        if slot.as_ref() == Some(&icon) {
            return false;
        }
        *slot = Some(icon);
        true
    }

    pub fn images(&self) -> impl Iterator<Item = &Icon> {
        self.small.iter().chain(self.large.iter()).map(Rc::as_ref)
    }
}

pub struct Cache {
    counts: (u8, u16),
    entries: BTreeMap<[u8; 3], Rc<Icon>>,
}

impl Cache {
    pub fn new(counts: (u8, u16)) -> Self {
        Self {
            counts,
            entries: BTreeMap::new(),
        }
    }

    pub fn get(&self, data: &[u8]) -> Option<Rc<Icon>> {
        let key: &[u8; 3] = data.try_into().ok()?;
        self.entries.get(key).cloned()
    }

    pub fn insert(&mut self, data: &[u8]) -> Option<Rc<Icon>> {
        let key: [u8; 3] = data.get(..3)?.try_into().ok()?;
        let icon = Rc::new(decode(&data[3..])?);
        let entry = u16::from_le_bytes([key[0], key[1]]);
        if key[2] < self.counts.0 && entry < self.counts.1 {
            self.entries.insert(key, Rc::clone(&icon));
        }
        Some(icon)
    }
}

fn decode(mut data: &[u8]) -> Option<Icon> {
    let (&bpp, dimensions) = data.split_first()?;
    data = dimensions;
    let width = read_u16(&mut data)?;
    let height = read_u16(&mut data)?;
    if !(1..=128).contains(&width) || !(1..=128).contains(&height) {
        return None;
    }
    let (w, h) = (usize::from(width), usize::from(height));
    let palette_len = match bpp {
        1 | 4 | 8 => usize::from(read_u16(&mut data)?),
        16 | 24 | 32 => 0,
        _ => return None,
    };
    let mask_len = usize::from(read_u16(&mut data)?);
    let color_len = usize::from(read_u16(&mut data)?);
    if data.len() != mask_len + palette_len + color_len || palette_len % 4 != 0 {
        return None;
    }
    let (mask, data) = data.split_at(mask_len);
    let (palette, color) = data.split_at(palette_len);
    let row_bytes = (w * usize::from(bpp) + 7) / 8;
    let color_stride = stride(color_len, row_bytes, h)?;
    let mask_stride = if mask.is_empty() {
        0
    } else {
        stride(mask_len, (w + 7) / 8, h)?
    };
    let has_alpha = bpp == 32
        && (0..h).any(|y| {
            color[y * color_stride..y * color_stride + row_bytes]
                .chunks_exact(4)
                .any(|pixel| pixel[3] != 0)
        });
    let mut pixels = Vec::with_capacity(w * h);
    for y in (0..h).rev() {
        let row = &color[y * color_stride..y * color_stride + row_bytes];
        for x in 0..w {
            let rgb = match bpp {
                16 => {
                    let value = u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]);
                    let expand = |shift| {
                        let channel = u32::from((value >> shift) & 31u16);
                        (channel << 3) | (channel >> 2)
                    };
                    expand(10) << 16 | expand(5) << 8 | expand(0)
                }
                24 => bgr(&row[x * 3..]),
                32 => bgr(&row[x * 4..]),
                _ => {
                    let bit = x * usize::from(bpp);
                    let index =
                        (row[bit / 8] >> (8 - usize::from(bpp) - bit % 8)) & (u8::MAX >> (8 - bpp));
                    let start = usize::from(index) * 4;
                    bgr(palette.get(start..start + 4)?)
                }
            };
            let alpha = if has_alpha {
                row[x * 4 + 3]
            } else if mask_stride != 0 && mask[y * mask_stride + x / 8] & (0x80 >> (x % 8)) != 0 {
                0
            } else {
                255
            };
            pixels.push(u32::from(alpha) << 24 | rgb);
        }
    }
    Some(Icon {
        width,
        height,
        pixels,
    })
}

fn stride(len: usize, row: usize, height: usize) -> Option<usize> {
    // RAIL icons use DIB rows. Accept packed rows and omitted padding on the last row.
    let aligned = (row + 3) & !3;
    if len == row * height {
        Some(row)
    } else if ((aligned * (height - 1) + row)..=(aligned * height)).contains(&len) {
        Some(aligned)
    } else {
        None
    }
}

fn bgr(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0])
}

fn read_u16(data: &mut &[u8]) -> Option<u16> {
    let value = u16::from_le_bytes(data.get(..2)?.try_into().ok()?);
    *data = &data[2..];
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_bottom_up_padded_color_and_mask_and_rejects_truncation() {
        let data = [
            24, 2, 0, 2, 0, 8, 0, 16, 0, // size, mask length, color length
            0, 0, 0, 0, 0x40, 0, 0, 0, // mask in bottom-up order
            0x77, 0x66, 0x55, 0xaa, 0x99, 0x88, 0, 0, // bottom row
            0x33, 0x22, 0x11, 0x66, 0x55, 0x44, 0, 0, // top row
        ];
        assert_eq!(
            decode(&data).unwrap().pixels,
            [0xff112233, 0x00445566, 0xff556677, 0xff8899aa]
        );
        for n in 0..data.len() {
            assert!(decode(&data[..n]).is_none());
        }
    }

    #[test]
    fn decodes_indexed_rgb555_and_bgra_icons() {
        let indexed = [
            4, 2, 0, 1, 0, 8, 0, 0, 0, 1, 0, // one palette row
            0, 0, 0xff, 0, 0, 0xff, 0, 0, 0x10,
        ];
        let rgb555 = [16, 1, 0, 1, 0, 0, 0, 2, 0, 0, 0x7c];
        let bgra = [32, 2, 0, 1, 0, 0, 0, 8, 0, 1, 2, 3, 0, 4, 5, 6, 128];
        assert_eq!(decode(&indexed).unwrap().pixels, [0xff00ff00, 0xffff0000]);
        assert_eq!(decode(&rgb555).unwrap().pixels, [0xffff0000]);
        assert_eq!(decode(&bgra).unwrap().pixels, [0x00030201, 0x80060504]);
    }
}
