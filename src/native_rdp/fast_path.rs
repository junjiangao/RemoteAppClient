use super::invalid;
use std::io;

pub struct Update<'a> {
    pub kind: u8,
    pub fragment: u8,
    pub compressed: bool,
    pub data: &'a [u8],
}

pub fn take<'a>(packet: &mut &'a [u8]) -> io::Result<Update<'a>> {
    let header = packet[0];
    let (offset, compressed) = match header >> 6 {
        0 => (1, false),
        2 => (2, packet.get(1).map_or(false, |flags| flags & 0x20 != 0)),
        _ => return Err(invalid("invalid fast-path compression field")),
    };
    let size = packet
        .get(offset..offset + 2)
        .ok_or_else(|| invalid("truncated fast-path update header"))?;
    let end = offset + 2 + usize::from(u16::from_le_bytes([size[0], size[1]]));
    let data = packet
        .get(offset + 2..end)
        .ok_or_else(|| invalid("invalid fast-path update length"))?;
    *packet = &packet[end..];
    Ok(Update {
        kind: header & 0x0f,
        fragment: (header >> 4) & 3,
        compressed,
        data,
    })
}
