use super::{context, invalid, ClientSettings};
use std::io::{self, Read, Write};

const BASE_CHANNEL: u16 = 1001;
const T124_OID: [u8; 7] = [0, 5, 0, 0x14, 0x7c, 0, 1];

pub struct Joined {
    pub user_id: u16,
    pub global_channel: u16,
    pub rail_channel: Option<u16>,
}

pub enum Incoming {
    Channel(u16, Vec<u8>),
    FastPath(Vec<u8>),
}

pub fn disconnect(stream: &mut impl Write) -> io::Result<()> {
    // DisconnectProviderUltimatum, rn-user-requested (3).
    send(stream, &[0x21, 0x80])
}

pub fn connect(
    stream: &mut (impl Read + Write),
    security_protocol: u32,
    rail: bool,
    settings: &ClientSettings,
) -> io::Result<Joined> {
    send(stream, &connect_initial(security_protocol, rail, settings))?;
    let (global_channel, rail_channel) = read_connect_response(&receive(stream)?, rail)?;

    // Erect Domain Request with zero subHeight and subInterval, then Attach User Request.
    send(stream, &[0x04, 1, 0, 1, 0])?;
    send(stream, &[0x28])?;
    let attach = receive(stream)?;
    if attach.len() != 4 || attach[..2] != [0x2e, 0] {
        return Err(invalid("MCS Attach User Confirm did not assign a user ID"));
    }
    let initiator = [attach[2], attach[3]];
    let user_id = u16::from_be_bytes(initiator)
        .checked_add(BASE_CHANNEL)
        .ok_or_else(|| invalid("invalid MCS user ID"))?;
    if user_id == global_channel || rail_channel == Some(user_id) {
        return Err(invalid("MCS assigned duplicate channel IDs"));
    }
    for channel in [user_id, global_channel].into_iter().chain(rail_channel) {
        let [high, low] = channel.to_be_bytes();
        send(stream, &[0x38, initiator[0], initiator[1], high, low])?;
        let expected = [0x3e, 0, initiator[0], initiator[1], high, low, high, low];
        if receive(stream)? != expected {
            return Err(invalid(format!(
                "MCS Channel Join Confirm did not confirm channel {}",
                channel
            )));
        }
    }
    Ok(Joined {
        user_id,
        global_channel,
        rail_channel,
    })
}

fn connect_initial(security_protocol: u32, rail: bool, settings: &ClientSettings) -> Vec<u8> {
    // [MS-RDPBCGR] 2.2.1.3.2: client core data through serverSelectedProtocol.
    let mut core = Vec::new();
    core.extend_from_slice(&0x0008_0004u32.to_le_bytes()); // RDP 5.0 through 8.1
    for value in [settings.width, settings.height, 0xca01, 0xaa03] {
        core.extend_from_slice(&value.to_le_bytes());
    }
    core.extend_from_slice(&settings.keyboard_layout.to_le_bytes());
    core.extend_from_slice(&0u32.to_le_bytes()); // client build
    let name_offset = core.len();
    for unit in settings.hostname.encode_utf16() {
        core.extend_from_slice(&unit.to_le_bytes());
    }
    core.resize(name_offset + 32, 0); // NUL-terminated fixed-width UTF-16 client name
    for value in [4u32, 0, 12] {
        core.extend_from_slice(&value.to_le_bytes());
    }
    core.extend_from_slice(&[0; 64]); // IME file name
    core.extend_from_slice(&[0x01, 0xca, 1, 0, 0, 0, 0, 0]); // legacy color depth, product ID, serial
    let (depth, supported) = match settings.bpp {
        15 => (15u16, 0x0004),
        16 => (16, 0x0002),
        24 => (24, 0x0001),
        32 => (24, 0x0009),
        _ => (8, 0),
    };
    let flags = 0x0001
        | if settings.bpp == 32 { 0x0002 } else { 0 }
        | if settings.connection_type != 0 {
            0x0020
        } else {
            0
        };
    for value in [depth, supported, flags] {
        core.extend_from_slice(&value.to_le_bytes());
    }
    core.extend_from_slice(&[0; 64]); // client digital product ID
    core.extend_from_slice(&[settings.connection_type, 0]); // connection type, pad
    core.extend_from_slice(&security_protocol.to_le_bytes());

    let mut client_data = gcc_block(0xc001, &core);
    client_data.extend(gcc_block(0xc002, &[0; 8])); // encryption provided by TLS
    let mut channels = u32::from(rail).to_le_bytes().to_vec();
    if rail {
        channels.extend_from_slice(b"rail\0\0\0\0");
        channels.extend_from_slice(&0x8000_0000u32.to_le_bytes()); // initialized, no compression
    }
    client_data.extend(gcc_block(0xc003, &channels));

    let mut gcc = T124_OID.to_vec();
    // PER ConferenceCreateRequest with one H.221 nonstandard user data set.
    let mut conference = vec![0, 8, 0, 0x10, 0, 1, 0xc0, 0];
    conference.extend_from_slice(b"Duca");
    put_per_length(&mut conference, client_data.len());
    conference.extend(client_data);
    put_per_length(&mut gcc, conference.len());
    gcc.extend(conference);

    let mut body = vec![4, 1, 1, 4, 1, 1, 1, 1, 0xff];
    for (channels, users, tokens, pdu_size) in [
        (34u32, 2, 0, 65_535),
        (1, 1, 1, 1056),
        (65_535, 64_535, 65_535, 65_535),
    ] {
        let mut parameters = Vec::new();
        for value in [channels, users, tokens, 1, 0, 1, pdu_size, 2] {
            let bytes = value.to_be_bytes();
            let start = match value {
                0..=0x7f => 3,
                0x80..=0x7fff => 2,
                _ => 1,
            };
            put_ber(&mut parameters, &[2], &bytes[start..]);
        }
        put_ber(&mut body, &[0x30], &parameters);
    }
    put_ber(&mut body, &[4], &gcc);
    let mut message = Vec::new();
    put_ber(&mut message, &[0x7f, 0x65], &body);
    message
}

fn read_connect_response(message: &[u8], rail: bool) -> io::Result<(u16, Option<u16>)> {
    let mut message = message;
    let mut body = take_ber(&mut message, &[0x7f, 0x66])?;
    if !message.is_empty() {
        return Err(invalid("trailing bytes after MCS Connect Response"));
    }
    let result = take_ber(&mut body, &[0x0a])?;
    if result != [0] {
        return Err(invalid(format!("MCS Connect Response result {:?}", result)));
    }
    take_ber(&mut body, &[2])?; // calledConnectId
    take_ber(&mut body, &[0x30])?; // domain parameters
    let mut gcc = take_ber(&mut body, &[4])?;
    if !body.is_empty() || take(&mut gcc, T124_OID.len())? != T124_OID {
        return Err(invalid("invalid GCC response object identifier or length"));
    }
    // The server's ConnectData::connectPDU length is ignored per MS-RDPBCGR 3.2.5.3.3.
    per_length(&mut gcc)?;
    if take(&mut gcc, 1)? != [0x14] {
        return Err(invalid("expected GCC Conference Create Response"));
    }
    take(&mut gcc, 2)?; // node ID
    let tag_size = per_length(&mut gcc)?;
    take(&mut gcc, tag_size)?;
    if take(&mut gcc, 4)? != [0, 1, 0xc0, 0] || take(&mut gcc, 4)? != b"McDn" {
        return Err(invalid(
            "GCC response rejected the conference or omitted server data",
        ));
    }
    let blocks_len = per_length(&mut gcc)?;
    let mut blocks = take(&mut gcc, blocks_len)?;
    if !gcc.is_empty() {
        return Err(invalid("trailing bytes after GCC response"));
    }
    let mut global_channel = None;
    let mut rail_channel = None;
    let mut has_core = false;
    let mut has_security = false;
    while !blocks.is_empty() {
        let header = take(&mut blocks, 4)?;
        let kind = u16::from_le_bytes([header[0], header[1]]);
        let length = usize::from(u16::from_le_bytes([header[2], header[3]]))
            .checked_sub(4)
            .ok_or_else(|| invalid("invalid GCC server block length"))?;
        let data = take(&mut blocks, length)?;
        match kind {
            0x0c01 if !has_core && data.len() >= 4 => has_core = true,
            0x0c02 if !has_security && data == [0; 8] => has_security = true,
            0x0c03 if global_channel.is_none() => {
                let expected = if rail { 8 } else { 4 };
                if data.len() != expected || data[2..4] != [u8::from(rail), 0] {
                    return Err(invalid(
                        "GCC response did not assign the requested channels",
                    ));
                }
                let global = u16::from_le_bytes([data[0], data[1]]);
                global_channel = Some(global);
                if rail {
                    let channel = u16::from_le_bytes([data[4], data[5]]);
                    if channel < BASE_CHANNEL || channel == global {
                        return Err(invalid("GCC assigned an invalid RAIL channel ID"));
                    }
                    rail_channel = Some(channel);
                }
            }
            0x0c01..=0x0c03 => {
                return Err(invalid(format!(
                    "invalid or duplicate GCC server block {:#x}",
                    kind
                )))
            }
            _ => {} // Optional blocks for extensions we did not request.
        }
    }
    if !has_core || !has_security {
        return Err(invalid(
            "GCC response omitted its core or TLS security block",
        ));
    }
    let global = global_channel
        .filter(|id| *id >= BASE_CHANNEL)
        .ok_or_else(|| invalid("GCC response omitted a valid global channel"))?;
    Ok((global, rail_channel))
}

fn gcc_block(kind: u16, body: &[u8]) -> Vec<u8> {
    let mut data = kind.to_le_bytes().to_vec();
    data.extend_from_slice(&((body.len() + 4) as u16).to_le_bytes());
    data.extend_from_slice(body);
    data
}

fn put_ber(output: &mut Vec<u8>, tag: &[u8], data: &[u8]) {
    output.extend_from_slice(tag);
    let size = data.len();
    match size {
        0..=127 => output.push(size as u8),
        128..=255 => output.extend_from_slice(&[0x81, size as u8]),
        _ => {
            output.push(0x82);
            output.extend_from_slice(&(size as u16).to_be_bytes());
        }
    }
    output.extend_from_slice(data);
}

fn take_ber<'a>(input: &mut &'a [u8], tag: &[u8]) -> io::Result<&'a [u8]> {
    if take(input, tag.len())? != tag {
        return Err(invalid(format!("unexpected BER tag, expected {:x?}", tag)));
    }
    let first = take(input, 1)?[0];
    let length = match first {
        0..=127 => usize::from(first),
        0x81 => usize::from(take(input, 1)?[0]),
        0x82 => {
            let length = take(input, 2)?;
            usize::from(u16::from_be_bytes([length[0], length[1]]))
        }
        _ => return Err(invalid("unsupported BER length in MCS packet")),
    };
    take(input, length)
}

fn put_per_length(output: &mut Vec<u8>, size: usize) {
    if size < 128 {
        output.push(size as u8);
    } else {
        output.extend_from_slice(&(0x8000 | size as u16).to_be_bytes());
    }
}

fn per_length(input: &mut &[u8]) -> io::Result<usize> {
    let first = take(input, 1)?[0];
    if first & 0x80 == 0 {
        Ok(usize::from(first))
    } else {
        let second = take(input, 1)?[0];
        Ok(usize::from(u16::from_be_bytes([first & 0x7f, second])))
    }
}

fn take<'a>(input: &mut &'a [u8], length: usize) -> io::Result<&'a [u8]> {
    if length > input.len() {
        return Err(invalid("truncated MCS or GCC packet"));
    }
    let (data, remaining) = input.split_at(length);
    *input = remaining;
    Ok(data)
}

fn send(stream: &mut impl Write, payload: &[u8]) -> io::Result<()> {
    let length =
        u16::try_from(payload.len() + 7).map_err(|_| invalid("MCS packet exceeds TPKT size"))?;
    let [high, low] = length.to_be_bytes();
    let mut data = Vec::with_capacity(usize::from(length));
    data.extend_from_slice(&[3, 0, high, low, 2, 0xf0, 0x80]);
    data.extend_from_slice(payload);
    stream
        .write_all(&data)
        .map_err(|err| context("send MCS data", err))
}

fn receive(stream: &mut impl Read) -> io::Result<Vec<u8>> {
    match receive_frame(stream)? {
        Frame::Tpkt(data) => Ok(data),
        Frame::FastPath(_) => Err(invalid("unexpected fast-path data during MCS setup")),
    }
}

enum Frame {
    Tpkt(Vec<u8>),
    FastPath(Vec<u8>),
}

fn receive_frame(stream: &mut impl Read) -> io::Result<Frame> {
    let mut prefix = [0; 2];
    stream
        .read_exact(&mut prefix)
        .map_err(|err| context("read RDP packet header", err))?;
    if prefix[0] != 3 {
        if prefix[0] & 0xc3 != 0 {
            return Err(invalid("invalid or encrypted RDP fast-path header"));
        }
        let mut length = usize::from(prefix[1] & 0x7f);
        let header_size = if prefix[1] & 0x80 != 0 {
            let mut low = [0];
            stream
                .read_exact(&mut low)
                .map_err(|err| context("read RDP fast-path length", err))?;
            length = (length << 8) | usize::from(low[0]);
            3
        } else {
            2
        };
        if length < header_size + 3 {
            return Err(invalid("invalid RDP fast-path packet length"));
        }
        let mut payload = vec![0; length - header_size];
        stream
            .read_exact(&mut payload)
            .map_err(|err| context("read RDP fast-path data", err))?;
        return Ok(Frame::FastPath(payload));
    }

    let mut header = [0; 5];
    stream
        .read_exact(&mut header)
        .map_err(|err| context("read MCS TPKT and X.224 header", err))?;
    let length = usize::from(u16::from_be_bytes([header[0], header[1]]));
    if prefix[1] != 0 || length < 7 {
        return Err(invalid("invalid MCS TPKT header"));
    }
    if header[2..] != [2, 0xf0, 0x80] {
        return Err(invalid("invalid MCS X.224 Data TPDU"));
    }
    let mut payload = vec![0; length - 7];
    stream
        .read_exact(&mut payload)
        .map_err(|err| context("read MCS data", err))?;
    Ok(Frame::Tpkt(payload))
}

impl Joined {
    pub fn send_global(&self, stream: &mut impl Write, body: &[u8]) -> io::Result<()> {
        self.send_data(stream, self.global_channel, body)
    }

    pub fn send_data(&self, stream: &mut impl Write, channel: u16, body: &[u8]) -> io::Result<()> {
        if body.len() > 0x7fff {
            return Err(invalid("MCS Send Data Request requires segmentation"));
        }
        let mut message = vec![0x64];
        message.extend_from_slice(&(self.user_id - BASE_CHANNEL).to_be_bytes());
        message.extend_from_slice(&channel.to_be_bytes());
        message.push(0x70); // high priority, complete PDU
        put_per_length(&mut message, body.len());
        message.extend_from_slice(body);
        send(stream, &message)
    }

    pub fn receive_global(&self, stream: &mut impl Read) -> io::Result<Vec<u8>> {
        match self.receive_data(stream)? {
            Incoming::Channel(channel, payload) if channel == self.global_channel => Ok(payload),
            _ => Err(invalid(
                "expected an MCS Send Data Indication on the global channel",
            )),
        }
    }

    pub fn receive_data(&self, stream: &mut impl Read) -> io::Result<Incoming> {
        let message = match receive_frame(stream)? {
            Frame::Tpkt(message) => message,
            Frame::FastPath(update) => return Ok(Incoming::FastPath(update)),
        };
        let mut remaining = message.as_slice();
        let header = take(&mut remaining, 6)?;
        if header[0] != 0x68 || header[5] & 0x30 != 0x30 {
            return Err(invalid("expected an unsegmented MCS Send Data Indication"));
        }
        let length = per_length(&mut remaining)?;
        if remaining.len() != length {
            return Err(invalid("invalid MCS Send Data Indication length"));
        }
        Ok(Incoming::Channel(
            u16::from_be_bytes([header[3], header[4]]),
            remaining.to_vec(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_native_options_in_client_core_data() {
        let mut settings = ClientSettings::default();
        settings.set_size("1280x800").unwrap();
        settings.set_bpp("32").unwrap();
        settings.set_keyboard("de").unwrap();
        settings.set_network("wan").unwrap();
        settings.set_hostname("工作站".to_owned()).unwrap();

        let request = connect_initial(2, true, &settings);
        let key = request
            .windows(4)
            .position(|bytes| bytes == b"Duca")
            .unwrap();
        let mut blocks = &request[key + 4..];
        let data_size = per_length(&mut blocks).unwrap();
        assert_eq!(data_size, blocks.len());
        assert_eq!(blocks[..4], [0x01, 0xc0, 0xd8, 0x00]);
        let core = &blocks[4..216];
        assert_eq!(core[4..8], [0x00, 0x05, 0x20, 0x03]); // 1280x800
        assert_eq!(core[12..16], 0x0407u32.to_le_bytes());
        let name: Vec<u16> = core[20..52]
            .chunks_exact(2)
            .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
            .take_while(|unit| *unit != 0)
            .collect();
        assert_eq!(String::from_utf16(&name).unwrap(), "工作站");
        assert_eq!(core[26..52], [0; 26]);
        assert_eq!(core[136..142], [24, 0, 9, 0, 0x23, 0]); // 32 bpp and connection type flags
        assert_eq!(core[206..212], [5, 0, 2, 0, 0, 0]); // WAN and HYBRID security
    }
}
