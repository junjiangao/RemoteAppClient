use crate::session::{parse_port, validate_value, Application, Gateway, Session, Size};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::path::Path;

const MAX_FILE_SIZE: u64 = 1024 * 1024;

pub fn read(path: &Path) -> Result<Session, String> {
    read_profile(path, false)
}

pub fn read_native(path: &Path) -> Result<Session, String> {
    read_profile(path, true)
}

fn read_profile(path: &Path, native: bool) -> Result<Session, String> {
    let mut bytes = Vec::new();
    let file = File::open(path).map_err(|err| format!("{}: {}", path.display(), err))?;
    if !file.metadata().map_err(|err| err.to_string())?.is_file() {
        return Err(format!("{}: expected a regular .rdp file", path.display()));
    }
    file.take(MAX_FILE_SIZE + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("{}: {}", path.display(), err))?;
    if bytes.len() as u64 > MAX_FILE_SIZE {
        return Err(format!("{}: .rdp file exceeds 1 MiB", path.display()));
    }
    parse(&bytes, native).map_err(|err| format!("{}: {}", path.display(), err))
}

fn decode(bytes: &[u8]) -> Result<String, String> {
    let little_endian = bytes.starts_with(&[0xff, 0xfe]);
    if little_endian || bytes.starts_with(&[0xfe, 0xff]) {
        let contents = &bytes[2..];
        if contents.len() % 2 != 0 {
            return Err("invalid UTF-16 .rdp file".to_owned());
        }
        let units: Vec<u16> = contents
            .chunks_exact(2)
            .map(|pair| {
                let pair = [pair[0], pair[1]];
                if little_endian {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                }
            })
            .collect();
        return String::from_utf16(&units).map_err(|_| "invalid UTF-16 .rdp file".to_owned());
    }
    let contents = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    String::from_utf8(contents.to_vec()).map_err(|_| "invalid UTF-8 .rdp file".to_owned())
}

fn parse(bytes: &[u8], native: bool) -> Result<Session, String> {
    let text = decode(bytes)?;
    let mut fields = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        let mut parts = line.splitn(3, ':');
        let key = parts.next().unwrap_or("").trim().to_ascii_lowercase();
        let expected = match key.as_str() {
            "full address"
            | "username"
            | "domain"
            | "remoteapplicationprogram"
            | "remoteapplicationcmdline"
            | "remoteapplicationname"
            | "gatewayhostname"
            | "loadbalanceinfo" => "s",
            "shell working directory" if native => "s",
            "server port"
            | "remoteapplicationmode"
            | "gatewayusagemethod"
            | "promptcredentialonce"
            | "desktopwidth"
            | "desktopheight"
            | "screen mode id" => "i",
            _ => continue,
        };
        match (parts.next(), parts.next()) {
            (Some(kind), Some(value)) if kind.eq_ignore_ascii_case(expected) => {
                validate_value(&key, value)?;
                fields.insert(key, value);
            }
            _ => return Err(format!("line {}: malformed {}", index + 1, key)),
        }
    }

    let value = |key: &str| fields.get(key).copied().filter(|value| !value.is_empty());
    let boolean = |key: &str| match value(key).map(str::trim) {
        Some("0") => Ok(Some(false)),
        Some("1") => Ok(Some(true)),
        None => Ok(None),
        _ => Err(format!("{} must be 0 or 1", key)),
    };

    let mut endpoint = value("full address")
        .ok_or_else(|| "missing full address".to_owned())?
        .trim()
        .parse::<crate::session::Endpoint>()?;
    if let Some(port) = value("server port") {
        endpoint = endpoint.with_default_port(parse_port(port.trim())?);
    }
    let mut session = Session::new(endpoint);
    session.user = value("username").map(str::to_owned);
    session.domain = value("domain").map(str::to_owned);
    session.load_balance_info = value("loadbalanceinfo").map(str::to_owned);

    let program = value("remoteapplicationprogram").filter(|program| !program.trim().is_empty());
    if boolean("remoteapplicationmode")?.unwrap_or_else(|| program.is_some()) {
        session.app = Some(Application {
            program: program
                .ok_or_else(|| "RemoteApp mode requires remoteapplicationprogram".to_owned())?
                .to_owned(),
            arguments: value("remoteapplicationcmdline").map(str::to_owned),
            name: value("remoteapplicationname").map(str::to_owned),
            workdir: value("shell working directory").map(str::to_owned),
        });
    } else {
        session.size = match (value("desktopwidth"), value("desktopheight")) {
            (Some(width), Some(height)) => Some(Size::parse(width.trim(), height.trim())?),
            (None, None) => None,
            _ => return Err("desktopwidth and desktopheight must be used together".to_owned()),
        };
        session.fullscreen = match value("screen mode id").map(str::trim) {
            Some("2") => true,
            Some("1") | None => false,
            _ => return Err("screen mode id must be 1 or 2".to_owned()),
        };
    }

    // 0 and 4 disable the gateway. 3 means the Windows client's default policy.
    match value("gatewayusagemethod").map(str::trim) {
        Some("0" | "4") => {}
        Some("1" | "2") | None => {
            if let Some(host) = value("gatewayhostname") {
                session.gateway = Some(Gateway {
                    endpoint: host
                        .trim()
                        .parse()
                        .map_err(|err| format!("gateway: {}", err))?,
                    usage: if value("gatewayusagemethod").map(str::trim) == Some("2") {
                        2
                    } else {
                        1
                    },
                    reuse_credentials: boolean("promptcredentialonce")?,
                });
            } else if value("gatewayusagemethod").is_some() {
                return Err("gatewayusagemethod requires gatewayhostname".to_owned());
            }
        }
        Some("3") if value("gatewayhostname").is_none() => {}
        Some("3") => {
            return Err(
                "gatewayusagemethod 3 requires a client policy; use 0, 1, or 2 in the profile"
                    .to_owned(),
            )
        }
        _ => return Err("invalid gatewayusagemethod".to_owned()),
    }
    Ok(session)
}

pub fn render(session: &Session) -> String {
    let mut out = String::new();
    let mut field = |key, kind, value| {
        // Writes to a String cannot fail.
        write!(out, "{}:{}:{}\r\n", key, kind, value).unwrap();
    };

    field("full address", "s", session.endpoint.address());
    for (key, value) in [
        ("username", &session.user),
        ("domain", &session.domain),
        ("loadbalanceinfo", &session.load_balance_info),
    ] {
        if let Some(value) = value {
            field(key, "s", value.clone());
        }
    }
    if let Some(size) = &session.size {
        field("desktopwidth", "i", size.width.to_string());
        field("desktopheight", "i", size.height.to_string());
    }
    if let Some(gateway) = &session.gateway {
        field("gatewayhostname", "s", gateway.endpoint.address());
        field("gatewayusagemethod", "i", gateway.usage.to_string());
        if let Some(reuse) = gateway.reuse_credentials {
            field("promptcredentialonce", "i", u8::from(reuse).to_string());
        }
    }
    if let Some(app) = &session.app {
        field("remoteapplicationmode", "i", "1".to_owned());
        field("remoteapplicationprogram", "s", app.program.clone());
        if let Some(arguments) = &app.arguments {
            field("remoteapplicationcmdline", "s", arguments.clone());
        }
        if let Some(name) = &app.name {
            field("remoteapplicationname", "s", name.clone());
        }
    }
    out
}
