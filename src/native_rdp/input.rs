use super::{active, mcs::Joined};
use std::collections::BTreeSet;
use std::io::{self, Write};

const SCANCODE: u16 = 0x0004;
const MOUSE: u16 = 0x8001;
const MOUSE_EXTENDED: u16 = 0x8002;
const MOVE: u16 = 0x0800;
const BUTTON_DOWN: u16 = 0x8000;
const KEY_RELEASE: u16 = 0x8000;
const KEY_WAS_DOWN: u16 = 0x4000;
const EXTENDED: u16 = 0x0100;
const EXTENDED1: u16 = 0x0200;

pub const OPTIONAL_POINTER_FLAGS: u16 = 0x0104; // Horizontal wheel and extended buttons.

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ScanCode(u16);

impl ScanCode {
    pub const PAUSE: Self = Self(EXTENDED1 | 0x45);

    pub fn normal(code: u8) -> Self {
        Self(u16::from(code))
    }

    pub fn extended(code: u8) -> Self {
        Self(EXTENDED | u16::from(code))
    }

    pub fn is_modifier(self) -> bool {
        matches!(
            self.0,
            0x1d | 0x2a | 0x36 | 0x38 | 0x11d | 0x138 | 0x15b | 0x15c
        )
    }

    fn event(self, flags: u16) -> Event {
        Event {
            kind: SCANCODE,
            flags: flags | (self.0 & (EXTENDED | EXTENDED1)),
            data: (self.0 & 0xff, 0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Event {
    kind: u16,
    flags: u16,
    data: (u16, u16),
}

impl Event {
    fn is_motion(self) -> bool {
        self.kind == MOUSE && self.flags == MOVE
    }

    fn encode(self, pdu: &mut Vec<u8>) {
        // eventTime is ignored by the server.
        for field in [0, 0, self.kind, self.flags, self.data.0, self.data.1] {
            pdu.extend_from_slice(&field.to_le_bytes());
        }
    }
}

pub struct Queue {
    capability_flags: u16,
    keys: BTreeSet<ScanCode>,
    buttons: u16,
    position: Option<(u16, u16)>,
    events: Vec<Event>,
}

impl Queue {
    pub fn new(capability_flags: u16) -> Self {
        Self {
            capability_flags,
            keys: BTreeSet::new(),
            buttons: 0,
            position: None,
            events: Vec::new(),
        }
    }

    pub fn synchronize(&mut self, locks: u16) {
        self.release_all();
        self.events.push(Event {
            kind: 0,
            flags: 0,
            data: (locks, 0),
        });
    }

    pub fn key(&mut self, key: ScanCode, pressed: bool) {
        if key == ScanCode::PAUSE {
            if pressed {
                let control = ScanCode(EXTENDED1 | 0x1d);
                let num_lock = ScanCode::normal(0x45);
                self.events.extend([
                    control.event(0),
                    num_lock.event(0),
                    control.event(KEY_RELEASE),
                    num_lock.event(KEY_RELEASE),
                ]);
            }
        } else if pressed {
            if self.keys.insert(key) {
                self.events.push(key.event(0));
            } else if !key.is_modifier() {
                self.events.push(key.event(KEY_WAS_DOWN));
            }
        } else if self.keys.remove(&key) {
            self.events.push(key.event(KEY_RELEASE));
        }
    }

    pub fn pointer(&mut self, position: (u16, u16)) {
        if self.position != Some(position) {
            self.position = Some(position);
            let event = Event {
                kind: MOUSE,
                flags: MOVE,
                data: position,
            };
            if let Some(last) = self.events.last_mut().filter(|last| last.is_motion()) {
                *last = event;
            } else {
                self.events.push(event);
            }
        }
    }

    pub fn dragging(&self) -> bool {
        self.buttons != 0
    }

    pub fn button(&mut self, button: u8, pressed: bool, position: (u16, u16)) {
        let (kind, flags) = match button {
            1 => (MOUSE, 0x1000),
            2 => (MOUSE, 0x4000),
            3 => (MOUSE, 0x2000),
            8 | 9 if self.capability_flags & 0x0004 != 0 => (MOUSE_EXTENDED, u16::from(button - 7)),
            4..=7 if pressed => {
                let axis = if button <= 5 {
                    0x0200
                } else if self.capability_flags & 0x0100 != 0 {
                    0x0400
                } else {
                    return;
                };
                // Wheel coordinates are ignored by the server. Place the pointer first.
                self.pointer(position);
                let delta = if matches!(button, 4 | 7) { 120 } else { 0x0188 };
                self.events.push(Event {
                    kind: MOUSE,
                    flags: axis | delta,
                    data: (0, 0),
                });
                return;
            }
            _ => return,
        };
        let mask = 1 << button;
        if (self.buttons & mask != 0) == pressed {
            return;
        }
        self.buttons ^= mask;
        self.position = Some(position);
        self.events.push(Event {
            kind,
            flags: if pressed { flags | BUTTON_DOWN } else { flags },
            data: position,
        });
    }

    pub fn release_all(&mut self) {
        let keys = std::mem::take(&mut self.keys);
        for modifier in [false, true] {
            self.events.extend(
                keys.iter()
                    .filter(|key| key.is_modifier() == modifier)
                    .map(|key| key.event(KEY_RELEASE)),
            );
        }
        if let Some(position) = self.position {
            for button in [1, 2, 3, 8, 9] {
                self.button(button, false, position);
            }
        }
        self.position = None;
    }

    pub fn send(&mut self, stream: &mut impl Write, joined: &Joined, share: u32) -> io::Result<()> {
        // Bound each MCS payload even when focus handling adds releases to a busy X11 batch.
        for group in self.events.chunks(128) {
            let mut body = Vec::with_capacity(4 + group.len() * 12);
            body.extend_from_slice(&(group.len() as u16).to_le_bytes());
            body.extend_from_slice(&[0, 0]);
            for &event in group {
                event.encode(&mut body);
            }
            active::send_data(stream, joined, share, 28, &body)?;
        }
        self.events.clear();
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_only_held_keys_and_buttons_on_focus_loss() {
        let mut input = Queue::new(0);
        let control = ScanCode::extended(0x1d);
        let letter = ScanCode::normal(0x1e);
        input.key(control, true);
        input.key(letter, true);
        input.key(letter, true);
        input.button(1, true, (15, 22));
        input.release_all();
        input.key(letter, false); // Late release from X11.
        input.button(1, false, (15, 22));
        assert_eq!(
            &input.events[4..],
            &[
                letter.event(KEY_RELEASE),
                control.event(KEY_RELEASE),
                Event {
                    kind: MOUSE,
                    flags: 0x1000,
                    data: (15, 22)
                },
            ]
        );
        assert_eq!(input.events[2], letter.event(KEY_WAS_DOWN));
        assert!(!input.dragging());
    }

    #[test]
    fn preserves_pointer_order_and_encodes_negative_wheel() {
        let mut input = Queue::new(0);
        input.pointer((1, 1));
        input.pointer((2, 2));
        input.button(5, true, (2, 2));
        input.button(5, false, (2, 2));
        input.button(6, true, (2, 2)); // The server did not advertise horizontal wheel.
        input.pointer((3, 3));
        assert_eq!(
            input.events,
            [
                Event {
                    kind: MOUSE,
                    flags: MOVE,
                    data: (2, 2)
                },
                Event {
                    kind: MOUSE,
                    flags: 0x0388,
                    data: (0, 0)
                },
                Event {
                    kind: MOUSE,
                    flags: MOVE,
                    data: (3, 3)
                },
            ]
        );
    }
}
