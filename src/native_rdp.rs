mod active;
mod mcs;
mod rail;
mod tls;

use crate::session::{Application, Endpoint};
use crate::shared::Owner;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(5);
const PROTOCOL_RDP: u32 = 0;
const PROTOCOL_SSL: u32 = 1;
const PROTOCOL_HYBRID: u32 = 2;
const PROTOCOL_HYBRID_EX: u32 = 8;
const DESKTOP_WIDTH: u16 = 1024;
const DESKTOP_HEIGHT: u16 = 768;

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum ProbeDepth {
    Negotiation,
    Tls,
    Mcs,
    Active,
}

pub fn probe(
    endpoint: &Endpoint,
    depth: ProbeDepth,
    ca_file: Option<&Path>,
    launches: &[Application],
    owner: Option<&mut Owner>,
) -> Result<(String, i32), String> {
    let address = endpoint.address();
    let mut stream = connect_socket(&address)?;
    // CredSSP must complete before MCS on servers using NLA.
    let requested = if matches!(depth, ProbeDepth::Mcs | ProbeDepth::Active) {
        PROTOCOL_SSL
    } else {
        PROTOCOL_SSL | PROTOCOL_HYBRID | PROTOCOL_HYBRID_EX
    };
    let selected = negotiate(&mut stream, requested)
        .map_err(|err| format!("RDP negotiation with {}: {}", address, err))?;
    let result = format!("{} selected {}.", address, protocol_name(selected));
    if depth == ProbeDepth::Negotiation {
        return Ok((
            format!("{} Probe stopped before authentication.", result),
            0,
        ));
    }
    if selected == PROTOCOL_RDP {
        return Err(format!("{} This probe requires TLS.", result));
    }

    let local_address = stream
        .local_addr()
        .map_err(|err| format!("get local address: {}", err))?;
    let mut stream = tls::Stream::connect(stream, endpoint.host(), ca_file)
        .map_err(|err| format!("TLS with {}: {}", address, err))?;
    if depth == ProbeDepth::Tls {
        return Ok((
            format!("{} TLS established and server identity verified.", result),
            0,
        ));
    }

    let joined = mcs::connect(&mut stream, selected, !launches.is_empty())
        .map_err(|err| format!("MCS with {}: {}", address, err))?;
    let result = format!(
        "{} TLS verified. MCS joined user channel {} and global channel {}.",
        result, joined.user_id, joined.global_channel,
    );
    if depth == ProbeDepth::Mcs {
        return Ok((result, 0));
    }
    let mut rail = rail::Client::default();
    let share_id = active::activate(&mut stream, &joined, local_address.ip(), &mut rail)
        .map_err(|err| format!("RDP activation with {}: {}", address, err))?;
    let mut report = format!("{} RDP share {:#x} activated.", result, share_id);
    let mut code = 0;
    if let Some(channel) = joined.rail_channel {
        rail.handshake(&mut stream, &joined, channel)?;
        if let Some(owner) = owner {
            println!("{}", report);
            owner.started();
            send_launches(&mut stream, &mut rail, &joined, channel, launches)?;
            return hold_rail(&mut stream, &mut rail, &joined, channel, owner);
        }
        for app in launches {
            let (result, raw) = rail.execute(&mut stream, &joined, channel, app)?;
            report.push('\n');
            report.push_str(&launch_result(app, result, raw));
            if result != 0 {
                code = 1;
            }
        }
    }
    Ok((report, code))
}

fn hold_rail(
    stream: &mut tls::Stream,
    rail: &mut rail::Client,
    joined: &mcs::Joined,
    channel: u16,
    owner: &Owner,
) -> Result<(String, i32), String> {
    let mut batch = 0;
    loop {
        if let Some(apps) = owner.read_batch(batch)? {
            send_launches(stream, rail, joined, channel, &apps)?;
            batch = batch
                .checked_add(1)
                .ok_or("RemoteApp launch batch number overflow")?;
        } else if stream
            .wait_for_input(100)
            .map_err(|err| format!("wait for RDP traffic: {}", err))?
        {
            rail.idle(stream, joined, channel)?;
        }
    }
}

fn send_launches(
    stream: &mut tls::Stream,
    rail: &mut rail::Client,
    joined: &mcs::Joined,
    channel: u16,
    apps: &[Application],
) -> Result<(), String> {
    for app in apps {
        let (result, raw) = rail.execute(stream, joined, channel, app)?;
        println!("{}", launch_result(app, result, raw));
    }
    Ok(())
}

fn launch_result(app: &Application, result: u16, raw: u32) -> String {
    let reason = match result {
        0 => "accepted",
        1 => "server is not monitoring its input desktop",
        2 => "server could not decode the request",
        3 => "blocked by server policy",
        5 => "application or path not found",
        6 => "server failed to launch the application",
        7 => "remote session is locked",
        _ => "unrecognized server result",
    };
    format!(
        "RAIL {} result={:#x} raw={:#x} ({})",
        app.program, result, raw, reason
    )
}

fn connect_socket(address: &str) -> Result<TcpStream, String> {
    let addresses = address
        .to_socket_addrs()
        .map_err(|err| format!("resolve {}: {}", address, err))?;
    let mut last_error = None;
    for addr in addresses {
        match TcpStream::connect_timeout(&addr, TIMEOUT) {
            Ok(stream) => {
                stream
                    .set_read_timeout(Some(TIMEOUT))
                    .and_then(|_| stream.set_write_timeout(Some(TIMEOUT)))
                    .map_err(|err| format!("set socket timeouts: {}", err))?;
                return Ok(stream);
            }
            Err(err) => last_error = Some(err),
        }
    }
    match last_error {
        Some(err) => Err(format!("connect to {}: {}", address, err)),
        None => Err(format!("no IP address found for {}", address)),
    }
}

fn protocol_name(protocol: u32) -> &'static str {
    match protocol {
        PROTOCOL_SSL => "TLS",
        PROTOCOL_HYBRID => "CredSSP (NLA)",
        PROTOCOL_HYBRID_EX => "CredSSP (NLA) with Early User Authorization",
        _ => "Standard RDP Security",
    }
}

fn negotiate(stream: &mut TcpStream, protocols: u32) -> Result<u32, String> {
    // [MS-RDPBCGR] 2.2.1.1: TPKT, X.224 Connection Request, RDP_NEG_REQ.
    let mut request = [
        3, 0, 0, 19, // TPKT header
        14, 0xe0, 0, 0, 0, 0, 0, // X.224 Class 0 Connection Request
        1, 0, 8, 0, 0, 0, 0, 0, // RDP_NEG_REQ
    ];
    request[15..].copy_from_slice(&protocols.to_le_bytes());
    stream
        .write_all(&request)
        .map_err(|err| format!("send X.224 Connection Request: {}", err))?;

    // [MS-RDPBCGR] 2.2.1.2: the confirm has only one optional 8-byte structure.
    let mut header = [0; 4];
    stream
        .read_exact(&mut header)
        .map_err(|err| format!("read TPKT header: {}", err))?;
    let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
    if header[0] != 3 || !matches!(length, 11 | 19) {
        return Err("invalid TPKT header for X.224 Connection Confirm".to_owned());
    }

    let mut confirm = [0; 15];
    let confirm = &mut confirm[..length - header.len()];
    stream
        .read_exact(confirm)
        .map_err(|err| format!("read X.224 Connection Confirm: {}", err))?;
    if usize::from(confirm[0]) != confirm.len() - 1 || confirm[1] != 0xd0 {
        return Err("invalid X.224 Connection Confirm".to_owned());
    }
    let negotiation = &confirm[7..];
    if negotiation.is_empty() {
        return Ok(PROTOCOL_RDP);
    }
    if negotiation[2..4] != [8, 0] {
        return Err("invalid RDP negotiation packet length".to_owned());
    }

    let protocol = u32::from_le_bytes([
        negotiation[4],
        negotiation[5],
        negotiation[6],
        negotiation[7],
    ]);
    match negotiation[0] {
        2 if protocol == PROTOCOL_RDP
            || (protocol.is_power_of_two() && protocol & protocols != 0) =>
        {
            Ok(protocol)
        }
        2 => Err(format!(
            "server selected an unrequested security protocol ({:#x})",
            protocol
        )),
        3 => {
            let reason = match protocol {
                1 => "TLS or CredSSP required",
                2 => "server allows only Standard RDP Security",
                3 => "server certificate unavailable",
                4 => "inconsistent security flags",
                5 => "CredSSP required",
                6 => "TLS client certificate required",
                7 => "Microsoft Entra authentication required",
                _ => "unknown reason",
            };
            Err(format!(
                "server rejected negotiation ({:#x}): {}",
                protocol, reason
            ))
        }
        _ => Err("invalid RDP negotiation packet type".to_owned()),
    }
}
