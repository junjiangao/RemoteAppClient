use crate::native_rdp::invalid;
use std::io;

const OWNER: u32 = 0x0000_0002;
const TITLE: u32 = 0x0000_0004;
const STYLES: u32 = 0x0000_0008;
const SHOW: u32 = 0x0000_0010;
const MARGINS_X: u32 = 0x0000_0080;
const SHAPE: u32 = 0x0000_0100;
const VISIBILITY: u32 = 0x0000_0200;
const SIZE: u32 = 0x0000_0400;
const ORIGIN: u32 = 0x0000_0800;
const VISIBLE_ORIGIN: u32 = 0x0000_1000;
const CLIENT_ORIGIN: u32 = 0x0000_4000;
const CLIENT_DELTA: u32 = 0x0000_8000;
const CLIENT_SIZE: u32 = 0x0001_0000;
const RENDER_PLUGIN: u32 = 0x0002_0000;
const ROOT_PARENT: u32 = 0x0004_0000;
const ENFORCE_SERVER_Z_ORDER: u32 = 0x0008_0000;
const OVERLAY_REMOVED: u32 = 0x0020_0000;
const OVERLAY_DESCRIPTION: u32 = 0x0040_0000;
const TASKBAR_BUTTON: u32 = 0x0080_0000;
const APP_BAR_STATE: u32 = 0x0000_0040;
const APP_BAR_EDGE: u32 = 0x0000_0001;
const MARGINS_Y: u32 = 0x0800_0000;

const KNOWN_FIELDS: u32 = OWNER
    | TITLE
    | STYLES
    | SHOW
    | CLIENT_ORIGIN
    | CLIENT_SIZE
    | MARGINS_X
    | MARGINS_Y
    | RENDER_PLUGIN
    | ROOT_PARENT
    | ORIGIN
    | CLIENT_DELTA
    | SIZE
    | SHAPE
    | VISIBLE_ORIGIN
    | VISIBILITY
    | OVERLAY_DESCRIPTION
    | OVERLAY_REMOVED
    | TASKBAR_BUTTON
    | ENFORCE_SERVER_Z_ORDER
    | APP_BAR_STATE
    | APP_BAR_EDGE;

type Point = (i32, i32);
type Extent = (u32, u32);
type Region = Vec<[u16; 4]>;

#[derive(Default, PartialEq, Eq)]
pub(super) struct Geometry {
    styles: Option<(u32, u32)>,
    show: Option<u8>,
    client_origin: Option<Point>,
    client_size: Option<Extent>,
    margins_x: Option<(u32, u32)>,
    margins_y: Option<(u32, u32)>,
    origin: Option<Point>,
    client_delta: Option<Point>,
    size: Option<Extent>,
    shape: Option<Region>,
    visible_origin: Option<Point>,
    visible: Option<Region>,
}

impl Geometry {
    pub fn read(flags: u32, data: &[u8]) -> io::Result<Option<Self>> {
        if flags & !KNOWN_FIELDS != 0 {
            return Ok(None); // The layout of an order with an unknown field is ambiguous.
        }
        let mut reader = Reader(data);
        macro_rules! field {
            ($flag:ident, $read:expr) => {
                if flags & $flag != 0 {
                    Some($read?)
                } else {
                    None
                }
            };
        }
        // [MS-RDPERP] 2.2.1.3.1.2.1 lays fields out in this order, independent of flag value.
        field!(OWNER, reader.fixed::<4>());
        let styles = field!(STYLES, reader.extent());
        let show = field!(SHOW, reader.fixed::<1>()).map(|bytes| bytes[0]);
        field!(TITLE, reader.skip_string());
        let client_origin = field!(CLIENT_ORIGIN, reader.point());
        let client_size = field!(CLIENT_SIZE, reader.extent());
        let margins_x = field!(MARGINS_X, reader.extent());
        let margins_y = field!(MARGINS_Y, reader.extent());
        field!(RENDER_PLUGIN, reader.fixed::<1>());
        field!(ROOT_PARENT, reader.fixed::<4>());
        let origin = field!(ORIGIN, reader.point());
        let client_delta = field!(CLIENT_DELTA, reader.point());
        let size = field!(SIZE, reader.extent());
        let shape = field!(SHAPE, reader.region());
        let visible_origin = field!(VISIBLE_ORIGIN, reader.point());
        let visible = field!(VISIBILITY, reader.region());
        field!(OVERLAY_DESCRIPTION, reader.skip_string());
        field!(TASKBAR_BUTTON, reader.fixed::<1>());
        field!(ENFORCE_SERVER_Z_ORDER, reader.fixed::<1>());
        field!(APP_BAR_STATE, reader.fixed::<1>());
        field!(APP_BAR_EDGE, reader.fixed::<1>());
        if !reader.0.is_empty() {
            return Err(invalid("trailing bytes in RAIL window information"));
        }
        Ok(Some(Self {
            styles,
            show,
            client_origin,
            client_size,
            margins_x,
            margins_y,
            origin,
            client_delta,
            size,
            shape,
            visible_origin,
            visible,
        }))
    }

    pub fn apply(&mut self, update: Self) -> bool {
        let mut changed = false;
        macro_rules! apply {
            ($($field:ident),* $(,)?) => {
                $(if let Some(value) = update.$field {
                    changed |= self.$field.as_ref() != Some(&value);
                    self.$field = Some(value);
                })*
            };
        }
        apply!(
            styles,
            show,
            client_origin,
            client_size,
            margins_x,
            margins_y,
            origin,
            client_delta,
            size,
            shape,
            visible_origin,
            visible,
        );
        changed
    }

    pub fn trace(&self, id: u32) {
        let sample = |region: &Option<Region>| {
            region.as_ref().map(|rects| {
                (
                    rects.len(),
                    rects.iter().take(4).copied().collect::<Vec<_>>(),
                )
            })
        };
        eprintln!(
            "RAIL window {:#x} geometry origin={:?} size={:?} show={:?} style={:x?} client_origin={:?} client_size={:?} client_delta={:?} resize_margins={:?}/{:?} visible_origin={:?} shape={:?} visibility={:?}",
            id, self.origin, self.size, self.show, self.styles, self.client_origin, self.client_size,
            self.client_delta, self.margins_x, self.margins_y, self.visible_origin,
            sample(&self.shape), sample(&self.visible),
        );
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, size: usize) -> io::Result<&'a [u8]> {
        let bytes = self
            .0
            .get(..size)
            .ok_or_else(|| invalid("truncated RAIL window information"))?;
        self.0 = &self.0[size..];
        Ok(bytes)
    }

    fn fixed<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        Ok(self.take(N)?.try_into().expect("fixed field length"))
    }

    fn point(&mut self) -> io::Result<Point> {
        Ok((
            i32::from_le_bytes(self.fixed()?),
            i32::from_le_bytes(self.fixed()?),
        ))
    }

    fn extent(&mut self) -> io::Result<Extent> {
        Ok((
            u32::from_le_bytes(self.fixed()?),
            u32::from_le_bytes(self.fixed()?),
        ))
    }

    fn skip_string(&mut self) -> io::Result<()> {
        let size = usize::from(u16::from_le_bytes(self.fixed()?));
        if size % 2 != 0 {
            return Err(invalid("odd UTF-16 byte count in RAIL window information"));
        }
        self.take(size)?;
        Ok(())
    }

    fn region(&mut self) -> io::Result<Region> {
        let count = usize::from(u16::from_le_bytes(self.fixed()?));
        let bytes = self.take(count * 8)?;
        Ok(bytes
            .chunks_exact(8)
            .map(|r| {
                [
                    u16::from_le_bytes([r[0], r[1]]),
                    u16::from_le_bytes([r[2], r[3]]),
                    u16::from_le_bytes([r[4], r[5]]),
                    u16::from_le_bytes([r[6], r[7]]),
                ]
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_signed_window_positions_and_distinguishes_empty_visibility() {
        let mut data = Vec::new();
        for value in [-400i32, 200, 800, 600, -396, 204] {
            data.extend(value.to_le_bytes());
        }
        for value in [1u16, 2, 3, 700, 500] {
            data.extend(value.to_le_bytes());
        }
        let flags = ORIGIN | SIZE | VISIBLE_ORIGIN | VISIBILITY;
        let mut geometry = Geometry::default();
        assert!(geometry.apply(Geometry::read(flags, &data).unwrap().unwrap()));
        assert_eq!(geometry.origin, Some((-400, 200)));
        assert_eq!(geometry.size, Some((800, 600)));
        assert_eq!(geometry.visible_origin, Some((-396, 204)));
        assert_eq!(geometry.visible, Some(vec![[2, 3, 700, 500]]));
        assert!(Geometry::read(flags, &data[..data.len() - 1]).is_err());
        assert!(geometry.apply(Geometry::read(VISIBILITY, &[0, 0]).unwrap().unwrap()));
        assert_eq!(geometry.visible, Some(vec![]));
        assert_eq!(geometry.origin, Some((-400, 200)));
        assert!(!geometry.apply(Geometry::read(VISIBILITY, &[0, 0]).unwrap().unwrap()));
    }
}
