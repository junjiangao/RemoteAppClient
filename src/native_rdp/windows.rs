mod geometry;

use super::{fast_path, invalid};
pub use geometry::Geometry;
use std::collections::BTreeMap;
use std::io;

const WINDOW_ORDER: u8 = (0x0b << 2) | 0x02;
const TYPE_WINDOW: u32 = 0x0100_0000;
const NEW: u32 = 0x1000_0000;
const DELETED: u32 = 0x2000_0000;
const ICON: u32 = 0x4000_0000;
const CACHED_ICON: u32 = 0x8000_0000;

#[derive(Default)]
struct Window {
    close_requested: bool,
    geometry: Geometry,
    revision: u64,
}

#[derive(Default)]
pub struct Windows {
    open: BTreeMap<u32, Window>,
    fragments: Option<Vec<u8>>,
    trace_geometry: bool,
    revision: u64,
}

impl Windows {
    pub fn new(trace_geometry: bool) -> Self {
        Self {
            trace_geometry,
            ..Self::default()
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn geometries(&self) -> impl Iterator<Item = (u32, u64, &Geometry, bool)> {
        self.open.iter().map(|(&id, window)| {
            (
                id,
                window.revision,
                &window.geometry,
                window.close_requested,
            )
        })
    }

    pub fn receive(&mut self, packet: &[u8]) -> io::Result<()> {
        // A slow-path Share Data PDU with an uncompressed Orders Update.
        if packet.len() < 20
            || packet[2] != 0x17
            || packet[14..16] != [2, 0]
            || packet[18..20] != [0, 0]
        {
            return Ok(());
        }
        if packet.len() < 26
            || usize::from(u16::from_le_bytes([packet[0], packet[1]])) != packet.len()
        {
            return Err(invalid("invalid RDP Orders Update length"));
        }
        let count = u16::from_le_bytes([packet[22], packet[23]]);
        self.receive_orders(count, &packet[26..])
    }

    pub fn receive_fast_path(&mut self, mut packet: &[u8]) -> io::Result<()> {
        while !packet.is_empty() {
            let update = fast_path::take(&mut packet)?;
            if update.kind == 0 {
                if update.compressed {
                    return Err(invalid("unexpected compressed fast-path orders"));
                }
                self.receive_order_fragment(update.fragment, update.data)?;
            }
        }
        Ok(())
    }

    fn receive_order_fragment(&mut self, fragment: u8, data: &[u8]) -> io::Result<()> {
        // SINGLE, LAST, FIRST, NEXT as defined by TS_FP_UPDATE.
        match (fragment, self.fragments.as_mut()) {
            (0, None) => self.receive_fast_orders(data),
            (2, None) => {
                self.fragments = Some(data.to_vec());
                Ok(())
            }
            (1 | 3, Some(buffer)) if buffer.len() + data.len() <= 65535 => {
                buffer.extend_from_slice(data);
                if fragment == 1 {
                    let orders = std::mem::take(buffer);
                    self.fragments = None;
                    self.receive_fast_orders(&orders)?;
                }
                Ok(())
            }
            _ => Err(invalid(
                "invalid sequence or size of fast-path order fragments",
            )),
        }
    }

    fn receive_fast_orders(&mut self, data: &[u8]) -> io::Result<()> {
        if data.len() < 2 {
            return Err(invalid("missing fast-path orders count"));
        }
        self.receive_orders(u16::from_le_bytes([data[0], data[1]]), &data[2..])
    }

    fn receive_orders(&mut self, count: u16, mut orders: &[u8]) -> io::Result<()> {
        for _ in 0..count {
            let control = *orders
                .first()
                .ok_or_else(|| invalid("truncated drawing order"))?;
            if control != WINDOW_ORDER {
                // Ordinary drawing orders require a graphics decoder to locate the next order.
                return Ok(());
            }
            if orders.len() < 7 {
                return Err(invalid("truncated RAIL window order"));
            }
            let length = usize::from(u16::from_le_bytes([orders[1], orders[2]]));
            if !(7..=orders.len()).contains(&length) {
                return Err(invalid("invalid RAIL window order length"));
            }
            self.receive_order(&orders[..length])?;
            orders = &orders[length..];
        }
        if !orders.is_empty() {
            return Err(invalid("trailing data after RAIL window orders"));
        }
        Ok(())
    }

    fn receive_order(&mut self, order: &[u8]) -> io::Result<()> {
        let flags = u32::from_le_bytes([order[3], order[4], order[5], order[6]]);
        if flags & TYPE_WINDOW == 0 {
            return Ok(()); // Desktop and notification-icon orders use the same header.
        }
        if order.len() < 11 {
            return Err(invalid("missing RAIL window ID"));
        }
        let id = u32::from_le_bytes([order[7], order[8], order[9], order[10]]);
        match flags & (NEW | DELETED) {
            DELETED if order.len() == 11 => {
                if self.open.remove(&id).is_some() {
                    self.revision = self.revision.wrapping_add(1);
                    println!("RAIL window {:#x} deleted", id);
                }
                return Ok(());
            }
            0 | NEW => {}
            _ => return Err(invalid("invalid RAIL window lifecycle flags")),
        }
        if flags & (ICON | CACHED_ICON) != 0 {
            return Ok(());
        }
        let exists = self.open.contains_key(&id);
        if !exists && flags & NEW == 0 {
            return Ok(());
        }
        if !exists && self.open.len() >= 4096 {
            return Err(invalid("too many remote windows"));
        }
        let geometry = Geometry::read(flags & !(TYPE_WINDOW | NEW), &order[11..])?;
        let window = self.open.entry(id).or_default();
        if !exists {
            println!("RAIL window {:#x} created", id);
        }
        if let Some(geometry) = geometry {
            if window.geometry.apply(geometry) {
                self.revision = self.revision.wrapping_add(1);
                window.revision = self.revision;
                if self.trace_geometry {
                    window.geometry.trace(id);
                }
            }
        }
        Ok(())
    }

    pub fn mark_close(&mut self, id: u32) -> bool {
        match self.open.get_mut(&id) {
            Some(window) if !window.close_requested => {
                window.close_requested = true;
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Windows, DELETED, NEW, TYPE_WINDOW, WINDOW_ORDER};

    fn window_order(flags: u32, id: u32) -> Vec<u8> {
        let mut order = vec![WINDOW_ORDER, 11, 0];
        order.extend_from_slice(&(flags | TYPE_WINDOW).to_le_bytes());
        order.extend_from_slice(&id.to_le_bytes());
        order
    }

    #[test]
    fn deleting_one_window_preserves_other_windows() {
        let mut windows = Windows::default();
        windows.receive_order(&window_order(NEW, 50)).unwrap();
        windows.receive_order(&window_order(NEW, 51)).unwrap();
        assert!(windows.mark_close(50));
        assert!(!windows.mark_close(50));
        windows.receive_order(&window_order(DELETED, 50)).unwrap();
        assert!(!windows.mark_close(50));
        assert!(windows.mark_close(51));
        assert!(windows
            .receive_order(&window_order(NEW | DELETED, 52))
            .is_err());
    }

    #[test]
    fn receives_fragmented_fast_path_window_orders() {
        let mut windows = Windows::default();
        let mut first = vec![0x20, 5, 0, 1, 0];
        let order = window_order(NEW, 75);
        first.extend_from_slice(&order[..3]);
        let mut last = vec![0x10, 8, 0];
        last.extend_from_slice(&order[3..]);
        assert!(windows.receive_fast_path(&last).is_err());
        windows.receive_fast_path(&first).unwrap();
        windows.receive_fast_path(&last).unwrap();
        assert!(windows.mark_close(75));
    }
}
