use super::invalid;
use std::io;

pub fn take<'a>(bytes: &mut &'a [u8], count: usize) -> io::Result<&'a [u8]> {
    let value = bytes
        .get(..count)
        .ok_or_else(|| invalid("truncated RDP bitmap data"))?;
    *bytes = &bytes[count..];
    Ok(value)
}

#[derive(Default)]
pub struct Bitmap {
    /// Opaque 0x00RRGGBB pixels in wire row order, bottom row first.
    pub pixels: Vec<u32>,
    plane: Vec<u8>,
}

impl Bitmap {
    pub fn decode(
        &mut self,
        data: &[u8],
        width: usize,
        height: usize,
        bpp: u16,
        flags: u16,
    ) -> io::Result<()> {
        if width == 0 || height == 0 || width > 8192 || height > 8192 || width * height > 4_194_304
        {
            return Err(invalid("RDP bitmap exceeds the supported tile size"));
        }
        let bytes_per_pixel = match bpp {
            15 | 16 => 2,
            24 => 3,
            32 => 4,
            _ => return Err(invalid(format!("unsupported RDP bitmap depth {}", bpp))),
        };
        self.pixels.clear();
        match flags {
            0 | 0x0400 => {
                let row_bytes = width * bytes_per_pixel;
                let stride = (row_bytes + 3) & !3;
                if data.len() != stride * height {
                    return Err(invalid("invalid uncompressed RDP bitmap stride or size"));
                }
                for row in data.chunks_exact(stride) {
                    self.pixels
                        .extend(row[..row_bytes].chunks_exact(bytes_per_pixel).map(pixel));
                }
            }
            0x0001 | 0x0401 => {
                let mut data = data;
                if flags == 1 {
                    let header = take(&mut data, 8)?;
                    if header[..2] != [0, 0]
                        || usize::from(u16::from_le_bytes([header[2], header[3]])) != data.len()
                    {
                        return Err(invalid("invalid RDP bitmap compression header"));
                    }
                }
                if bpp == 32 {
                    return self.planar(data, width, height);
                }
                self.interleaved(data, width, height, bpp, bytes_per_pixel)?;
            }
            _ => return Err(invalid("invalid RDP bitmap compression flags")),
        }
        if bytes_per_pixel == 2 {
            for color in &mut self.pixels {
                let blue = *color & 31;
                let (red, green) = if bpp == 15 {
                    ((*color >> 10) & 31, expand5((*color >> 5) & 31))
                } else {
                    let green = (*color >> 5) & 63;
                    ((*color >> 11) & 31, (green << 2) | (green >> 4))
                };
                *color = (expand5(red) << 16) | (green << 8) | expand5(blue);
            }
        }
        Ok(())
    }

    fn interleaved(
        &mut self,
        mut data: &[u8],
        width: usize,
        height: usize,
        bpp: u16,
        bytes_per_pixel: usize,
    ) -> io::Result<()> {
        let white = (1u32 << bpp) - 1;
        let mut foreground = white;
        let mut previous_background = false;
        let mut first_line = true;
        let end = width * height;
        let pixels = &mut self.pixels;
        while !data.is_empty() {
            if first_line && pixels.len() >= width {
                first_line = false;
                previous_background = false;
            }
            let header = take(&mut data, 1)?[0];
            // Regular, lite and extended headers share the same drawing operations.
            let (code, count) = match header {
                0x00..=0xbf => {
                    let code = header >> 5;
                    let count = run_length(&mut data, header & 31, 32, code == 2)?;
                    (code, count)
                }
                0xc0..=0xef => {
                    let code = (header >> 4) - 6;
                    let count = run_length(&mut data, header & 15, 16, code == 7)?;
                    (code, count)
                }
                0xf0..=0xf8 => {
                    let count = take(&mut data, 2)?;
                    (
                        header & 15,
                        usize::from(u16::from_le_bytes([count[0], count[1]])),
                    )
                }
                0xf9 | 0xfa => (header & 15, 8),
                0xfd | 0xfe => (header & 15, 1),
                _ => return Err(invalid("unknown Interleaved RLE bitmap order")),
            };
            let length = if code == 8 { count * 2 } else { count };
            if length == 0 || length > end - pixels.len() {
                return Err(invalid("Interleaved RLE order exceeds the bitmap"));
            }
            if matches!(code, 6 | 7) {
                foreground = pixel(take(&mut data, bytes_per_pixel)?);
            }
            match code {
                0 | 1 | 2 | 6 | 7 | 9 | 10 => {
                    let special = match code {
                        9 => [0x03],
                        _ => [0x05],
                    };
                    let mask = match code {
                        2 | 7 => take(&mut data, (count + 7) / 8)?,
                        9 | 10 => &special,
                        _ => &[],
                    };
                    for index in 0..count {
                        let background = if first_line {
                            0
                        } else {
                            pixels[pixels.len() - width]
                        };
                        let selected = match code {
                            0 => previous_background && index == 0,
                            1 | 6 => true,
                            _ => mask[index / 8] & (1 << (index % 8)) != 0,
                        };
                        pixels.push(if selected {
                            background ^ foreground
                        } else {
                            background
                        });
                    }
                }
                3 => {
                    let color = pixel(take(&mut data, bytes_per_pixel)?);
                    pixels.resize(pixels.len() + count, color);
                }
                4 => pixels.extend(
                    take(&mut data, count * bytes_per_pixel)?
                        .chunks_exact(bytes_per_pixel)
                        .map(pixel),
                ),
                8 => {
                    let first = pixel(take(&mut data, bytes_per_pixel)?);
                    let second = pixel(take(&mut data, bytes_per_pixel)?);
                    for _ in 0..count {
                        pixels.extend([first, second]);
                    }
                }
                13 => pixels.push(white),
                14 => pixels.push(0),
                _ => return Err(invalid("unknown Interleaved RLE bitmap order")),
            }
            previous_background = code == 0;
        }
        if pixels.len() != end {
            return Err(invalid("incomplete Interleaved RLE bitmap"));
        }
        Ok(())
    }

    fn planar(&mut self, mut data: &[u8], width: usize, height: usize) -> io::Result<()> {
        let header = take(&mut data, 1)?[0];
        if header & 0x0f != 0 {
            return Err(invalid("unexpected lossy RDP planar bitmap"));
        }
        let compressed = header & 0x10 != 0;
        let size = width * height;
        self.pixels.resize(size, 0);
        let has_alpha = header & 0x20 == 0;
        for shift in [24, 16, 8, 0].into_iter().skip(usize::from(!has_alpha)) {
            let plane = if compressed {
                decode_plane(&mut data, width, height, &mut self.plane)?;
                self.plane.as_slice()
            } else {
                take(&mut data, size)?
            };
            // The desktop is opaque. Consume alpha for framing but do not blend it.
            if shift != 24 {
                for (pixel, channel) in self.pixels.iter_mut().zip(plane) {
                    *pixel |= u32::from(*channel) << shift;
                }
            }
        }
        if !(data.is_empty() || (!compressed && data.len() == 1)) {
            return Err(invalid("trailing data in RDP planar bitmap"));
        }
        Ok(())
    }
}

fn decode_plane(
    data: &mut &[u8],
    width: usize,
    height: usize,
    plane: &mut Vec<u8>,
) -> io::Result<()> {
    plane.clear();
    for row in 0..height {
        let mut value = 0u8;
        let mut remaining = width;
        while remaining > 0 {
            let control = take(data, 1)?[0];
            let (raw, run) = match (usize::from(control >> 4), usize::from(control & 15)) {
                (raw, 1) => (0, raw + 16),
                (raw, 2) => (0, raw + 32),
                lengths => lengths,
            };
            if raw + run == 0 || raw + run > remaining {
                return Err(invalid("invalid run in RDP planar scanline"));
            }
            for byte in take(data, raw)?
                .iter()
                .copied()
                .map(Some)
                .chain(std::iter::repeat(None).take(run))
            {
                value = byte.unwrap_or(value);
                let decoded = if row == 0 {
                    value
                } else {
                    let delta = (value >> 1) ^ 0u8.wrapping_sub(value & 1);
                    plane[plane.len() - width].wrapping_add(delta)
                };
                plane.push(decoded);
            }
            remaining -= raw + run;
        }
    }
    Ok(())
}

fn run_length(data: &mut &[u8], field: u8, base: usize, mask: bool) -> io::Result<usize> {
    let count = usize::from(field);
    match (count, mask) {
        (0, true) => Ok(usize::from(take(data, 1)?[0]) + 1),
        (0, false) => Ok(usize::from(take(data, 1)?[0]) + base),
        (count, true) => Ok(count * 8),
        (count, false) => Ok(count),
    }
}

fn pixel(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes.get(2).copied().unwrap_or(0), 0])
}

fn expand5(value: u32) -> u32 {
    (value << 3) | (value >> 2)
}

#[cfg(test)]
mod tests {
    use super::Bitmap;

    #[test]
    fn decodes_rgb565_background_runs_and_rejects_overruns() {
        let mut bitmap = Bitmap::default();
        let data = [0x84, 0, 0xf8, 0xe0, 0x07, 0x1f, 0, 0xff, 0xff, 4, 2, 2];
        bitmap.decode(&data, 4, 3, 16, 0x0401).unwrap();
        assert_eq!(
            bitmap.pixels,
            [
                0xff0000, 0x00ff00, 0x0000ff, 0xffffff, 0xff0000, 0x00ff00, 0x0000ff, 0xffffff,
                0x00ffff, 0x00ff00, 0xffff00, 0xffffff,
            ]
        );
        assert!(bitmap.decode(&data, 4, 2, 16, 0x0401).is_err());
        assert!(bitmap.decode(&data[..11], 4, 3, 16, 0x0401).is_err());
    }

    #[test]
    fn decodes_planar_scanline_deltas() {
        let mut bitmap = Bitmap::default();
        let data = [
            0x30, 0x13, 10, 0x13, 4, 0x13, 42, 0x13, 1, 0x13, 140, 0x13, 0,
        ];
        bitmap.decode(&data, 4, 2, 32, 0x0401).unwrap();
        assert_eq!(
            bitmap.pixels,
            [0x0a2a8c, 0x0a2a8c, 0x0a2a8c, 0x0a2a8c, 0x0c298c, 0x0c298c, 0x0c298c, 0x0c298c,]
        );
        assert!(bitmap.decode(&data, 3, 2, 32, 0x0401).is_err());
    }
}
