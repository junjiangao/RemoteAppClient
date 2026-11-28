use crate::native_rdp::{
    graphics::{Rect, Viewport},
    invalid,
};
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
pub struct Geometry {
    owner: Option<u32>,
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
    title: Option<String>,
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
        let owner = field!(OWNER, reader.fixed::<4>()).map(u32::from_le_bytes);
        let styles = field!(STYLES, reader.extent());
        let show = field!(SHOW, reader.fixed::<1>()).map(|bytes| bytes[0]);
        let title = field!(TITLE, reader.title());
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
            owner,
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
            title,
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
            owner,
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
            title,
        );
        changed
    }

    pub fn viewport(&self) -> Option<Viewport> {
        if self.show == Some(0) {
            return None;
        }
        let (x, y) = self.origin?;
        let (width, height) = self.size?;
        if !(1..=8192).contains(&width) || !(1..=8192).contains(&height) {
            return None;
        }
        Some(Viewport {
            x,
            y,
            width: width as u16,
            height: height as u16,
        })
    }

    pub fn title_text(&self) -> Option<&str> {
        self.title.as_deref().filter(|value| !value.is_empty())
    }

    pub fn skip_taskbar(&self) -> bool {
        const TOOL_WINDOW: u32 = 0x0000_0080;
        const APP_WINDOW: u32 = 0x0004_0000;
        let extended = self.styles.map_or(0, |(_, extended)| extended);
        extended & APP_WINDOW == 0 && (extended & TOOL_WINDOW != 0 || self.owner.unwrap_or(0) != 0)
    }

    pub fn minimized(&self) -> bool {
        self.show == Some(2)
    }

    pub fn regions(&self, viewport: Viewport, desktop: Rect) -> Vec<Rect> {
        let bounds = match viewport.framebuffer_rect().intersect(desktop) {
            Some(bounds) => bounds,
            None => return Vec::new(),
        };
        let region = self
            .visible
            .as_ref()
            .or_else(|| self.shape.as_ref().filter(|shape| !shape.is_empty()));
        let (x, y) = if self.visible.is_some() {
            self.visible_origin.unwrap_or((viewport.x, viewport.y))
        } else {
            (viewport.x, viewport.y)
        };
        match region {
            None => vec![bounds],
            Some(rects) => rects
                .iter()
                .filter_map(|rect| {
                    let position = |offset: i32, relative: u16| {
                        (i64::from(offset) + i64::from(relative)).max(0) as usize
                    };
                    bounds.intersect(Rect {
                        left: position(x, rect[0]),
                        top: position(y, rect[1]),
                        right: position(x, rect[2]),
                        bottom: position(y, rect[3]),
                    })
                })
                .collect(),
        }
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

pub(super) struct Reader<'a>(pub(super) &'a [u8]);

impl<'a> Reader<'a> {
    pub(super) fn take(&mut self, size: usize) -> io::Result<&'a [u8]> {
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

    fn string_bytes(&mut self) -> io::Result<&'a [u8]> {
        let size = usize::from(u16::from_le_bytes(self.fixed()?));
        if size % 2 != 0 {
            return Err(invalid("odd UTF-16 byte count in RAIL window information"));
        }
        self.take(size)
    }

    pub(super) fn skip_string(&mut self) -> io::Result<()> {
        self.string_bytes()?;
        Ok(())
    }

    fn title(&mut self) -> io::Result<String> {
        let bytes = self.string_bytes()?;
        if bytes.len() > 520 {
            return Err(invalid("RAIL window title exceeds 520 UTF-16 bytes"));
        }
        let value = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]));
        Ok(char::decode_utf16(value)
            .map(|character| character.unwrap_or(char::REPLACEMENT_CHARACTER))
            .filter(|character| !character.is_control())
            .collect())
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

    #[test]
    fn clips_visibility_using_its_own_origin_and_the_framebuffer() {
        let mut geometry = Geometry {
            origin: Some((-8, 7)),
            size: Some((20, 18)),
            visible_origin: Some((-2, 10)),
            visible: Some(vec![[0, 0, 16, 12]]),
            shape: Some(vec![[0, 0, 20, 18]]),
            ..Geometry::default()
        };
        let desktop = Rect {
            left: 0,
            top: 0,
            right: 32,
            bottom: 32,
        };
        let window = geometry.viewport().unwrap();
        assert_eq!(
            geometry.regions(window, desktop),
            vec![Rect {
                left: 0,
                top: 10,
                right: 12,
                bottom: 22,
            }]
        );

        geometry.visible = Some(Vec::new());
        assert!(geometry.regions(window, desktop).is_empty());
        geometry.visible = None;
        assert_eq!(
            geometry.regions(window, desktop),
            vec![window.framebuffer_rect()]
        );
    }
}
