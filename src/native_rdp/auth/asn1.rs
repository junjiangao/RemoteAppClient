use super::super::invalid;
use std::io::{self, Read};

pub fn wrap(tag: u8, data: &[u8]) -> Vec<u8> {
    let size = data.len();
    let mut bytes = Vec::with_capacity(size + 4);
    bytes.push(tag);
    match size {
        0..=127 => bytes.push(size as u8),
        128..=255 => bytes.extend_from_slice(&[0x81, size as u8]),
        _ => {
            bytes.push(0x82);
            bytes.extend_from_slice(&(size as u16).to_be_bytes());
        }
    }
    bytes.extend_from_slice(data);
    bytes
}

pub fn take<'a>(bytes: &mut &'a [u8], tag: u8) -> io::Result<&'a [u8]> {
    let (actual, data) = element(bytes)?;
    if actual != tag {
        return Err(invalid("unexpected CredSSP DER tag"));
    }
    Ok(data)
}

pub fn element<'a>(bytes: &mut &'a [u8]) -> io::Result<(u8, &'a [u8])> {
    if bytes.len() < 2 {
        return Err(invalid("truncated CredSSP DER header"));
    }
    let tag = bytes[0];
    let n = extra_length(bytes[1])?;
    if bytes.len() < 2 + n {
        return Err(invalid("truncated CredSSP DER length"));
    }
    let size = length(bytes[1], &bytes[2..2 + n])?;
    let end = 2 + n + size;
    if end > bytes.len() {
        return Err(invalid("truncated CredSSP DER value"));
    }
    let data = &bytes[2 + n..end];
    *bytes = &bytes[end..];
    Ok((tag, data))
}

pub fn only(bytes: &[u8], tag: u8) -> io::Result<&[u8]> {
    let mut rest = bytes;
    let data = take(&mut rest, tag)?;
    if !rest.is_empty() {
        return Err(invalid("trailing CredSSP DER data"));
    }
    Ok(data)
}

pub fn integer(bytes: &[u8]) -> io::Result<u32> {
    let data = only(bytes, 2)?;
    let data = if data.len() == 5 && data[0] == 0 {
        &data[1..]
    } else {
        data
    };
    if !(1..=4).contains(&data.len()) {
        return Err(invalid("invalid CredSSP DER integer"));
    }
    Ok(data
        .iter()
        .fold(0u32, |value, byte| (value << 8) | u32::from(*byte)))
}

pub fn read_sequence(stream: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut prefix = [0; 2];
    stream.read_exact(&mut prefix)?;
    if prefix[0] != 0x30 {
        return Err(invalid("expected a CredSSP TSRequest"));
    }
    let n = extra_length(prefix[1])?;
    let mut size = [0; 2];
    stream.read_exact(&mut size[..n])?;
    let mut value = vec![0; length(prefix[1], &size[..n])?];
    stream.read_exact(&mut value)?;
    Ok(value)
}

fn extra_length(first: u8) -> io::Result<usize> {
    match first {
        0..=127 => Ok(0),
        0x81 => Ok(1),
        0x82 => Ok(2),
        _ => Err(invalid("unsupported CredSSP DER length")),
    }
}

fn length(first: u8, data: &[u8]) -> io::Result<usize> {
    match data {
        [] => Ok(usize::from(first)),
        [one] if *one >= 128 => Ok(usize::from(*one)),
        [high, low] if *high != 0 => Ok(usize::from(u16::from_be_bytes([*high, *low]))),
        _ => Err(invalid("noncanonical CredSSP DER length")),
    }
}
