use super::{
    graphics::{Graphics, MAX_FAST_UPDATE},
    input::OPTIONAL_POINTER_FLAGS,
    mcs::{Incoming, Joined},
    rail,
};
use super::{invalid, ClientSettings};
use std::io::{self, Read, Write};
use std::net::IpAddr;

const SERVER_CHANNEL: u16 = 1002;
const DEMAND_ACTIVE: u16 = 0x11;
const CONFIRM_ACTIVE: u16 = 0x13;
const DEACTIVATE_ALL: u16 = 0x16;
const DATA_PDU: u16 = 0x17;

pub struct Display {
    pub share_id: u32,
    pub width: u16,
    pub height: u16,
    pub bpp: u16,
    pub input_flags: u16,
}

pub fn activate(
    stream: &mut (impl Read + Write),
    joined: &Joined,
    local_ip: IpAddr,
    rail: &mut rail::Client,
    settings: &ClientSettings,
    render: bool,
) -> io::Result<(Display, Option<Graphics>)> {
    let requires_rail = joined.rail_channel.is_some();
    joined.send_global(
        stream,
        &client_info(local_ip, requires_rail, settings.performance_flags),
    )?;
    check_license(&joined.receive_global(stream)?)?;
    let demand = joined.receive_global(stream)?;
    let (kind, source, demand) = share_control(&demand)?;
    if kind != DEMAND_ACTIVE || demand.len() < 12 {
        return Err(invalid("expected RDP Demand Active"));
    }
    let share_id = u32::from_le_bytes([demand[0], demand[1], demand[2], demand[3]]);
    let source_size = usize::from(u16::from_le_bytes([demand[4], demand[5]]));
    let set_size = usize::from(u16::from_le_bytes([demand[6], demand[7]]));
    if demand.len() != 12 + source_size + set_size || set_size < 4 {
        return Err(invalid("invalid Demand Active capability block length"));
    }
    let caps = &demand[8 + source_size..8 + source_size + set_size];
    let caps = capabilities(caps, requires_rail)?;
    let (bpp, width, height) = caps.bitmap;
    let icon_caches = match (requires_rail, render) {
        (true, true) => Some(rail.enable_icons(caps.icon_caches)),
        (true, false) => Some((0, 0)),
        _ => None,
    };
    let mut graphics = if render {
        let mut graphics = Graphics::new(width, height, bpp)?;
        if requires_rail {
            graphics.use_window_orders();
        }
        Some(graphics)
    } else {
        None
    };
    let confirm = confirm_active(
        share_id,
        caps.bitmap,
        icon_caches,
        settings.keyboard_layout,
        render,
    );
    joined.send_global(
        stream,
        &pack_share(CONFIRM_ACTIVE, joined.user_id, &confirm),
    )?;

    let [target_lo, target_hi] = source.to_le_bytes();
    send_data(stream, joined, share_id, 31, &[1, 0, target_lo, target_hi])?;
    send_data(stream, joined, share_id, 20, &[4, 0, 0, 0, 0, 0, 0, 0])?; // Cooperate
    send_data(stream, joined, share_id, 20, &[1, 0, 0, 0, 0, 0, 0, 0])?; // Request Control
    send_data(stream, joined, share_id, 39, &[0, 0, 0, 0, 3, 0, 50, 0])?; // Font List

    let mut synchronized = false;
    let mut cooperated = false;
    let mut granted = false;
    for _ in 0..32 {
        let (channel, packet) = match joined.receive_data(stream)? {
            Incoming::Channel(channel, packet) => (channel, packet),
            Incoming::FastPath(update) if requires_rail => {
                rail.fast_path(&update)?;
                if let Some(graphics) = &mut graphics {
                    graphics.fast_path(&update)?;
                }
                continue;
            }
            Incoming::FastPath(update) => {
                graphics
                    .as_mut()
                    .ok_or_else(|| invalid("unexpected fast-path update during activation"))?
                    .fast_path(&update)?;
                continue;
            }
        };
        if Some(channel) == joined.rail_channel {
            rail.push_chunk(&packet)?;
            continue;
        }
        if channel != joined.global_channel {
            return Err(invalid(format!(
                "unexpected MCS channel {} during activation",
                channel
            )));
        }
        let (kind, _, data) = share_control(&packet)?;
        if kind != DATA_PDU || data.len() < 12 || data[..4] != share_id.to_le_bytes() {
            return Err(invalid("unexpected share data during RDP finalization"));
        }
        if data[9] != 0 {
            return Err(invalid(
                "unexpected compressed share data during RDP finalization",
            ));
        }
        let body = &data[12..];
        match data[8] {
            2 if render || requires_rail => {
                if requires_rail {
                    rail.window_updates(&packet)?;
                }
                if let Some(graphics) = &mut graphics {
                    graphics.slow_path(body)?;
                }
            }
            31 if body.starts_with(&[1, 0]) && body.len() == 4 => synchronized = true,
            20 if body.starts_with(&[4, 0]) && body.len() == 8 => cooperated = true,
            20 if body.starts_with(&[2, 0]) && body.len() == 8 => granted = true,
            40 if body.len() >= 8 && synchronized && cooperated && granted => {
                if render && caps.refresh_rect {
                    let mut refresh = vec![1, 0, 0, 0];
                    for value in [0, 0, width - 1, height - 1] {
                        refresh.extend_from_slice(&value.to_le_bytes());
                    }
                    send_data(stream, joined, share_id, 33, &refresh)?;
                }
                return Ok((
                    Display {
                        share_id,
                        width,
                        height,
                        bpp,
                        input_flags: caps.input_flags,
                    },
                    graphics,
                ));
            }
            47 => server_error(body)?,
            20 | 31 | 40 => return Err(invalid("invalid RDP finalization sequence or PDU")),
            _ => {} // e.g. optional Set Keyboard Indicators
        }
    }
    Err(invalid("server did not finish RDP activation"))
}

pub fn update_desktop(mut packet: &[u8], share_id: u32, graphics: &mut Graphics) -> io::Result<()> {
    while !packet.is_empty() {
        if packet.len() < 6 {
            return Err(invalid("truncated desktop Share Control header"));
        }
        let length = usize::from(u16::from_le_bytes([packet[0], packet[1]]));
        if !(6..=packet.len()).contains(&length) {
            return Err(invalid("invalid desktop Share Control length"));
        }
        let (_, remaining) = packet.split_at(length);
        let (kind, _, data) = share_control(&packet[..length])?;
        packet = remaining;
        match kind {
            DEACTIVATE_ALL | DEMAND_ACTIVE => {
                return Err(invalid("desktop reactivation is not supported"))
            }
            DATA_PDU => {
                if data.len() < 12 || data[..4] != share_id.to_le_bytes() || data[9] != 0 {
                    return Err(invalid("invalid or bulk-compressed desktop Share Data PDU"));
                }
                match data[8] {
                    2 => graphics.slow_path(&data[12..])?,
                    47 => server_error(&data[12..])?,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn check_server_error(packet: &[u8]) -> io::Result<()> {
    if packet.get(2) != Some(&(DATA_PDU as u8)) || packet.get(14) != Some(&47) {
        return Ok(());
    }
    let (_, _, data) = share_control(packet)?;
    if data.len() != 16 || data[9] != 0 {
        return Err(invalid("invalid RDP Set Error Info header"));
    }
    server_error(&data[12..])
}

fn server_error(data: &[u8]) -> io::Result<()> {
    let bytes = <[u8; 4]>::try_from(data).map_err(|_| invalid("invalid RDP Set Error Info"))?;
    let code = u32::from_le_bytes(bytes);
    let reason = match code {
        0 => return Ok(()),
        1 | 0x0b => "server administrator disconnected the session",
        2 => "server administrator logged off the session",
        3 => "server idle session limit reached",
        4 => "server active session limit reached",
        5 => "server replaced the connection with another client",
        7 => "server denied the connection",
        9 => "server reported insufficient privileges",
        _ => "server reported a session error",
    };
    Err(invalid(format!("{} (RDP error {:#x})", reason, code)))
}

#[cfg(test)]
mod tests {
    use super::{check_server_error, pack_share, DATA_PDU};

    #[test]
    fn reports_server_session_limits() {
        let mut data = [0; 16];
        data[8] = 47;
        for (code, message) in [(3, "idle session limit"), (4, "active session limit")] {
            data[12] = code;
            let packet = pack_share(DATA_PDU, 1002, &data);
            let error = check_server_error(&packet).unwrap_err();
            assert!(error.to_string().contains(message));
        }
        assert!(check_server_error(&pack_share(DATA_PDU, 1002, &data[..9])).is_err());
    }
}

fn client_info(local_ip: IpAddr, rail: bool, performance_flags: u32) -> Vec<u8> {
    // SEC_INFO_PKT, CodePage, and INFO_MOUSE | INFO_DISABLECTRLALTDEL | INFO_UNICODE.
    let mut info = vec![0x40, 0, 0, 0, 0, 0, 0, 0, 0x13, 0, 0, 0];
    if rail {
        info[9] |= 0x80; // INFO_RAIL
    }
    // Five empty strings, each with a 16-bit length and a UTF-16 terminator.
    info.extend_from_slice(&[0; 20]);
    let family = if local_ip.is_ipv4() { 2u16 } else { 23u16 };
    let address: Vec<u8> = local_ip
        .to_string()
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    info.extend_from_slice(&family.to_le_bytes());
    info.extend_from_slice(&(address.len() as u16).to_le_bytes());
    info.extend(address);
    info.extend_from_slice(&[2, 0, 0, 0]); // empty client directory
    info.extend_from_slice(&[0; 172]); // UTC time zone
    info.extend_from_slice(&[0; 4]); // client session ID
    info.extend_from_slice(&performance_flags.to_le_bytes());
    info.extend_from_slice(&[0; 6]); // no reconnect cookie or reserved data
    info
}

fn check_license(packet: &[u8]) -> io::Result<()> {
    if packet.len() < 8 || packet[0] & 0x80 == 0 {
        return Err(invalid("expected RDP licensing response"));
    }
    if packet[4] != 0xff {
        return Err(invalid(
            "server requires an RDP licensing exchange beyond STATUS_VALID_CLIENT",
        ));
    }
    if packet.len() < 20
        || usize::from(u16::from_le_bytes([packet[6], packet[7]])) != packet.len() - 4
        || packet[8..16] != [7, 0, 0, 0, 2, 0, 0, 0]
    {
        return Err(invalid(
            "server licensing response did not confirm STATUS_VALID_CLIENT",
        ));
    }
    let blob_size = usize::from(u16::from_le_bytes([packet[18], packet[19]]));
    if blob_size != packet.len() - 20 {
        return Err(invalid("invalid RDP licensing error blob length"));
    }
    Ok(())
}

struct ServerCapabilities {
    bitmap: (u16, u16, u16),
    refresh_rect: bool,
    input_flags: u16,
    icon_caches: (u8, u16),
}

fn capabilities(mut caps: &[u8], requires_rail: bool) -> io::Result<ServerCapabilities> {
    let count = usize::from(u16::from_le_bytes([caps[0], caps[1]]));
    caps = &caps[4..];
    let mut bitmap = None;
    let mut refresh_rect = false;
    let mut input_flags = 0;
    let mut has_rail = false;
    let mut has_window_list = false;
    let mut icon_caches = (0, 0);
    for _ in 0..count {
        if caps.len() < 4 {
            return Err(invalid("truncated RDP capability header"));
        }
        let kind = u16::from_le_bytes([caps[0], caps[1]]);
        let size = usize::from(u16::from_le_bytes([caps[2], caps[3]]));
        if !(4..=caps.len()).contains(&size) {
            return Err(invalid("invalid RDP capability length"));
        }
        if kind == 1 && size == 24 {
            refresh_rect = caps[22] == 1;
        } else if kind == 2 {
            if bitmap.is_some() || size != 28 {
                return Err(invalid("invalid or duplicate RDP Bitmap capability"));
            }
            bitmap = Some((
                u16::from_le_bytes([caps[4], caps[5]]),
                u16::from_le_bytes([caps[12], caps[13]]),
                u16::from_le_bytes([caps[14], caps[15]]),
            ));
        } else if kind == 13 && size == 88 {
            input_flags = u16::from_le_bytes([caps[4], caps[5]]);
        } else if kind == 23 && size == 8 {
            has_rail = caps[4] & 1 != 0;
        } else if kind == 24 && size == 11 {
            has_window_list = caps[4..8] != [0; 4];
            icon_caches = (caps[8], u16::from_le_bytes([caps[9], caps[10]]));
        }
        caps = &caps[size..];
    }
    if !caps.is_empty() {
        return Err(invalid("trailing bytes in RDP capabilities"));
    }
    if requires_rail && !(has_rail && has_window_list) {
        return Err(invalid(
            "server did not advertise Remote Programs and Window List capabilities",
        ));
    }
    bitmap
        .filter(|(bpp, width, height)| {
            matches!(bpp, 8 | 15 | 16 | 24 | 32) && *width > 0 && *height > 0
        })
        .map(|bitmap| ServerCapabilities {
            bitmap,
            refresh_rect,
            input_flags,
            icon_caches,
        })
        .ok_or_else(|| invalid("Demand Active omitted valid RDP bitmap settings"))
}

fn pack_share(kind: u16, source: u16, body: &[u8]) -> Vec<u8> {
    let mut packet = ((body.len() + 6) as u16).to_le_bytes().to_vec();
    packet.extend_from_slice(&kind.to_le_bytes());
    packet.extend_from_slice(&source.to_le_bytes());
    packet.extend_from_slice(body);
    packet
}

fn share_control(packet: &[u8]) -> io::Result<(u16, u16, &[u8])> {
    if packet.len() < 6 || usize::from(u16::from_le_bytes([packet[0], packet[1]])) != packet.len() {
        return Err(invalid("invalid RDP Share Control packet length"));
    }
    let kind = u16::from_le_bytes([packet[2], packet[3]]);
    let source = u16::from_le_bytes([packet[4], packet[5]]);
    Ok((kind, source, &packet[6..]))
}

pub fn send_data(
    stream: &mut impl Write,
    joined: &Joined,
    share: u32,
    kind: u8,
    body: &[u8],
) -> io::Result<()> {
    let mut data = share.to_le_bytes().to_vec();
    data.extend_from_slice(&[0, 1]); // padding and STREAM_LOW
    data.extend_from_slice(&(body.len() as u16).to_le_bytes());
    data.extend_from_slice(&[kind, 0, 0, 0]); // no compression
    data.extend_from_slice(body);
    joined.send_global(stream, &pack_share(DATA_PDU, joined.user_id, &data))
}

fn confirm_active(
    share: u32,
    (bpp, width, height): (u16, u16, u16),
    icon_caches: Option<(u8, u16)>,
    keyboard_layout: u32,
    desktop: bool,
) -> Vec<u8> {
    let mut caps = Vec::new();
    let mut add = |kind: u16, data: &[u8]| {
        caps.extend_from_slice(&kind.to_le_bytes());
        caps.extend_from_slice(&((data.len() + 4) as u16).to_le_bytes());
        caps.extend_from_slice(data);
    };
    let mut general = [0; 20];
    general[0] = 4; // OSMAJORTYPE_UNIX
    general[5] = 2; // TS_CAPS_PROTOCOLVERSION
    if icon_caches.is_some() || desktop {
        general[10] = 1; // FASTPATH_OUTPUT_SUPPORTED
    }
    if desktop {
        general[11] = 4; // NO_BITMAP_COMPRESSION_HDR
    }
    add(1, &general);

    let mut bitmap = [0; 24];
    for (field, value) in bitmap
        .chunks_exact_mut(2)
        .zip([bpp, 1, 1, 1, width, height, 0, 0, 1, 0, 1, 0])
    {
        field.copy_from_slice(&value.to_le_bytes());
    }
    if desktop {
        bitmap[19] = 0x08; // DRAW_ALLOW_SKIP_ALPHA
    }
    add(2, &bitmap);

    let mut order = [0; 84];
    order[20..24].copy_from_slice(&[1, 0, 20, 0]); // desktop save granularity
    order[26] = 1; // maximum order level
    order[30] = 2; // NEGOTIATEORDERSUPPORT, with an empty order support mask
    add(3, &order);
    add(19, &[0; 36]); // no bitmap caches
    add(8, &[0; 6]); // no color pointer cache
    let mut input = [0; 84];
    let flags = 1 | if desktop { OPTIONAL_POINTER_FLAGS } else { 0 }; // INPUT_FLAG_SCANCODES
    input[..2].copy_from_slice(&flags.to_le_bytes());
    input[4..8].copy_from_slice(&keyboard_layout.to_le_bytes());
    input[8] = 4;
    input[16] = 12;
    add(13, &input);
    add(15, &[0; 4]); // no advanced brush support
    add(16, &[0; 48]); // no glyph cache
    add(20, &[0; 4]); // no virtual channel compression
    if let Some((caches, entries)) = icon_caches {
        add(23, &1u32.to_le_bytes()); // TS_RAIL_LEVEL_SUPPORTED
        let [lo, hi] = entries.to_le_bytes();
        add(24, &[1, 0, 0, 0, caches, lo, hi]); // Window List
    }
    if desktop {
        add(26, &MAX_FAST_UPDATE.to_le_bytes());
    }

    let mut data = share.to_le_bytes().to_vec();
    data.extend_from_slice(&SERVER_CHANNEL.to_le_bytes());
    data.extend_from_slice(&4u16.to_le_bytes()); // source descriptor size
    data.extend_from_slice(&((caps.len() + 4) as u16).to_le_bytes());
    data.extend_from_slice(b"RAC\0");
    let count = 9 + 2 * u8::from(icon_caches.is_some()) + u8::from(desktop);
    data.extend_from_slice(&[count, 0, 0, 0]); // capability count and padding
    data.extend(caps);
    data
}
