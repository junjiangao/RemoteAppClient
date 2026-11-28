mod active;
mod app_windows;
mod auth;
mod bitmap;
mod fast_path;
mod graphics;
mod input;
mod mcs;
mod rail;
mod settings;
mod tls;
mod transport;
mod windows;
mod x11;

use crate::session::{Application, Endpoint};
use crate::shared::{self, NativeRequest, Owner};
pub use auth::{Account, Password};
pub use settings::ClientSettings;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};
use transport::{Deadline, Keepalive, Socket};

const PROTOCOL_RDP: u32 = 0;
const PROTOCOL_SSL: u32 = 1;
const PROTOCOL_HYBRID: u32 = 2;
const PROTOCOL_HYBRID_EX: u32 = 8;

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum ProbeDepth {
    Negotiation,
    Tls,
    Mcs,
    Active,
}

pub struct Timing {
    pub connect: Duration,
    pub response: Duration,
    pub retries: u8,
    pub keepalive: Keepalive,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            response: Duration::from_secs(10),
            retries: 2,
            keepalive: Keepalive::default(),
        }
    }
}

pub struct Setup<'a> {
    pub ca_file: Option<&'a Path>,
    pub timing: &'a Timing,
    pub client: &'a ClientSettings,
    pub window_info: bool,
    pub render_windows: bool,
}

#[derive(Clone, Copy)]
enum Mode {
    Probe(ProbeDepth),
    RemoteApp,
    Desktop,
}

enum Established {
    Report(String),
    Rail {
        report: String,
        stream: tls::Stream,
        joined: mcs::Joined,
        rail: rail::Client,
        channel: u16,
    },
    Desktop {
        report: String,
        stream: tls::Stream,
        joined: mcs::Joined,
        share_id: u32,
        input_flags: u16,
        graphics: Box<graphics::Graphics>,
    },
}

pub fn probe(
    endpoint: &Endpoint,
    depth: ProbeDepth,
    setup: &Setup<'_>,
    launches: &[Application],
    owner: Option<&mut Owner>,
    login: Option<(&Account, Password)>,
) -> Result<i32, String> {
    for app in launches {
        shared::validate(app)?;
    }
    let display = if setup.render_windows {
        Some(x11::Connection::open().map_err(|error| error.to_string())?)
    } else {
        None
    };
    let timing = setup.timing;
    let mode = if launches.is_empty() && owner.is_none() {
        Mode::Probe(depth)
    } else {
        Mode::RemoteApp
    };
    let connection = connect(
        endpoint,
        mode,
        setup,
        owner.as_ref().map(|_| timing.keepalive),
        login,
    )
    .map_err(|error| {
        for app in launches {
            eprintln!("RAIL {} not sent (session setup failed)", app.program);
        }
        error
    })?;

    match connection {
        Established::Report(report) => {
            println!("{}", report);
            Ok(0)
        }
        Established::Rail {
            report,
            mut stream,
            joined,
            mut rail,
            channel,
        } => {
            println!("{}", report);
            let rejected = send_launches(
                &mut stream,
                &mut rail,
                &joined,
                channel,
                launches,
                timing.response,
            )?;
            if let Some(owner) = owner {
                let started = Instant::now();
                println!(
                    "Native session held. TCP keepalive after {} s idle, {} s between probes, {} probes.",
                    timing.keepalive.idle, timing.keepalive.interval, timing.keepalive.probes,
                );
                hold_rail(
                    &mut stream,
                    &mut rail,
                    &joined,
                    channel,
                    owner,
                    timing.response,
                    display.as_ref(),
                )
                .map_err(|error| {
                    format!(
                        "native session ended after {} s: {}",
                        started.elapsed().as_secs(),
                        error
                    )
                })?;
            }
            Ok(i32::from(rejected))
        }
        Established::Desktop { .. } => Err("unexpected desktop session in probe mode".to_owned()),
    }
}

pub fn view(
    endpoint: &Endpoint,
    setup: &Setup<'_>,
    keepalive: bool,
    login: Option<(&Account, Password)>,
) -> Result<i32, String> {
    let display = x11::Connection::open().map_err(|error| error.to_string())?;
    let (report, mut stream, joined, share_id, input_flags, mut graphics) = match connect(
        endpoint,
        Mode::Desktop,
        setup,
        keepalive.then_some(setup.timing.keepalive),
        login,
    )? {
        Established::Desktop {
            report,
            stream,
            joined,
            share_id,
            input_flags,
            graphics,
        } => (report, stream, joined, share_id, input_flags, graphics),
        _ => return Err("desktop session did not activate".to_owned()),
    };
    let title = format!("RemoteAppClient - {}", endpoint.address());
    let mut window = display
        .window(
            graphics.bounds,
            graphics::Viewport::desktop(graphics.bounds),
            &title,
            None,
        )
        .map_err(|error| error.to_string())?;
    println!("{}", report);

    let mut input = input::Queue::new(input_flags);
    let mut focused = false;
    loop {
        let mut repaint = false;
        for _ in 0..display.pending().min(128) {
            if let Some((id, event)) = display.next_event() {
                use x11::WindowEvent;
                if id != window.id() {
                    continue;
                }
                match event {
                    WindowEvent::Close | WindowEvent::Destroyed => {
                        if matches!(event, WindowEvent::Destroyed) {
                            window.destroyed();
                        }
                        input.release_all();
                        stream.set_deadline(Deadline::after(Duration::from_secs(1)));
                        let _ = input.send(&mut stream, &joined, share_id);
                        let _ = mcs::disconnect(&mut stream);
                        return Ok(0);
                    }
                    WindowEvent::Expose => repaint = true,
                    WindowEvent::Focus(value) if focused != value => {
                        focused = value;
                        window.input(event, &mut input);
                    }
                    WindowEvent::Focus(_) => {}
                    WindowEvent::Key { .. } if !focused => {}
                    _ => window.input(event, &mut input),
                }
            }
        }
        if !input.is_empty() {
            stream.set_deadline(Deadline::after(setup.timing.response));
            input
                .send(&mut stream, &joined, share_id)
                .map_err(|error| format!("sending desktop input: {}", error))?;
        }
        let damage = graphics.take_damage();
        if let Some(region) = if repaint {
            Some(graphics.bounds)
        } else {
            damage
        } {
            window.present(&graphics.pixels, region);
        }
        let activity = stream
            .wait_for_activity(
                None,
                Some((display.fd(), display.pending() != 0)),
                false,
                None,
            )
            .map_err(|error| format!("waiting for desktop events: {}", error))?;
        if activity.socket {
            stream.set_deadline(Deadline::after(setup.timing.response));
            let result = match joined.receive_data(&mut stream) {
                Ok(mcs::Incoming::Channel(channel, packet)) if channel == joined.global_channel => {
                    active::update_desktop(&packet, share_id, &mut graphics)
                }
                Ok(mcs::Incoming::Channel(_, _)) => {
                    Err(invalid("unexpected MCS channel in desktop session"))
                }
                Ok(mcs::Incoming::FastPath(packet)) => graphics.fast_path(&packet),
                Err(error) => Err(error),
            };
            result.map_err(|error| format!("native desktop session ended: {}", error))?;
        }
    }
}

fn connect(
    endpoint: &Endpoint,
    mode: Mode,
    setup: &Setup<'_>,
    keepalive: Option<Keepalive>,
    login: Option<(&Account, Password)>,
) -> Result<Established, String> {
    let address = endpoint.address();
    let timing = setup.timing;
    let mut attempt = 0;
    loop {
        match establish(
            endpoint,
            mode,
            setup,
            keepalive,
            Deadline::after(timing.connect),
            login
                .as_ref()
                .map(|(account, password)| (*account, password)),
        ) {
            Ok(connection) => return Ok(connection),
            Err(error) if transient(&error) && attempt < timing.retries => {
                let delay = Duration::from_millis((250 << attempt).min(2000));
                attempt += 1;
                eprintln!(
                    "{}: {}. Retry {}/{} in {} ms.",
                    address,
                    error,
                    attempt,
                    timing.retries,
                    delay.as_millis()
                );
                thread::sleep(delay);
            }
            Err(error) => {
                return Err(format!(
                    "{}: {} ({} attempt(s))",
                    address,
                    error,
                    attempt + 1
                ))
            }
        }
    }
}

fn establish(
    endpoint: &Endpoint,
    mode: Mode,
    setup: &Setup<'_>,
    keepalive: Option<Keepalive>,
    deadline: Deadline,
    login: Option<(&Account, &Password)>,
) -> io::Result<Established> {
    let depth = match mode {
        Mode::Probe(depth) => depth,
        Mode::RemoteApp | Mode::Desktop => ProbeDepth::Active,
    };
    let address = endpoint.address();
    let host = endpoint.host();
    let mut stream =
        Socket::connect(&address, deadline).map_err(|err| context("TCP connection", err))?;
    if let Some(keepalive) = keepalive {
        stream
            .enable_keepalive(keepalive)
            .map_err(|err| context("configure TCP keepalive", err))?;
    }
    let requested = if login.is_some() {
        PROTOCOL_HYBRID | PROTOCOL_HYBRID_EX
    } else if matches!(depth, ProbeDepth::Mcs | ProbeDepth::Active) {
        PROTOCOL_SSL
    } else {
        PROTOCOL_SSL | PROTOCOL_HYBRID | PROTOCOL_HYBRID_EX
    };
    let selected =
        negotiate(&mut stream, requested).map_err(|err| context("RDP negotiation", err))?;
    let mut result = format!("{} selected {}.", address, protocol_name(selected));
    if depth == ProbeDepth::Negotiation {
        return Ok(Established::Report(format!(
            "{} Probe stopped before authentication.",
            result
        )));
    }
    if selected == PROTOCOL_RDP {
        return Err(invalid(format!("{} This probe requires TLS.", result)));
    }
    let local_ip = stream.local_addr()?.ip();
    let mut stream =
        tls::Stream::connect(stream, host, setup.ca_file).map_err(|err| context("TLS", err))?;
    if depth == ProbeDepth::Tls {
        return Ok(Established::Report(format!(
            "{} TLS established and server identity verified.",
            result
        )));
    }

    if let Some((account, password)) = login {
        auth::authenticate(
            &mut stream,
            host,
            account,
            password,
            selected == PROTOCOL_HYBRID_EX,
        )
        .map_err(|err| auth_error("CredSSP", err))?;
        result.push_str(" CredSSP authenticated.");
    }
    let setup_error = |phase, err| {
        if login.is_some() {
            auth_error(phase, err)
        } else {
            context(phase, err)
        }
    };
    let joined = mcs::connect(
        &mut stream,
        selected,
        matches!(mode, Mode::RemoteApp),
        setup.client,
    )
    .map_err(|err| setup_error("MCS", err))?;
    let result = format!(
        "{} TLS verified. MCS joined user channel {} and global channel {}.",
        result, joined.user_id, joined.global_channel,
    );
    if depth == ProbeDepth::Mcs {
        return Ok(Established::Report(result));
    }
    let mut rail = rail::Client::new(setup.window_info);
    let (display, graphics) = active::activate(
        &mut stream,
        &joined,
        local_ip,
        &mut rail,
        setup.client,
        matches!(mode, Mode::Desktop) || setup.render_windows,
    )
    .map_err(|err| setup_error("RDP activation", err))?;
    let report = format!(
        "{} RDP share {:#x} activated. Server display {}x{}, {} bpp.",
        result, display.share_id, display.width, display.height, display.bpp
    );
    if let Some(channel) = joined.rail_channel {
        let size = (display.width, display.height);
        if let Some(graphics) = graphics {
            rail.enable_rendering(display, graphics);
        }
        rail.handshake(&mut stream, &joined, channel, size)
            .map_err(|err| setup_error("RAIL handshake", err))?;
        Ok(Established::Rail {
            report,
            stream,
            joined,
            rail,
            channel,
        })
    } else if let Some(graphics) = graphics {
        Ok(Established::Desktop {
            report,
            stream,
            joined,
            share_id: display.share_id,
            input_flags: display.input_flags,
            graphics: Box::new(graphics),
        })
    } else {
        Ok(Established::Report(report))
    }
}

fn auth_error(phase: &str, error: io::Error) -> io::Error {
    // A logon may already have reached Windows. Do not retry the exchange.
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{}: {}", phase, error),
    )
}

fn hold_rail(
    stream: &mut tls::Stream,
    rail: &mut rail::Client,
    joined: &mcs::Joined,
    channel: u16,
    owner: &mut Owner,
    timeout: Duration,
    display: Option<&x11::Connection>,
) -> Result<(), String> {
    let mut watch = match owner.watch_queue() {
        Ok(watch) => Some(watch),
        Err(error) => {
            eprintln!(
                "could not watch native queue: {}. Using short polling.",
                error
            );
            None
        }
    };
    let mut gui = if let Some(display) = display {
        let (_, rendering) = rail.render_state().ok_or("missing RemoteApp framebuffer")?;
        Some(app_windows::AppWindows::new(display, rendering))
    } else {
        None
    };
    let mut queue_ready = true;
    let mut batch = None::<VecDeque<NativeRequest>>;
    let mut pending = None::<(Application, Deadline)>;
    loop {
        let deadline = pending.as_ref().map(|(_, deadline)| *deadline);
        if let Some(deadline) = deadline {
            deadline
                .remaining()
                .map_err(|error| rail_wait_error(&pending, error))?;
        }
        if let Some(gui) = &mut gui {
            gui.service(
                stream,
                joined,
                rail,
                channel,
                deadline.unwrap_or_else(|| Deadline::after(timeout)),
            )
            .map_err(|error| rail_wait_error(&pending, context("RemoteApp windows", error)))?;
        }
        if pending.is_none() {
            if batch.is_none() && queue_ready {
                batch = owner.read_current_batch()?.map(VecDeque::from);
                queue_ready = false;
            }
            if let Some(requests) = &mut batch {
                if let Some(request) = requests.pop_front() {
                    // Advance before sending a request that must never be repeated after a failure.
                    owner.advance_app();
                    let deadline = Deadline::after(timeout);
                    stream.set_deadline(deadline);
                    match request {
                        NativeRequest::Launch(app) => {
                            rail.send_execute(stream, joined, channel, &app)
                                .map_err(|error| {
                                    format!("RAIL {} outcome unknown: {}", app.program, error)
                                })?;
                            pending = Some((app, deadline));
                        }
                        NativeRequest::CloseWindow(id) => {
                            match rail.close_window(stream, joined, channel, id) {
                                Ok(true) => println!("RAIL window {:#x} close requested", id),
                                Ok(false) => eprintln!("RAIL window {:#x} close not sent (unknown window or already requested)", id),
                                Err(error) => return Err(format!("RAIL window {:#x} close outcome unknown: {}", id, error)),
                            }
                            continue;
                        }
                    }
                } else {
                    owner.advance_batch()?;
                    batch = None;
                    queue_ready = true;
                    continue;
                }
            }
        }
        let deadline = pending.as_ref().map(|(_, deadline)| *deadline);
        let activity = stream
            .wait_for_activity(
                watch.as_ref().map(AsRawFd::as_raw_fd),
                display.map(|display| (display.fd(), display.pending() != 0)),
                watch.is_none(),
                deadline,
            )
            .map_err(|error| rail_wait_error(&pending, error))?;
        if activity.queue {
            queue_ready = true;
            if let Some(queue) = &mut watch {
                queue
                    .drain()
                    .map_err(|error| rail_wait_error(&pending, error))?;
            }
        }
        if activity.socket {
            stream.set_deadline(deadline.unwrap_or_else(|| Deadline::after(timeout)));
            let result = rail
                .session_update(stream, joined, channel, pending.is_some())
                .map_err(|error| rail_wait_error(&pending, error))?;
            if let Some((result, raw)) = result {
                if let Some((app, _)) = pending.take() {
                    println!("{}", launch_result(&app, result, raw));
                }
            }
        }
    }
}

fn rail_wait_error(pending: &Option<(Application, Deadline)>, error: io::Error) -> String {
    match pending {
        Some((app, _)) => format!("RAIL {} outcome unknown: {}", app.program, error),
        None => format!("RAIL session ended: {}", error),
    }
}

fn send_launches(
    stream: &mut tls::Stream,
    rail: &mut rail::Client,
    joined: &mcs::Joined,
    channel: u16,
    apps: &[Application],
    timeout: Duration,
) -> Result<bool, String> {
    let mut rejected = false;
    for (index, app) in apps.iter().enumerate() {
        match execute(stream, rail, joined, channel, app, timeout) {
            Ok(accepted) => rejected |= !accepted,
            Err(error) => {
                for pending in &apps[index + 1..] {
                    eprintln!("RAIL {} not sent (session ended)", pending.program);
                }
                return Err(error);
            }
        }
    }
    Ok(rejected)
}

fn execute(
    stream: &mut tls::Stream,
    rail: &mut rail::Client,
    joined: &mcs::Joined,
    channel: u16,
    app: &Application,
    timeout: Duration,
) -> Result<bool, String> {
    stream.set_deadline(Deadline::after(timeout));
    match rail.execute(stream, joined, channel, app) {
        Ok((result, raw)) => {
            println!("{}", launch_result(app, result, raw));
            Ok(result == 0)
        }
        Err(err) => Err(format!("RAIL {} outcome unknown: {}", app.program, err)),
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn context(phase: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {}", phase, error))
}

fn transient(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
    )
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

fn protocol_name(protocol: u32) -> &'static str {
    match protocol {
        PROTOCOL_SSL => "TLS",
        PROTOCOL_HYBRID => "CredSSP (NLA)",
        PROTOCOL_HYBRID_EX => "CredSSP (NLA) with Early User Authorization",
        _ => "Standard RDP Security",
    }
}

fn negotiate(stream: &mut Socket, protocols: u32) -> io::Result<u32> {
    // [MS-RDPBCGR] 2.2.1.1: TPKT, X.224 Connection Request, RDP_NEG_REQ.
    let mut request = [
        3, 0, 0, 19, // TPKT header
        14, 0xe0, 0, 0, 0, 0, 0, // X.224 Class 0 Connection Request
        1, 0, 8, 0, 0, 0, 0, 0, // RDP_NEG_REQ
    ];
    request[15..].copy_from_slice(&protocols.to_le_bytes());
    stream
        .write_all(&request)
        .map_err(|err| context("send X.224 Connection Request", err))?;

    // [MS-RDPBCGR] 2.2.1.2: the confirm has only one optional 8-byte structure.
    let mut header = [0; 4];
    stream
        .read_exact(&mut header)
        .map_err(|err| context("read TPKT header", err))?;
    let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
    if header[0] != 3 || !matches!(length, 11 | 19) {
        return Err(invalid("invalid TPKT header for X.224 Connection Confirm"));
    }

    let mut confirm = [0; 15];
    let confirm = &mut confirm[..length - header.len()];
    stream
        .read_exact(confirm)
        .map_err(|err| context("read X.224 Connection Confirm", err))?;
    if usize::from(confirm[0]) != confirm.len() - 1 || confirm[1] != 0xd0 {
        return Err(invalid("invalid X.224 Connection Confirm"));
    }
    let negotiation = &confirm[7..];
    if negotiation.is_empty() {
        return Ok(PROTOCOL_RDP);
    }
    if negotiation[2..4] != [8, 0] {
        return Err(invalid("invalid RDP negotiation packet length"));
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
        2 => Err(invalid(format!(
            "server selected an unrequested security protocol ({:#x})",
            protocol
        ))),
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
            Err(invalid(format!(
                "server rejected negotiation ({:#x}): {}",
                protocol, reason
            )))
        }
        _ => Err(invalid("invalid RDP negotiation packet type")),
    }
}
