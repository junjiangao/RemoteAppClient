mod asn1;
mod crypto;
mod ntlm;

use super::{invalid, tls};
use crate::session::validate_value;
use asn1::{element, integer, only, read_sequence, wrap};
use crypto::{equal, random, read_terminal_password, sha256, wipe};
use std::fs::File;
use std::io::{self, BufRead, Read, Write};

const VERSION: u8 = 6;
const PASSWORD_LIMIT: usize = 4096;

#[derive(PartialEq, Eq)]
pub struct Account {
    pub user: String,
    pub domain: String,
}

impl Account {
    pub fn parse(user: Option<&str>, domain: Option<&str>) -> Result<Option<Self>, String> {
        let user = match user {
            Some(user) if !user.trim().is_empty() => user,
            Some(_) => return Err("username must be nonempty".to_owned()),
            None if domain.is_some() => return Err("a domain requires a username".to_owned()),
            None => return Ok(None),
        };
        let (user, domain) = match user.split_once('\\') {
            Some((prefix, user)) if !prefix.is_empty() && !user.is_empty() => {
                if domain.map_or(false, |domain| !domain.eq_ignore_ascii_case(prefix)) {
                    return Err("username and domain options disagree".to_owned());
                }
                (user, prefix)
            }
            Some(_) => return Err("expected DOMAIN\\username".to_owned()),
            None => (user, domain.unwrap_or("")),
        };
        for value in [user, domain] {
            validate_value("account", value)?;
            if value.contains('\\') || value.encode_utf16().count() > 256 {
                return Err("invalid Windows account component".to_owned());
            }
        }
        Ok(Some(Self {
            user: user.to_owned(),
            domain: domain.to_owned(),
        }))
    }
}

pub struct Password(Vec<u8>);

impl Password {
    pub fn prompt() -> Result<Self, String> {
        File::open("/dev/tty")
            .map_err(|_| "no terminal available; use --password-stdin".to_owned())?;
        let mut password = Self(vec![0; PASSWORD_LIMIT + 1]);
        let length = read_terminal_password(&mut password.0).map_err(|err| err.to_string())?;
        wipe(&mut password.0[length..]);
        password.0.truncate(length);
        password.check()
    }

    pub fn read_stdin() -> Result<Self, String> {
        let mut password = Self(Vec::new());
        io::stdin()
            .lock()
            .take((PASSWORD_LIMIT + 2) as u64)
            .read_until(b'\n', &mut password.0)
            .map_err(|err| format!("read password from stdin: {}", err))?;
        if password.0.is_empty() {
            return Err("expected a password line on stdin".to_owned());
        }
        if password.0.last() == Some(&b'\n') {
            password.0.pop();
            if password.0.last() == Some(&b'\r') {
                password.0.pop();
            }
        }
        password.check()
    }

    fn check(self) -> Result<Self, String> {
        if self.0.len() > PASSWORD_LIMIT || self.0.contains(&0) || self.text().is_err() {
            return Err("password must be valid UTF-8, at most 4096 bytes".to_owned());
        }
        Ok(self)
    }

    fn text(&self) -> io::Result<&str> {
        std::str::from_utf8(&self.0).map_err(|_| invalid("invalid password encoding"))
    }
}

impl Drop for Password {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

pub fn authenticate(
    stream: &mut tls::Stream,
    host: &str,
    account: &Account,
    password: &Password,
    early_authorization: bool,
) -> io::Result<()> {
    let public_key = stream.peer_public_key()?;
    let initial = ntlm::negotiate();
    stream.write_all(&request(&[(0xa1, &nego_token(&initial))]))?;

    let challenge = read_sequence(stream)?;
    let challenge = response(&challenge)?;
    let token = challenge
        .token
        .ok_or_else(|| invalid("CredSSP server omitted the NTLM challenge"))?;
    if !token.starts_with(ntlm::SIGNATURE) {
        return Err(invalid("CredSSP server did not negotiate direct NTLMv2"));
    }
    let (answer, mut security) =
        ntlm::authenticate(&initial, token, account, password.text()?, host)?;
    let nonce = random::<32>()?;
    let client_hash = binding(
        b"CredSSP Client-To-Server Binding Hash\0",
        &nonce,
        &public_key,
    )?;
    let client_binding = security.seal(&client_hash)?;
    stream.write_all(&request(&[
        (0xa1, &nego_token(&answer)),
        (0xa3, &wrap(4, &client_binding)),
        (0xa5, &wrap(4, &nonce)),
    ]))?;

    let reply = read_sequence(stream)
        .map_err(|err| super::context("read server authentication proof", err))?;
    let reply = response(&reply)?;
    if reply.version != challenge.version {
        return Err(invalid("server changed its CredSSP protocol version"));
    }
    let signed = reply
        .binding
        .ok_or_else(|| invalid("CredSSP server omitted TLS public-key binding"))?;
    let actual = security.unseal(signed)?;
    let expected = binding(
        b"CredSSP Server-To-Client Binding Hash\0",
        &nonce,
        &public_key,
    )?;
    if !equal(&actual, &expected) {
        return Err(invalid("CredSSP server TLS public-key binding mismatch"));
    }

    let mut credentials = password_credentials(account, password.text()?);
    let sealed = security.seal(&credentials);
    wipe(&mut credentials);
    stream.write_all(&request(&[(0xa2, &wrap(4, &sealed?))]))?;
    if early_authorization {
        let mut result = [0; 4];
        stream.read_exact(&mut result)?;
        if result != [0; 4] {
            return Err(denied(u32::from_le_bytes(result)));
        }
    }
    Ok(())
}

fn request(fields: &[(u8, &[u8])]) -> Vec<u8> {
    let mut body = vec![0xa0, 3, 2, 1, VERSION];
    for (tag, data) in fields {
        body.extend(wrap(*tag, data));
    }
    wrap(0x30, &body)
}

fn nego_token(token: &[u8]) -> Vec<u8> {
    wrap(0x30, &wrap(0x30, &wrap(0xa0, &wrap(4, token))))
}

#[derive(Default)]
struct Response<'a> {
    version: u32,
    token: Option<&'a [u8]>,
    binding: Option<&'a [u8]>,
}

fn response(mut bytes: &[u8]) -> io::Result<Response<'_>> {
    let mut response = Response::default();
    let mut prior = 0x9f;
    while !bytes.is_empty() {
        let (tag, field) = element(&mut bytes)?;
        if tag <= prior {
            return Err(invalid("invalid CredSSP response field order"));
        }
        prior = tag;
        match tag {
            0xa0 => response.version = integer(field)?,
            0xa1 => {
                let inner = only(only(only(field, 0x30)?, 0x30)?, 0xa0)?;
                response.token = Some(only(inner, 4)?);
            }
            0xa3 => response.binding = Some(only(field, 4)?),
            0xa4 => {
                let code = integer(field)?;
                if code != 0 {
                    return Err(denied(code));
                }
            }
            // Some peers echo the nonce. Verify the signed binding against the locally generated nonce.
            0xa5 if only(field, 4)?.len() == 32 => {}
            _ => {
                return Err(invalid(format!(
                    "unexpected CredSSP response field {:#x}",
                    tag
                )))
            }
        }
    }
    if response.version < 5 {
        return Err(invalid(
            "server must support CredSSP v5 or later with nonce binding",
        ));
    }
    Ok(response)
}

fn denied(code: u32) -> io::Error {
    let reason = match code {
        0xc000006d | 0xc000006a => "Windows rejected the account or password",
        0xc0000234 => "Windows account is locked",
        0xc0000072 => "Windows account is disabled",
        0xc0000071 => "Windows password has expired",
        5 | 0xc000015b => "Windows denied Remote Desktop logon",
        _ => "Windows authentication rejected",
    };
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{} ({:#010x})", reason, code),
    )
}

fn binding(label: &[u8], nonce: &[u8; 32], key: &[u8]) -> io::Result<[u8; 32]> {
    sha256(&[label, nonce, key].concat())
}

fn password_credentials(account: &Account, password: &str) -> Vec<u8> {
    let mut fields = Vec::new();
    for (tag, value) in [
        (0xa0, account.domain.as_str()),
        (0xa1, account.user.as_str()),
        (0xa2, password),
    ] {
        let mut text = utf16(value);
        let mut octets = wrap(4, &text);
        wipe(&mut text);
        let mut field = wrap(tag, &octets);
        wipe(&mut octets);
        fields.extend_from_slice(&field);
        wipe(&mut field);
    }
    let mut pass = wrap(0x30, &fields);
    wipe(&mut fields);
    let mut pass_octets = wrap(4, &pass);
    wipe(&mut pass);
    let mut body = vec![0xa0, 3, 2, 1, 1]; // TSCredentials credType = TSPasswordCreds
    let mut pass_field = wrap(0xa1, &pass_octets);
    wipe(&mut pass_octets);
    body.extend_from_slice(&pass_field);
    wipe(&mut pass_field);
    let credentials = wrap(0x30, &body);
    wipe(&mut body);
    credentials
}

fn utf16(value: &str) -> Vec<u8> {
    value.encode_utf16().flat_map(u16::to_le_bytes).collect()
}
