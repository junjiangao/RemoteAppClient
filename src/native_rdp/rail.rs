use super::windows::Windows;
use super::{
    active,
    mcs::{Incoming, Joined},
};
use super::{graphics::Graphics, invalid};
use crate::session::Application;
use std::collections::VecDeque;
use std::io::{self, Read, Write};

const EXECUTE: u16 = 1;
const ACTIVATE: u16 = 2;
const SYSTEM_PARAMETERS: u16 = 3;
const SYSTEM_COMMAND: u16 = 4;
const HANDSHAKE: u16 = 5;
const CLIENT_STATUS: u16 = 0x0b;
const HANDSHAKE_EX: u16 = 0x13;
const EXECUTE_RESULT: u16 = 0x80;

const FIRST: u32 = 1;
const LAST: u32 = 2;
const COMPRESSED: u32 = 0x0020_0000;
const CHANNEL_CHUNK_LENGTH: usize = 1600;
const RAIL_MESSAGE_LIMIT: usize = u16::MAX as usize;

#[derive(Default)]
pub struct Client {
    expected: Option<usize>,
    pending: Vec<u8>,
    messages: VecDeque<(u16, Vec<u8>)>,
    windows: Windows,
    rendering: Option<Box<Rendering>>,
}

pub struct Rendering {
    pub display: active::Display,
    pub graphics: Graphics,
}

impl Client {
    pub fn new(trace_geometry: bool) -> Self {
        Self {
            windows: Windows::new(trace_geometry),
            ..Self::default()
        }
    }

    pub fn enable_rendering(&mut self, display: active::Display, graphics: Graphics) {
        self.rendering = Some(Box::new(Rendering { display, graphics }));
    }

    pub fn enable_icons(&mut self, server: (u8, u16)) -> (u8, u16) {
        self.windows.enable_icons(server)
    }

    pub fn render_state(&mut self) -> Option<(&Windows, &mut Rendering)> {
        self.rendering
            .as_deref_mut()
            .map(|rendering| (&self.windows, rendering))
    }

    pub fn push_chunk(&mut self, data: &[u8]) -> io::Result<()> {
        if data.len() < 8 {
            return Err(invalid("truncated RAIL channel header"));
        }
        let length = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
        let flags = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
        let fragment = &data[8..];
        if !(4..=RAIL_MESSAGE_LIMIT).contains(&length) || flags & COMPRESSED != 0 {
            return Err(invalid("invalid RAIL channel size or compression flags"));
        }
        if flags & FIRST != 0 {
            if self.expected.is_some() {
                return Err(invalid(
                    "new RAIL message before the previous message completed",
                ));
            }
            self.expected = Some(length);
        }
        if self.expected != Some(length) || self.pending.len() + fragment.len() > length {
            return Err(invalid("inconsistent RAIL channel message length"));
        }
        self.pending.extend_from_slice(fragment);
        if flags & LAST == 0 {
            return Ok(());
        }
        if self.pending.len() != length {
            return Err(invalid("truncated final RAIL channel fragment"));
        }
        let message = std::mem::take(&mut self.pending);
        self.expected = None;
        let mut orders = message.as_slice();
        while !orders.is_empty() {
            if orders.len() < 4 {
                return Err(invalid("truncated RAIL order header"));
            }
            let kind = u16::from_le_bytes([orders[0], orders[1]]);
            let length = usize::from(u16::from_le_bytes([orders[2], orders[3]]));
            if !(4..=orders.len()).contains(&length) {
                return Err(invalid("invalid RAIL order size"));
            }
            if matches!(kind, HANDSHAKE | HANDSHAKE_EX | EXECUTE_RESULT) {
                if self.messages.len() >= 32 {
                    return Err(invalid("too many pending RAIL orders"));
                }
                self.messages.push_back((kind, orders[4..length].to_vec()));
            }
            orders = &orders[length..];
        }
        Ok(())
    }

    pub fn handshake(
        &mut self,
        stream: &mut (impl Read + Write),
        joined: &Joined,
        channel: u16,
        (width, height): (u16, u16),
    ) -> io::Result<()> {
        let (kind, body) = self.next(stream, joined, channel)?;
        if !matches!((kind, body.len()), (HANDSHAKE, 4) | (HANDSHAKE_EX, 8)) {
            return Err(invalid("server did not send a RAIL handshake"));
        }
        // RAIL handshake values describe the implementation's build.
        send(stream, joined, channel, HANDSHAKE, &4u32.to_le_bytes())?;
        send(stream, joined, channel, CLIENT_STATUS, &[0; 4])?;
        let mut work_area = 0x2fu32.to_le_bytes().to_vec(); // SPI_SET_WORK_AREA
        for coord in [0, 0, width, height] {
            work_area.extend_from_slice(&coord.to_le_bytes());
        }
        send(stream, joined, channel, SYSTEM_PARAMETERS, &work_area)
    }

    pub fn execute(
        &mut self,
        stream: &mut (impl Read + Write),
        joined: &Joined,
        channel: u16,
        app: &Application,
    ) -> io::Result<(u16, u32)> {
        self.send_execute(stream, joined, channel, app)?;
        let (kind, body) = self.next(stream, joined, channel)?;
        Self::execute_result(kind, &body)
    }

    pub fn send_execute(
        &self,
        stream: &mut impl Write,
        joined: &Joined,
        channel: u16,
        app: &Application,
    ) -> io::Result<()> {
        let program = unicode(&app.program);
        let workdir = unicode(app.workdir.as_deref().unwrap_or(""));
        let arguments = unicode(app.arguments.as_deref().unwrap_or(""));
        if program.is_empty()
            || program.len() > 520
            || workdir.len() > 520
            || arguments.len() > 16_000
        {
            return Err(invalid("RAIL launch string exceeds the protocol limits"));
        }
        let mut request = Vec::new();
        // Flags zero selects executable launch for both published aliases and executable paths.
        for value in [
            0,
            program.len() as u16,
            workdir.len() as u16,
            arguments.len() as u16,
        ] {
            request.extend_from_slice(&value.to_le_bytes());
        }
        request.extend(program);
        request.extend(workdir);
        request.extend(arguments);
        send(stream, joined, channel, EXECUTE, &request)
    }

    fn execute_result(kind: u16, body: &[u8]) -> io::Result<(u16, u32)> {
        if kind != EXECUTE_RESULT || body.len() < 12 {
            return Err(invalid("invalid RAIL Execute Result"));
        }
        let program_size = usize::from(u16::from_le_bytes([body[10], body[11]]));
        if !(2..=520).contains(&program_size)
            || program_size % 2 != 0
            || body.len() != 12 + program_size
        {
            return Err(invalid("invalid RAIL Execute Result program length"));
        }
        let result = u16::from_le_bytes([body[2], body[3]]);
        let raw = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
        Ok((result, raw))
    }

    pub fn close_window(
        &mut self,
        stream: &mut impl Write,
        joined: &Joined,
        channel: u16,
        id: u32,
    ) -> io::Result<bool> {
        if !self.windows.mark_close(id) {
            return Ok(false);
        }
        system_command(stream, joined, channel, id, 0xf060)?; // SC_CLOSE
        Ok(true)
    }

    pub fn restore_window(
        &self,
        stream: &mut impl Write,
        joined: &Joined,
        channel: u16,
        id: u32,
    ) -> io::Result<()> {
        system_command(stream, joined, channel, id, 0xf120) // SC_RESTORE
    }

    pub fn activate_window(
        &self,
        stream: &mut impl Write,
        joined: &Joined,
        channel: u16,
        id: u32,
        enabled: bool,
    ) -> io::Result<()> {
        let mut request = id.to_le_bytes().to_vec();
        request.push(u8::from(enabled));
        send(stream, joined, channel, ACTIVATE, &request)
    }

    fn next(
        &mut self,
        stream: &mut impl Read,
        joined: &Joined,
        channel: u16,
    ) -> io::Result<(u16, Vec<u8>)> {
        loop {
            if let Some(order) = self.messages.pop_front() {
                return Ok(order);
            }
            self.receive(stream, joined, channel)?;
        }
    }

    pub fn session_update(
        &mut self,
        stream: &mut impl Read,
        joined: &Joined,
        channel: u16,
        waiting_for_execute: bool,
    ) -> io::Result<Option<(u16, u32)>> {
        self.receive(stream, joined, channel)?;
        match self.messages.pop_front() {
            None => Ok(None),
            Some((kind, body)) if waiting_for_execute && self.messages.is_empty() => {
                Self::execute_result(kind, &body).map(Some)
            }
            _ => Err(invalid("unexpected RAIL message outside a request")),
        }
    }

    fn receive(&mut self, stream: &mut impl Read, joined: &Joined, channel: u16) -> io::Result<()> {
        match joined.receive_data(stream)? {
            Incoming::Channel(id, data) if id == channel => self.push_chunk(&data),
            Incoming::Channel(id, data) if id == joined.global_channel => {
                if let Some(rendering) = &mut self.rendering {
                    active::update_desktop(
                        &data,
                        rendering.display.share_id,
                        &mut rendering.graphics,
                    )?;
                } else {
                    active::check_server_error(&data)?;
                }
                self.window_updates(&data)
            }
            Incoming::FastPath(update) => self.fast_path(&update),
            Incoming::Channel(id, _) => Err(invalid(format!("unexpected MCS channel {}", id))),
        }
    }

    pub fn fast_path(&mut self, update: &[u8]) -> io::Result<()> {
        self.windows.receive_fast_path(update)?;
        if let Some(rendering) = &mut self.rendering {
            rendering.graphics.fast_path(update)?;
        }
        Ok(())
    }

    pub fn window_updates(&mut self, update: &[u8]) -> io::Result<()> {
        self.windows.receive(update)
    }
}

fn unicode(value: &str) -> Vec<u8> {
    value.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn system_command(
    stream: &mut impl Write,
    joined: &Joined,
    channel: u16,
    id: u32,
    command: u16,
) -> io::Result<()> {
    let mut request = id.to_le_bytes().to_vec();
    request.extend_from_slice(&command.to_le_bytes());
    send(stream, joined, channel, SYSTEM_COMMAND, &request)
}

fn send(
    stream: &mut impl Write,
    joined: &Joined,
    channel: u16,
    kind: u16,
    body: &[u8],
) -> io::Result<()> {
    let mut order = Vec::new();
    order.extend_from_slice(&kind.to_le_bytes());
    order.extend_from_slice(&((body.len() + 4) as u16).to_le_bytes());
    order.extend_from_slice(body);
    let length = (order.len() as u32).to_le_bytes();
    let mut chunks = order.chunks(CHANNEL_CHUNK_LENGTH).enumerate().peekable();
    while let Some((index, chunk)) = chunks.next() {
        let mut flags = 0;
        if index == 0 {
            flags |= FIRST;
        }
        if chunks.peek().is_none() {
            flags |= LAST;
        }
        let mut packet = length.to_vec();
        packet.extend_from_slice(&flags.to_le_bytes());
        packet.extend_from_slice(chunk);
        joined.send_data(stream, channel, &packet)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Client, HANDSHAKE};

    #[test]
    fn matches_and_reassembles_rail_fragments() {
        let mut client = Client::default();
        let first = [8, 0, 0, 0, 1, 0, 0, 0, 5, 0, 8, 0];
        let last = [8, 0, 0, 0, 2, 0, 0, 0, 0xb1, 0x1d, 0, 0];
        assert!(client.push_chunk(&last).is_err());
        client.push_chunk(&first).unwrap();
        assert!(client.messages.is_empty());
        client.push_chunk(&last).unwrap();
        assert_eq!(
            client.messages.pop_front(),
            Some((HANDSHAKE, vec![0xb1, 0x1d, 0, 0]))
        );
        assert!(client.expected.is_none());
    }
}
