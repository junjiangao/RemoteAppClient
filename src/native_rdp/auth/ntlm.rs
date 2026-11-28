use super::super::invalid;
use super::crypto::{equal, hmac_md5, md4, md5, random, wipe, Rc4};
use super::{utf16, Account};
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

pub const SIGNATURE: &[u8] = b"NTLMSSP\0";
const UNICODE: u32 = 0x0000_0001;
const SIGN: u32 = 0x0000_0010;
const SEAL: u32 = 0x0000_0020;
const NTLM: u32 = 0x0000_0200;
const EXTENDED: u32 = 0x0008_0000;
const TARGET_INFO: u32 = 0x0080_0000;
const VERSION: u32 = 0x0200_0000;
const KEY_128: u32 = 0x2000_0000;
const KEY_EXCHANGE: u32 = 0x4000_0000;
const REQUIRED: u32 = UNICODE | SIGN | SEAL | NTLM | EXTENDED | TARGET_INFO | KEY_128;
const OFFERED: u32 = REQUIRED | 0x0000_0004 | 0x0000_8000 | VERSION | KEY_EXCHANGE;
const NTLM_VERSION: [u8; 8] = [10, 0, 0, 0, 0, 0, 0, 15];

pub fn negotiate() -> Vec<u8> {
    let mut message = SIGNATURE.to_vec();
    message.extend_from_slice(&1u32.to_le_bytes());
    message.extend_from_slice(&OFFERED.to_le_bytes());
    message.extend_from_slice(&[0; 16]); // No domain or workstation in NEGOTIATE_MESSAGE.
    message.extend_from_slice(&NTLM_VERSION);
    message
}

pub fn authenticate(
    initial: &[u8],
    challenge: &[u8],
    account: &Account,
    password: &str,
    host: &str,
) -> io::Result<(Vec<u8>, Security)> {
    if challenge.len() < 48 || !challenge.starts_with(b"NTLMSSP\0\x02\0\0\0") {
        return Err(invalid("invalid NTLM challenge message"));
    }
    let flags = le32(&challenge[20..24]) & OFFERED;
    if flags & REQUIRED != REQUIRED {
        return Err(invalid(
            "server omitted NTLMv2 signing, sealing or 128-bit keys",
        ));
    }
    let minimum = if flags & VERSION != 0 { 56 } else { 48 };
    let target = security_buffer(challenge, 40, minimum)?;
    let (target, timestamp) = target_info(target, host)?;
    let server_nonce = &challenge[24..32];
    let client_nonce = random::<8>()?;

    let mut password = utf16(password);
    let nt_hash = md4(&password);
    wipe(&mut password);
    let mut nt_hash = nt_hash?;
    let identity = utf16(&format!(
        "{}{}",
        account.user.to_uppercase(),
        account.domain
    ));
    let nt_key = hmac_md5(&nt_hash, &identity);
    wipe(&mut nt_hash);
    let mut nt_key = nt_key?;
    let response = make_responses(&nt_key, server_nonce, client_nonce, timestamp, &target);
    wipe(&mut nt_key);
    let (lm_response, nt_response, mut base_key) = response?;

    let exchange = flags & KEY_EXCHANGE != 0;
    let (mut exported_key, encrypted_key) = if exchange {
        let key = random::<16>()?;
        let mut encrypted = key;
        Rc4::new(&base_key).apply(&mut encrypted);
        (key, encrypted.to_vec())
    } else {
        (base_key, Vec::new())
    };
    wipe(&mut base_key);

    let mut message = SIGNATURE.to_vec();
    message.extend_from_slice(&3u32.to_le_bytes());
    message.extend_from_slice(&[0; 48]);
    message.extend_from_slice(&flags.to_le_bytes());
    if flags & VERSION != 0 {
        message.extend_from_slice(&NTLM_VERSION);
    }
    let mic_offset = message.len();
    message.extend_from_slice(&[0; 16]);
    for (offset, value) in [
        (12, lm_response.as_slice()),
        (20, nt_response.as_slice()),
        (28, utf16(&account.domain).as_slice()),
        (36, utf16(&account.user).as_slice()),
        (44, &[][..]),
        (52, encrypted_key.as_slice()),
    ] {
        let length =
            u16::try_from(value.len()).map_err(|_| invalid("NTLM field exceeds 65535 bytes"))?;
        let position = message.len() as u32;
        message[offset..offset + 2].copy_from_slice(&length.to_le_bytes());
        message[offset + 2..offset + 4].copy_from_slice(&length.to_le_bytes());
        message[offset + 4..offset + 8].copy_from_slice(&position.to_le_bytes());
        message.extend_from_slice(value);
    }
    let transcript = [initial, challenge, &message].concat();
    let mic = hmac_md5(&exported_key, &transcript)?;
    message[mic_offset..mic_offset + 16].copy_from_slice(&mic);
    let security = Security::new(&exported_key, exchange);
    wipe(&mut exported_key);
    Ok((message, security?))
}

fn security_buffer(message: &[u8], start: usize, minimum: usize) -> io::Result<&[u8]> {
    let length = usize::from(u16::from_le_bytes([message[start], message[start + 1]]));
    let offset = le32(&message[start + 4..start + 8]) as usize;
    if length == 0 || offset < minimum {
        return Err(invalid("missing NTLM challenge target info"));
    }
    offset
        .checked_add(length)
        .and_then(|end| message.get(offset..end))
        .ok_or_else(|| invalid("invalid NTLM target info offset"))
}

fn target_info(mut info: &[u8], host: &str) -> io::Result<(Vec<u8>, Option<[u8; 8]>)> {
    let mut result = Vec::new();
    let mut timestamp = None;
    let mut flags = None;
    loop {
        if info.len() < 4 {
            return Err(invalid("truncated NTLM target info"));
        }
        let kind = u16::from_le_bytes([info[0], info[1]]);
        let len = usize::from(u16::from_le_bytes([info[2], info[3]]));
        if info.len() < 4 + len {
            return Err(invalid("truncated NTLM AV pair"));
        }
        let value = &info[4..4 + len];
        info = &info[4 + len..];
        match kind {
            0 if value.is_empty() && info.is_empty() => break,
            0 => return Err(invalid("invalid NTLM AV terminator")),
            6 if value.len() == 4 && flags.is_none() => flags = Some(le32(value)),
            7 if value.len() == 8 && timestamp.is_none() => {
                timestamp = Some(
                    value
                        .try_into()
                        .map_err(|_| invalid("invalid NTLM timestamp"))?,
                );
                av_pair(&mut result, kind, value);
            }
            6 | 7 => return Err(invalid("invalid or duplicate NTLM AV value")),
            9 | 10 => {} // The client supplies its own target name and channel binding.
            _ => av_pair(&mut result, kind, value),
        }
    }
    av_pair(&mut result, 6, &(flags.unwrap_or(0) | 2).to_le_bytes()); // MIC present.
    av_pair(&mut result, 9, &utf16(&format!("TERMSRV/{}", host)));
    // CredSSP binds the TLS public key itself after NTLM. There is no separate NTLM CBT.
    av_pair(&mut result, 10, &[0; 16]);
    av_pair(&mut result, 0, &[]);
    if result.len() > 32_768 {
        return Err(invalid("NTLM target info is too large"));
    }
    Ok((result, timestamp))
}

fn av_pair(bytes: &mut Vec<u8>, kind: u16, value: &[u8]) {
    bytes.extend_from_slice(&kind.to_le_bytes());
    bytes.extend_from_slice(&(value.len() as u16).to_le_bytes());
    bytes.extend_from_slice(value);
}

type Responses = ([u8; 24], Vec<u8>, [u8; 16]);

fn make_responses(
    key: &[u8; 16],
    server: &[u8],
    nonce: [u8; 8],
    timestamp: Option<[u8; 8]>,
    target: &[u8],
) -> io::Result<Responses> {
    let mut lm = [0; 24];
    let time = match timestamp {
        Some(time) => time,
        None => {
            lm[..16].copy_from_slice(&hmac_md5(key, &[server, &nonce].concat())?);
            lm[16..].copy_from_slice(&nonce);
            let elapsed = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| invalid("invalid local NTLM clock"))?;
            ((elapsed.as_secs() + 11_644_473_600) * 10_000_000
                + u64::from(elapsed.subsec_nanos()) / 100)
                .to_le_bytes()
        }
    };
    let mut blob = vec![1, 1, 0, 0, 0, 0, 0, 0];
    blob.extend_from_slice(&time);
    blob.extend_from_slice(&nonce);
    blob.extend_from_slice(&[0; 4]);
    blob.extend_from_slice(target);
    blob.extend_from_slice(&[0; 4]);
    let proof = hmac_md5(key, &[server, &blob].concat())?;
    let base_key = hmac_md5(key, &proof)?;
    Ok((lm, [&proof[..], &blob].concat(), base_key))
}

fn le32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

pub struct Security {
    sender: Direction,
    receiver: Direction,
}

impl Security {
    fn new(key: &[u8; 16], exchange: bool) -> io::Result<Self> {
        Ok(Self {
            sender: Direction::new(key, b"client-to-server", exchange)?,
            receiver: Direction::new(key, b"server-to-client", exchange)?,
        })
    }

    pub fn seal(&mut self, plaintext: &[u8]) -> io::Result<Vec<u8>> {
        let mut ciphertext = plaintext.to_vec();
        self.sender.cipher.apply(&mut ciphertext);
        let signature = self.sender.signature(plaintext)?;
        Ok([&signature[..], &ciphertext].concat())
    }

    pub fn unseal(&mut self, packet: &[u8]) -> io::Result<Vec<u8>> {
        if packet.len() < 16 {
            return Err(invalid("truncated NTLM sealed message"));
        }
        let mut plaintext = packet[16..].to_vec();
        self.receiver.cipher.apply(&mut plaintext);
        let expected = self.receiver.signature(&plaintext)?;
        if !equal(&packet[..16], &expected) {
            wipe(&mut plaintext);
            return Err(invalid("NTLM sealed message failed integrity verification"));
        }
        Ok(plaintext)
    }
}

struct Direction {
    key: [u8; 16],
    cipher: Rc4,
    sequence: u32,
    exchange: bool,
}

impl Direction {
    fn new(key: &[u8; 16], direction: &[u8], exchange: bool) -> io::Result<Self> {
        let mut input = [
            &key[..],
            b"session key to ",
            direction,
            b" signing key magic constant\0",
        ]
        .concat();
        let signing = md5(&input);
        wipe(&mut input);
        let mut input = [
            &key[..],
            b"session key to ",
            direction,
            b" sealing key magic constant\0",
        ]
        .concat();
        let sealing = md5(&input);
        wipe(&mut input);
        let mut sealing = sealing?;
        let cipher = Rc4::new(&sealing);
        wipe(&mut sealing);
        Ok(Self {
            key: signing?,
            cipher,
            sequence: 0,
            exchange,
        })
    }

    fn signature(&mut self, message: &[u8]) -> io::Result<[u8; 16]> {
        let sequence = self.sequence.to_le_bytes();
        let mut input = [&sequence[..], message].concat();
        let digest = hmac_md5(&self.key, &input);
        wipe(&mut input);
        let digest = digest?;
        let mut signature = [0; 16];
        signature[..4].copy_from_slice(&1u32.to_le_bytes());
        signature[4..12].copy_from_slice(&digest[..8]);
        if self.exchange {
            self.cipher.apply(&mut signature[4..12]);
        }
        signature[12..].copy_from_slice(&sequence);
        self.sequence = self.sequence.wrapping_add(1);
        Ok(signature)
    }
}

impl Drop for Direction {
    fn drop(&mut self) {
        wipe(&mut self.key);
    }
}

#[cfg(test)]
mod tests {
    use super::{hmac_md5, md4, utf16, Direction, Security};

    #[test]
    fn ntlm_v2_password_vector() {
        // [MS-NLMP] 4.2.4, User / Domain / Password.
        let hash = md4(&utf16("Password")).unwrap();
        assert_eq!(
            hash,
            [
                0xa4, 0xf4, 0x9c, 0x40, 0x65, 0x10, 0xbd, 0xca, 0xb6, 0x82, 0x4e, 0xe7, 0xc3, 0x0f,
                0xd8, 0x52,
            ]
        );
        assert_eq!(
            hmac_md5(&hash, &utf16("USERDomain")).unwrap(),
            [
                0x0c, 0x86, 0x8a, 0x40, 0x3b, 0xfd, 0x7a, 0x93, 0xa3, 0x00, 0x1e, 0xf2, 0x2e, 0xf0,
                0x2e, 0x3f,
            ]
        );
    }

    #[test]
    fn refuses_a_modified_credssp_server_proof() {
        let key = [0x19; 16];
        let mut peer = Direction::new(&key, b"server-to-client", true).unwrap();
        let message = [0x75; 32];
        let mut body = message;
        peer.cipher.apply(&mut body);
        let signature = peer.signature(&message).unwrap();
        let mut packet = [&signature[..], &body[..]].concat();

        let mut valid = Security::new(&key, true).unwrap();
        assert_eq!(valid.unseal(&packet).unwrap().as_slice(), &message);
        packet[24] ^= 1;
        let mut invalid = Security::new(&key, true).unwrap();
        assert!(invalid.unseal(&packet).is_err());
    }
}
