use std::str::FromStr;
use std::{env, net::IpAddr};

#[derive(Debug)]
pub struct Endpoint {
    host: String,
    port: Option<u16>,
}

impl Endpoint {
    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn with_default_port(mut self, port: u16) -> Self {
        self.port = self.port.or(Some(port));
        self
    }

    pub fn address(&self) -> String {
        match self.port {
            Some(port) if self.host.contains(':') => format!("[{}]:{}", self.host, port),
            Some(port) => format!("{}:{}", self.host, port),
            None if self.host.contains(':') => format!("[{}]", self.host),
            None => self.host.clone(),
        }
    }

    fn identity(&self, default_port: u16) -> (String, u16) {
        let host = match self.host.parse::<IpAddr>() {
            Ok(ip) => ip.to_string(),
            Err(_) => self.host.to_ascii_lowercase(),
        };
        (host, self.port.unwrap_or(default_port))
    }
}

impl FromStr for Endpoint {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = || "expected a host, host:port, or [IPv6]:port".to_owned();
        let (host, port) = if let Some(bracketed) = value.strip_prefix('[') {
            let (address, suffix) = bracketed.split_once(']').ok_or_else(invalid)?;
            if address.parse::<std::net::Ipv6Addr>().is_err() {
                return Err(invalid());
            }
            let port = if suffix.is_empty() {
                None
            } else {
                Some(parse_port(suffix.strip_prefix(':').ok_or_else(invalid)?)?)
            };
            (address, port)
        } else if value.parse::<IpAddr>().is_ok() {
            (value, None)
        } else if let Some((host, port)) = value.split_once(':') {
            (host, Some(parse_port(port)?))
        } else {
            (value, None)
        };

        if host.parse::<IpAddr>().is_err()
            && (host.is_empty()
                || !host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte))
                || !host.bytes().any(|byte| byte.is_ascii_alphanumeric()))
        {
            return Err(invalid());
        }

        Ok(Self {
            host: host.to_owned(),
            port,
        })
    }
}

pub fn parse_port(value: &str) -> Result<u16, String> {
    value
        .parse()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| "port must be an integer in 1..=65535".to_owned())
}

#[derive(Debug)]
pub struct Size {
    pub width: u16,
    pub height: u16,
}

impl Size {
    pub fn parse(width: &str, height: &str) -> Result<Self, String> {
        let parse_dimension = |value: &str| {
            value
                .parse::<u16>()
                .ok()
                .filter(|number| (200..=8192).contains(number))
                .ok_or_else(|| "desktop dimensions must be integers in 200..=8192".to_owned())
        };
        Ok(Self {
            width: parse_dimension(width)?,
            height: parse_dimension(height)?,
        })
    }
}

impl FromStr for Size {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (width, height) = value
            .split_once('x')
            .ok_or_else(|| "size must look like 1280x800".to_owned())?;
        Self::parse(width, height)
    }
}

#[derive(Debug)]
pub struct Application {
    pub program: String,
    pub arguments: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug)]
pub struct Gateway {
    pub endpoint: Endpoint,
    pub usage: u8,
    pub reuse_credentials: Option<bool>,
}

#[derive(Debug)]
pub struct Session {
    pub endpoint: Endpoint,
    pub user: Option<String>,
    pub domain: Option<String>,
    pub app: Option<Application>,
    pub gateway: Option<Gateway>,
    pub load_balance_info: Option<String>,
    pub size: Option<Size>,
    pub fullscreen: bool,
    pub clipboard: bool,
}

impl Session {
    pub fn new(endpoint: Endpoint) -> Self {
        Self {
            endpoint,
            user: None,
            domain: None,
            app: None,
            gateway: None,
            load_balance_info: None,
            size: None,
            fullscreen: false,
            clipboard: false,
        }
    }

    pub fn same_connection(&self, other: &Self) -> bool {
        self.connection_identity() == other.connection_identity()
    }

    pub fn sharing_identity(&self) -> Vec<u8> {
        format!(
            "{:?}\n{}",
            env::var_os("DISPLAY"),
            self.connection_identity()
        )
        .into_bytes()
    }

    fn connection_identity(&self) -> String {
        let gateway = self.gateway.as_ref().map(|gateway| {
            (
                gateway.endpoint.identity(443),
                gateway.usage,
                gateway.reuse_credentials,
            )
        });
        let user = self.user.as_deref();
        let domain = self.domain.as_deref();
        let (user, domain) = match user.and_then(|user| user.split_once('\\')) {
            Some((qualified_domain, name))
                if domain.is_none() || domain == Some(qualified_domain) =>
            {
                (Some(name), Some(qualified_domain))
            }
            _ => (user, domain),
        };
        format!(
            "{:?}",
            (
                self.endpoint.identity(3389),
                user,
                domain,
                gateway,
                &self.load_balance_info
            )
        )
    }
}

pub fn validate_value(key: &str, value: &str) -> Result<(), String> {
    if value.chars().any(char::is_control) {
        return Err(format!("{} contains a control character", key));
    }
    Ok(())
}

pub fn application_program(program: &str) -> Result<String, String> {
    validate_value("app", program)?;
    if program.trim().is_empty() || program == "||" {
        return Err("expected a nonempty application alias".to_owned());
    }
    if program.starts_with("||") || program.contains([':', '/', '\\']) {
        Ok(program.to_owned())
    } else {
        Ok(format!("||{}", program))
    }
}
