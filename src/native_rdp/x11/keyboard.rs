use crate::native_rdp::input::ScanCode;

pub fn key(name: [u8; 4]) -> Option<ScanCode> {
    if name[2].is_ascii_digit() && name[3].is_ascii_digit() {
        let index = (name[2] - b'0') * 10 + name[3] - b'0';
        let code = match (&name[..2], index) {
            (b"AE", 1..=12) => index + 0x01,
            (b"AD", 1..=12) => index + 0x0f,
            (b"AC", 1..=11) => index + 0x1d,
            (b"AB", 1..=10) => index + 0x2b,
            (b"FK", 1..=10) => index + 0x3a,
            (b"FK", 11..=12) => index + 0x4c,
            _ => 0,
        };
        if code != 0 {
            return Some(ScanCode::normal(code));
        }
    }
    let end = name
        .iter()
        .position(|byte| matches!(byte, 0 | b' '))
        .unwrap_or(4);
    let name = &name[..end];
    let code = match name {
        b"ESC" => 0x01,
        b"TLDE" => 0x29,
        b"BKSP" => 0x0e,
        b"TAB" => 0x0f,
        b"RTRN" => 0x1c,
        b"LCTL" => 0x1d,
        b"LFSH" => 0x2a,
        b"BKSL" | b"AC12" => 0x2b,
        b"RTSH" => 0x36,
        b"KPMU" => 0x37,
        b"LALT" => 0x38,
        b"SPCE" => 0x39,
        b"CAPS" => 0x3a,
        b"NMLK" => 0x45,
        b"SCLK" => 0x46,
        b"KP7" => 0x47,
        b"KP8" => 0x48,
        b"KP9" => 0x49,
        b"KPSU" => 0x4a,
        b"KP4" => 0x4b,
        b"KP5" => 0x4c,
        b"KP6" => 0x4d,
        b"KPAD" => 0x4e,
        b"KP1" => 0x4f,
        b"KP2" => 0x50,
        b"KP3" => 0x51,
        b"KP0" => 0x52,
        b"KPDL" => 0x53,
        b"LSGT" => 0x56,
        b"HKTG" => 0x70,
        b"AB11" => 0x73,
        b"HENK" => 0x79,
        b"MUHE" => 0x7b,
        b"AE13" => 0x7d,
        b"PAUS" => return Some(ScanCode::PAUSE),
        _ => {
            let extended = match name {
                b"KPEN" => 0x1c,
                b"RCTL" => 0x1d,
                b"KPDV" => 0x35,
                b"PRSC" => 0x37,
                b"RALT" | b"LVL3" => 0x38,
                b"HOME" => 0x47,
                b"UP" => 0x48,
                b"PGUP" => 0x49,
                b"LEFT" => 0x4b,
                b"RGHT" => 0x4d,
                b"END" => 0x4f,
                b"DOWN" => 0x50,
                b"PGDN" => 0x51,
                b"INS" => 0x52,
                b"DELE" => 0x53,
                b"LWIN" | b"LMTA" => 0x5b,
                b"RWIN" | b"RMTA" => 0x5c,
                b"MENU" | b"COMP" => 0x5d,
                _ => return None,
            };
            return Some(ScanCode::extended(extended));
        }
    };
    Some(ScanCode::normal(code))
}
