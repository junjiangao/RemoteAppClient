mod backend;
mod native_rdp;
mod rdp;
mod session;
mod shared;

use backend::{Backend, Certificate, LogLevel, Performance, RunOptions};
use native_rdp::{Account, Password};
use session::{
    application_program, validate_value, windows_program_path, Application, Endpoint, Gateway,
    Session,
};
use std::env;
use std::ffi::{OsStr, OsString};
use std::os::unix::{ffi::OsStrExt, process::ExitStatusExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

const HELP: &str = "RemoteAppClient — Windows Remote Desktop and RemoteApp for Linux

Usage:
  remoteapp-client connect HOST[:PORT] [OPTIONS]
  remoteapp-client connect HOST[:PORT] --native [NATIVE OPTIONS]
  remoteapp-client app HOST[:PORT] APP [APP ...] [OPTIONS]
  remoteapp-client app --profile FILE.rdp APP [APP ...] [OPTIONS]
  remoteapp-client open FILE.rdp [FILE.rdp ...] [OPTIONS]
  remoteapp-client open FILE.rdp [FILE.rdp ...] --native [NATIVE OPTIONS]
  remoteapp-client probe HOST[:PORT] [--tls | --mcs | --active] [NATIVE OPTIONS]
  remoteapp-client probe HOST[:PORT] --active [--launch APP | --path EXE] [--args ARGS] [--workdir DIR] ...
  remoteapp-client probe HOST[:PORT] --close-window ID [--ca-file FILE]
  remoteapp-client doctor

Options:
  -u, --user USER     Account name, DOMAIN\\USER, or user@domain
  -d, --domain DOMAIN Domain for an unqualified account name
  -g, --gateway HOST  Route through an RD Gateway (optional port)
  --load-balance-info TOKEN  Use the RD Connection Broker routing token
  --app PROGRAM       Published alias or Windows path. Repeat to run multiple apps
  --path EXE          Absolute path to a program on the Windows server
  --args ARGS         Windows command line for the preceding app (--app-args)
  --standalone        Run one RemoteApp with a stock FreeRDP backend
  --size WIDTHxHEIGHT Desktop dimensions, for example 1280x800
  --fullscreen       Start the desktop in fullscreen mode
  --windowed         Override fullscreen in an imported profile
  --clipboard        Enable clipboard sharing for this session
  --cert POLICY      prompt (default), strict, or tofu
  --performance MODE balanced (default), low-bandwidth, or compatibility
  --log-level LEVEL  error, warn (default), info, or debug
  --log-dir DIR      Write separate FreeRDP logs for each session
  --help             Show help
  --version          Show version

Native options:
  --ca-file FILE              Trust a PEM CA file for the server connection
  --password-stdin            Read one password line for a new CredSSP session
  --size WIDTHxHEIGHT         Requested desktop size (default 1024x768)
  --bpp DEPTH                 Requested color depth: 8, 15, 16 (default), 24, 32
  --kbd LAYOUT                us (default), uk, de, fr, ja, zh-cn, ru, or Windows layout ID
  --network TYPE              modem, broadband-low, satellite, broadband-high, wan, or lan
  --client-hostname NAME      RDP client name (default RemoteAppClient, up to 15 UTF-16 units)
  --performance MODE          balanced, low-bandwidth, or compatibility
  --wallpaper on|off          Toggle desktop wallpaper
  --full-window-drag on|off   Toggle showing window content while dragging
  --menu-animation on|off     Toggle menu animations
  --themes on|off             Toggle visual themes
  --font-smoothing on|off     Toggle font smoothing
  --launch APP, --app APP     Launch a published app or a Windows program
  --args ARGS, --app-args ARGS  Windows command line for the preceding app
  --workdir DIR, --app-workdir DIR  Windows working directory for the preceding app
  --keep-alive                Enable TCP keepalive (hold the session for later launches in probe mode)
  --window-info               Trace RemoteApp window geometry from the session holder
  --render                    Render native RemoteApp windows in a shared X11 session
  --connect-timeout SECONDS   Deadline for each setup attempt (default 10)
  --response-timeout SECONDS  Deadline for a desktop update or RAIL launch result (default 10)
  --retries COUNT             Additional transient setup retries (default 2)
  --keepalive-idle SECONDS    TCP idle time before probes (default 30)
  --keepalive-interval SECONDS  Time between TCP probes (default 10)
  --keepalive-probes COUNT    Unanswered probes before disconnect (default 3)

Start one app or a batch. Later launches with the same connection settings
reuse the running session. Use the RemoteAppClient FreeRDP backend for sharing.
";

fn main() {
    match run(env::args_os().skip(1)) {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("remoteapp-client: {}", error);
            std::process::exit(1);
        }
    }
}

fn run(mut args: impl Iterator<Item = OsString>) -> Result<i32, String> {
    let subcommand = args.next();
    match subcommand.as_ref().and_then(|arg| arg.to_str()) {
        None if subcommand.is_none() => print!("{}", HELP),
        Some("--help" | "-h" | "help") => print!("{}", HELP),
        Some("--version" | "-V") => println!("remoteapp-client {}", env!("CARGO_PKG_VERSION")),
        Some("probe") => return probe(args),
        Some("doctor") => {
            if args.next().is_some() {
                return Err("doctor takes no arguments".to_owned());
            }
            require_display()?;
            println!("Backend: {}", Backend::find()?.describe());
            println!("DISPLAY is set");
            match Backend::find_shared() {
                Ok(backend) => println!("Shared RemoteApp backend: {}", backend.describe()),
                Err(err) => println!("Shared RemoteApp backend: {}", err),
            }
        }
        Some(command @ ("connect" | "open" | "app")) => {
            let destination = args
                .next()
                .ok_or_else(|| format!("{} requires a destination. See --help.", command))?;
            if destination == "--help" || destination == "-h" {
                print!("{}", HELP);
                return Ok(0);
            }
            let arguments: Vec<_> = args.collect();
            return match command {
                "app" => launch_apps(destination, &arguments),
                "connect" => connect(destination, &arguments),
                _ => open(destination, &arguments),
            };
        }
        _ => return Err("unknown command. See --help.".to_owned()),
    }
    Ok(0)
}

fn probe(mut args: impl Iterator<Item = OsString>) -> Result<i32, String> {
    use native_rdp::ProbeDepth;

    let destination = args.next().ok_or("probe requires HOST[:PORT]")?;
    if destination == "--help" || destination == "-h" {
        print!("{}", HELP);
        return Ok(0);
    }
    let endpoint = destination
        .to_str()
        .ok_or("host must be valid UTF-8")?
        .parse::<Endpoint>()?
        .with_default_port(3389);
    let mut depth = ProbeDepth::Negotiation;
    let mut native = NativeOptions::default();
    let mut launches = Vec::<Application>::new();
    let mut close_window = None;
    while let Some(option) = args.next() {
        match option.to_str() {
            Some("--tls" | "--mcs" | "--active") if depth != ProbeDepth::Negotiation => {
                return Err("select at most one of --tls, --mcs, and --active".to_owned());
            }
            Some("--tls") => depth = ProbeDepth::Tls,
            Some("--mcs") => depth = ProbeDepth::Mcs,
            Some("--active") => depth = ProbeDepth::Active,
            Some("--close-window") if close_window.is_none() => {
                let id = args
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or("--close-window requires a window ID")?;
                close_window = Some(
                    match id.strip_prefix("0x").or_else(|| id.strip_prefix("0X")) {
                        Some(hex) => u32::from_str_radix(hex, 16),
                        None => id.parse(),
                    }
                    .ok()
                    .filter(|id| *id != 0)
                    .ok_or("--close-window expects a nonzero decimal or hex window ID")?,
                );
            }
            Some(option @ ("--launch" | "--app" | "--path")) => {
                let program = native_value(&mut args, option)?;
                launches.push(Application {
                    program: if option == "--path" {
                        windows_program_path(&program)?
                    } else {
                        application_program(&program)?
                    },
                    arguments: None,
                    name: None,
                    workdir: None,
                });
            }
            Some(option @ ("--args" | "--app-args" | "--workdir" | "--app-workdir")) => {
                let app = launches.last_mut().ok_or_else(|| {
                    format!("{} requires a preceding --launch, --app, or --path", option)
                })?;
                let target = if matches!(option, "--args" | "--app-args") {
                    &mut app.arguments
                } else {
                    &mut app.workdir
                };
                if target.is_some() {
                    return Err(format!("a launch may have only one {} value", option));
                }
                let value = native_value(&mut args, option)?;
                validate_value(option, &value)?;
                *target = Some(value);
            }
            _ => native.apply(&option, &mut args)?,
        }
    }
    let account = native.account(None, None)?;
    if let Some(id) = close_window {
        native.validate()?;
        if depth != ProbeDepth::Negotiation
            || !launches.is_empty()
            || native.keep_alive
            || native.password_stdin
            || native.core_options
            || native.performance_options
            || native.window_info
            || native.render_windows
        {
            return Err(
                "--close-window requires an existing native session and cannot start one"
                    .to_owned(),
            );
        }
        shared::close_native_window(&endpoint, native.ca_file.as_deref(), account.as_ref(), id)?;
        println!("Submitted a close request for RAIL window {:#x}.", id);
        return Ok(0);
    }
    run_native(&endpoint, depth, &launches, &native, account.as_ref())
}

#[derive(Default)]
struct NativeOptions {
    ca_file: Option<PathBuf>,
    keep_alive: bool,
    configured_keepalive: bool,
    timing: native_rdp::Timing,
    client: native_rdp::ClientSettings,
    core_options: bool,
    performance_options: bool,
    user: Option<String>,
    domain: Option<String>,
    password_stdin: bool,
    window_info: bool,
    render_windows: bool,
}

impl NativeOptions {
    fn setup(&self) -> native_rdp::Setup<'_> {
        native_rdp::Setup {
            ca_file: self.ca_file.as_deref(),
            timing: &self.timing,
            client: &self.client,
            window_info: self.window_info,
            render_windows: self.render_windows,
        }
    }

    fn apply(
        &mut self,
        option: &OsStr,
        args: &mut impl Iterator<Item = OsString>,
    ) -> Result<(), String> {
        match option.to_str() {
            Some("--keep-alive") => self.keep_alive = true,
            Some("--window-info") => self.window_info = true,
            Some("--render") => {
                self.render_windows = true;
                self.keep_alive = true;
            }
            Some("--password-stdin") => self.password_stdin = true,
            Some(option @ ("--user" | "-u" | "--domain" | "-d")) => {
                let value = args
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .filter(|value| !value.trim().is_empty())
                    .ok_or_else(|| format!("{} requires a nonempty UTF-8 value", option))?;
                if matches!(option, "--user" | "-u") {
                    self.user = Some(value);
                } else {
                    self.domain = Some(value);
                }
            }
            Some("--ca-file") if self.ca_file.is_none() => {
                self.ca_file = Some(args.next().ok_or("--ca-file requires a PEM file")?.into());
            }
            Some(option @ ("--size" | "--bpp" | "--kbd" | "--network" | "--client-hostname")) => {
                let value = native_value(args, option)?;
                match option {
                    "--size" => self.client.set_size(&value)?,
                    "--bpp" => self.client.set_bpp(&value)?,
                    "--kbd" => self.client.set_keyboard(&value)?,
                    "--network" => self.client.set_network(&value)?,
                    _ => self.client.set_hostname(value)?,
                }
                self.core_options = true;
            }
            Some(option @ "--performance") => {
                self.client.set_performance(&native_value(args, option)?)?;
                self.performance_options = true;
            }
            Some(
                option @ ("--wallpaper" | "--full-window-drag" | "--menu-animation" | "--themes"
                | "--font-smoothing"),
            ) => {
                self.client.toggle(option, &native_value(args, option)?)?;
                self.performance_options = true;
            }
            Some(option @ ("--keepalive-idle" | "--keepalive-interval" | "--keepalive-probes")) => {
                self.configured_keepalive = true;
                match option {
                    "--keepalive-idle" => {
                        self.timing.keepalive.idle = native_number(args, option, 1, 32767)? as u16
                    }
                    "--keepalive-interval" => {
                        self.timing.keepalive.interval =
                            native_number(args, option, 1, 32767)? as u16
                    }
                    _ => self.timing.keepalive.probes = native_number(args, option, 1, 127)? as u8,
                }
            }
            Some(option @ "--connect-timeout") => {
                self.timing.connect = Duration::from_secs(native_number(args, option, 1, 120)?);
            }
            Some(option @ "--response-timeout") => {
                self.timing.response = Duration::from_secs(native_number(args, option, 1, 120)?);
            }
            Some(option @ "--retries") => {
                self.timing.retries = native_number(args, option, 0, 5)? as u8;
            }
            _ => return Err(format!("unexpected native option {:?}", option)),
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), String> {
        if self.configured_keepalive && !self.keep_alive {
            return Err("TCP keepalive settings require --keep-alive".to_owned());
        }
        Ok(())
    }

    fn account(&self, user: Option<&str>, domain: Option<&str>) -> Result<Option<Account>, String> {
        let qualified_override = self
            .user
            .as_deref()
            .map_or(false, |name| name.contains('\\'));
        let domain = if qualified_override {
            self.domain.as_deref()
        } else {
            self.domain.as_deref().or(domain)
        };
        Account::parse(self.user.as_deref().or(user), domain)
    }

    fn password(&self, account: Option<&Account>) -> Result<Option<Password>, String> {
        match (account, self.password_stdin) {
            (Some(_), true) => Password::read_stdin().map(Some),
            (Some(_), false) => Password::prompt().map(Some),
            (None, _) => Ok(None),
        }
    }
}

fn run_native(
    endpoint: &Endpoint,
    depth: native_rdp::ProbeDepth,
    launches: &[Application],
    options: &NativeOptions,
    account: Option<&Account>,
) -> Result<i32, String> {
    use native_rdp::ProbeDepth;

    options.validate()?;
    if account.is_none() && options.password_stdin {
        return Err("--password-stdin requires a username".to_owned());
    }
    if account.is_some() && !matches!(depth, ProbeDepth::Mcs | ProbeDepth::Active) {
        return Err("account login requires --mcs or --active".to_owned());
    }
    let ca_file = options.ca_file.as_deref();
    if ca_file.is_some() && depth == ProbeDepth::Negotiation {
        return Err("--ca-file requires --tls, --mcs, or --active".to_owned());
    }
    if !launches.is_empty() && depth != ProbeDepth::Active {
        return Err("--launch, --app, and --path require --active".to_owned());
    }
    if options.keep_alive && depth != ProbeDepth::Active {
        return Err("--keep-alive requires --active".to_owned());
    }
    if options.render_windows && options.client.bpp == 8 {
        return Err("native RemoteApp rendering requires --bpp 15, 16, 24, or 32".to_owned());
    }
    if options.core_options && !matches!(depth, ProbeDepth::Mcs | ProbeDepth::Active) {
        return Err(
            "--size, --bpp, --kbd, --network, and --client-hostname require --mcs or --active"
                .to_owned(),
        );
    }
    if options.performance_options && depth != ProbeDepth::Active {
        return Err("native performance options require --active".to_owned());
    }
    if options.window_info
        && (depth != ProbeDepth::Active || (launches.is_empty() && !options.keep_alive))
    {
        return Err("--window-info requires an active RemoteApp session".to_owned());
    }
    let setup = options.setup();
    if options.keep_alive {
        let mut owner = match shared::open_native(
            endpoint,
            ca_file,
            account,
            launches,
            &options.client,
            options.core_options || options.performance_options,
            options.render_windows,
        )? {
            shared::SessionAccess::Submitted => {
                if options.window_info {
                    eprintln!("Window geometry logging is set by the process that opened the native session.");
                }
                if launches.is_empty() {
                    println!("Native session already held for this endpoint.");
                } else {
                    println!(
                        "Submitted {} launch request(s) to the native session.",
                        launches.len()
                    );
                }
                return Ok(0);
            }
            shared::SessionAccess::Leader(owner) => owner,
        };
        let result = (|| {
            if options.render_windows {
                require_display()?;
            }
            let password = options.password(account)?;
            native_rdp::probe(
                endpoint,
                depth,
                &setup,
                &launches[..launches.len().min(1)],
                Some(&mut owner),
                account.zip(password),
            )
        })();
        owner.finished();
        result
    } else {
        let password = options.password(account)?;
        native_rdp::probe(
            endpoint,
            depth,
            &setup,
            launches,
            None,
            account.zip(password),
        )
    }
}

fn native_value(args: &mut impl Iterator<Item = OsString>, option: &str) -> Result<String, String> {
    args.next()
        .and_then(|value| value.into_string().ok())
        .ok_or_else(|| format!("{} requires a UTF-8 value", option))
}

fn native_number(
    args: &mut impl Iterator<Item = OsString>,
    option: &str,
    minimum: u64,
    maximum: u64,
) -> Result<u64, String> {
    args.next()
        .and_then(|value| value.to_str()?.parse().ok())
        .filter(|value| (minimum..=maximum).contains(value))
        .ok_or_else(|| {
            format!(
                "{} requires an integer in {}..={}",
                option, minimum, maximum
            )
        })
}

fn connect(destination: OsString, args: &[OsString]) -> Result<i32, String> {
    let endpoint = destination
        .to_str()
        .ok_or_else(|| "host must be valid UTF-8".to_owned())?
        .parse::<Endpoint>()?;
    if let Some((mode, args)) = args.split_first() {
        if mode == "--native" {
            return view_desktop(&endpoint.with_default_port(3389), args);
        }
    }
    let mut session = Session::new(endpoint);
    let options = apply_options(&mut session, Entry::Connect, args)?;
    run_apps(session, options)
}

fn view_desktop(endpoint: &Endpoint, args: &[OsString]) -> Result<i32, String> {
    let mut options = NativeOptions::default();
    let mut args = args.iter().cloned();
    while let Some(option) = args.next() {
        options.apply(&option, &mut args)?;
    }
    options.validate()?;
    if options.window_info {
        return Err("--window-info requires an active RemoteApp session".to_owned());
    }
    if options.render_windows {
        return Err("--render requires an active RemoteApp session".to_owned());
    }
    if options.client.bpp == 8 {
        return Err("native desktop rendering requires --bpp 15, 16, 24, or 32".to_owned());
    }
    let account = options.account(None, None)?;
    if account.is_none() && options.password_stdin {
        return Err("--password-stdin requires a username".to_owned());
    }
    require_display()?;
    let password = options.password(account.as_ref())?;
    native_rdp::view(
        endpoint,
        &options.setup(),
        options.keep_alive,
        account.as_ref().zip(password),
    )
}

fn launch_apps(destination: OsString, args: &[OsString]) -> Result<i32, String> {
    let (mut session, options) = if destination == "--profile" {
        let (path, options) = args
            .split_first()
            .ok_or("--profile requires an .rdp file")?;
        let mut session = rdp::read(Path::new(path))?;
        session.app = None;
        session.size = None;
        session.fullscreen = false;
        (session, options)
    } else {
        let host = destination.to_str().ok_or("host must be valid UTF-8")?;
        (Session::new(host.parse()?), args)
    };
    let options = apply_options(&mut session, Entry::App, options)?;
    if options.apps.is_empty() {
        return Err("app requires at least one application alias or Windows path".to_owned());
    }
    run_apps(session, options)
}

fn run_apps(mut session: Session, mut options: Options) -> Result<i32, String> {
    if !options.apps.is_empty() {
        session.app = Some(options.apps.remove(0));
    }
    run_session(&session, &options)
}

fn open(destination: OsString, args: &[OsString]) -> Result<i32, String> {
    let first_option = args
        .iter()
        .position(|arg| arg.as_os_str().as_bytes().starts_with(b"-"))
        .unwrap_or(args.len());
    let (additional_paths, options) = args.split_at(first_option);
    let path = Path::new(&destination);
    if let Some((mode, native_options)) = options.split_first() {
        if mode == "--native" {
            let session = rdp::read_native(path)?;
            return open_native_profiles(path, session, additional_paths, native_options);
        }
    }
    let mut session = rdp::read(path)?;
    let mut run_options = apply_options(&mut session, Entry::Open, options)?;
    if !additional_paths.is_empty() && session.app.is_none() {
        return Err("opening multiple files requires RemoteApp profiles".to_owned());
    }
    for path in additional_paths.iter().map(Path::new) {
        let mut next = rdp::read(path)?;
        apply_options(&mut next, Entry::Open, options)?;
        if !session.same_connection(&next) {
            return Err(format!(
                "{}: server, account, gateway and broker routing must match the first profile",
                path.display()
            ));
        }
        run_options.apps.push(
            next.app
                .ok_or_else(|| format!("{}: expected a RemoteApp profile", path.display()))?,
        );
    }
    run_session(&session, &run_options)
}

fn open_native_profiles(
    path: &Path,
    mut session: Session,
    additional: &[OsString],
    args: &[OsString],
) -> Result<i32, String> {
    let mut options = NativeOptions::default();
    let mut args = args.iter().cloned();
    while let Some(option) = args.next() {
        options.apply(&option, &mut args)?;
    }

    let mut apps = vec![native_profile_app(path, &mut session)?];
    let account = options
        .account(session.user.as_deref(), session.domain.as_deref())
        .map_err(|reason| format!("{}: {}", path.display(), reason))?;
    for path in additional.iter().map(Path::new) {
        let mut next = rdp::read_native(path)?;
        let app = native_profile_app(path, &mut next)?;
        let next_account = options
            .account(next.user.as_deref(), next.domain.as_deref())
            .map_err(|reason| format!("{}: {}", path.display(), reason))?;
        if !session.endpoint.same_address(&next.endpoint, 3389) {
            return Err(format!(
                "{}: server and port must match the first profile",
                path.display()
            ));
        }
        if next_account != account {
            return Err(format!(
                "{}: Windows account must match the first profile",
                path.display()
            ));
        }
        apps.push(app);
    }

    run_native(
        &session.endpoint.with_default_port(3389),
        native_rdp::ProbeDepth::Active,
        &apps,
        &options,
        account.as_ref(),
    )
}

fn native_profile_app(path: &Path, session: &mut Session) -> Result<Application, String> {
    let error = |reason: &str| format!("{}: {}", path.display(), reason);
    if session.gateway.is_some() || session.load_balance_info.is_some() {
        return Err(error(
            "native RemoteApp requires a direct connection without RD Gateway or broker routing",
        ));
    }
    let mut app = session
        .app
        .take()
        .ok_or_else(|| error("expected a RemoteApp profile"))?;
    let program = &app.program;
    app.program = if !program.starts_with("||") && program.contains([':', '/', '\\']) {
        windows_program_path(program)
    } else {
        application_program(program)
    }
    .map_err(|reason| error(&reason))?;
    shared::validate(&app).map_err(|reason| error(&reason))?;
    Ok(app)
}

fn run_session(session: &Session, options: &Options) -> Result<i32, String> {
    require_display()?;
    let (backend, owner) = if session.app.is_some() && !options.standalone {
        match shared::open(session, &options.backend, &options.apps)? {
            shared::SessionAccess::Submitted => {
                println!(
                    "Submitted {} RemoteApp launch request(s) to the existing session.",
                    options.apps.len() + 1
                );
                return Ok(0);
            }
            shared::SessionAccess::Leader(owner) => (Backend::find_shared()?, Some(owner)),
        }
    } else {
        if options.standalone && (session.app.is_none() || !options.apps.is_empty()) {
            return Err("--standalone requires exactly one RemoteApp".to_owned());
        }
        (Backend::find()?, None)
    };
    let status = backend.run(session, &options.backend, owner)?;
    Ok(status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)))
}

fn require_display() -> Result<(), String> {
    match env::var_os("DISPLAY") {
        Some(display) if !display.is_empty() => Ok(()),
        _ => Err("DISPLAY is unavailable. Run inside an X11 or XWayland desktop.".to_owned()),
    }
}

#[derive(Default)]
struct Options {
    backend: RunOptions,
    apps: Vec<Application>,
    standalone: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Entry {
    Connect,
    App,
    Open,
}

fn apply_options(
    session: &mut Session,
    entry: Entry,
    arguments: &[OsString],
) -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = arguments.iter();
    let mut pending_app_args = None;
    let mut desktop_only = None;

    while let Some(option) = args.next() {
        let option = option
            .to_str()
            .ok_or_else(|| "option name must be valid UTF-8".to_owned())?;
        let mut value = || {
            let value = args
                .next()
                .and_then(|value| value.to_str())
                .ok_or_else(|| format!("{} requires a UTF-8 value", option))?;
            validate_value(option, value)?;
            if value.trim().is_empty() {
                return Err(format!("{} requires a nonempty value", option));
            }
            Ok::<_, String>(value.to_owned())
        };

        match option {
            "-u" | "--user" => session.user = Some(value()?),
            "-d" | "--domain" => session.domain = Some(value()?),
            "--load-balance-info" => session.load_balance_info = Some(value()?),
            "-g" | "--gateway" => {
                session.gateway = Some(Gateway {
                    endpoint: value()?
                        .parse()
                        .map_err(|err| format!("gateway: {}", err))?,
                    usage: 1,
                    reuse_credentials: None,
                })
            }
            "--app" | "--path" if entry != Entry::Open => {
                let program = value()?;
                options.apps.push(Application {
                    program: if option == "--path" {
                        windows_program_path(&program)?
                    } else {
                        program
                    },
                    arguments: pending_app_args.take(),
                    name: None,
                    workdir: None,
                });
            }
            "--args" | "--app-args" if entry != Entry::Open => {
                let value = value()?;
                if let Some(app) = options.apps.last_mut() {
                    app.arguments = Some(value);
                } else {
                    pending_app_args = Some(value);
                }
            }
            "--app" | "--path" | "--args" | "--app-args" => {
                return Err(format!("{} is available with app or connect", option));
            }
            "--standalone" => options.standalone = true,
            "--size" => {
                session.size = Some(value()?.parse()?);
                desktop_only = Some("--size");
            }
            "--fullscreen" | "--windowed" => {
                session.fullscreen = option == "--fullscreen";
                desktop_only = Some(if session.fullscreen {
                    "--fullscreen"
                } else {
                    "--windowed"
                });
            }
            "--clipboard" => session.clipboard = true,
            "--cert" => {
                options.backend.certificate = Some(match value()?.as_str() {
                    "prompt" => Certificate::Prompt,
                    "strict" => Certificate::Strict,
                    "tofu" => Certificate::Tofu,
                    _ => return Err("--cert requires prompt, strict, or tofu".to_owned()),
                });
            }
            "--performance" => {
                options.backend.performance = match value()?.as_str() {
                    "balanced" => Performance::Balanced,
                    "low-bandwidth" => Performance::LowBandwidth,
                    "compatibility" => Performance::Compatibility,
                    _ => {
                        return Err(
                            "--performance requires balanced, low-bandwidth, or compatibility"
                                .to_owned(),
                        )
                    }
                };
            }
            "--log-level" => {
                options.backend.log_level = match value()?.as_str() {
                    "error" => LogLevel::Error,
                    "warn" => LogLevel::Warn,
                    "info" => LogLevel::Info,
                    "debug" => LogLevel::Debug,
                    _ => return Err("--log-level requires error, warn, info, or debug".to_owned()),
                };
            }
            "--log-dir" => {
                let directory = value()?;
                options.backend.log_dir = Some(Path::new(&directory).to_path_buf());
            }
            program if entry == Entry::App && !program.starts_with('-') => {
                options.apps.push(Application {
                    program: application_program(program)?,
                    arguments: pending_app_args.take(),
                    name: None,
                    workdir: None,
                });
            }
            _ => return Err(format!("unknown option {}. See --help.", option)),
        }
    }

    if pending_app_args.is_some() {
        return Err("application arguments require an application".to_owned());
    }

    if session.app.is_some() || !options.apps.is_empty() {
        if let Some(option) = desktop_only {
            return Err(format!("{} is available for desktop sessions", option));
        }
    }
    Ok(options)
}
