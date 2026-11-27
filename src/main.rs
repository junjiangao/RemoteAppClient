mod backend;
mod rdp;
mod session;

use backend::{Backend, Certificate, LogLevel, Performance, RunOptions};
use session::{validate_value, Application, Gateway, Session};
use std::env;
use std::ffi::OsString;
use std::os::unix::{ffi::OsStrExt, process::ExitStatusExt};
use std::path::Path;

const HELP: &str = "RemoteAppClient — Windows Remote Desktop and RemoteApp for Linux

Usage:
  remoteapp-client connect HOST[:PORT] [OPTIONS]
  remoteapp-client open FILE.rdp [FILE.rdp ...] [OPTIONS]
  remoteapp-client doctor

Options:
  --user USER         Account name, DOMAIN\\USER, or user@domain
  --domain DOMAIN     Domain for an unqualified account name
  --gateway HOST      Route through an RD Gateway (optional port)
  --load-balance-info TOKEN  Use the RD Connection Broker routing token
  --app PROGRAM       Published alias or Windows path. Repeat to run multiple apps
  --app-args ARGS     Arguments for the preceding --app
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

Multiple RemoteApps share one RDP connection. Use the RemoteAppClient
FreeRDP backend for batches. See README.md for installation instructions.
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
        Some("doctor") => {
            if args.next().is_some() {
                return Err("doctor takes no arguments".to_owned());
            }
            require_display()?;
            println!("Backend: {}", Backend::find()?.describe());
            println!("DISPLAY is set");
            match Backend::find_batch() {
                Ok(backend) => println!("Shared RemoteApp backend: {}", backend.describe()),
                Err(err) => println!("Shared RemoteApp backend: {}", err),
            }
        }
        Some(command @ ("connect" | "open")) => {
            let destination = args
                .next()
                .ok_or_else(|| format!("{} requires a destination. See --help.", command))?;
            if destination == "--help" || destination == "-h" {
                print!("{}", HELP);
                return Ok(0);
            }
            let arguments: Vec<_> = args.collect();
            return if command == "connect" {
                connect(destination, &arguments)
            } else {
                open(destination, &arguments)
            };
        }
        _ => return Err("unknown command. See --help.".to_owned()),
    }
    Ok(0)
}

fn connect(destination: OsString, args: &[OsString]) -> Result<i32, String> {
    let endpoint = destination
        .to_str()
        .ok_or_else(|| "host must be valid UTF-8".to_owned())?;
    let mut session = Session::new(endpoint.parse()?);
    let mut options = apply_options(&mut session, true, args)?;
    if !options.apps.is_empty() {
        session.app = Some(options.apps.remove(0));
    }
    run_session(&session, &options.backend, &options.apps)
}

fn open(destination: OsString, args: &[OsString]) -> Result<i32, String> {
    let first_option = args
        .iter()
        .position(|arg| arg.as_os_str().as_bytes().starts_with(b"--"))
        .unwrap_or(args.len());
    let (additional_paths, options) = args.split_at(first_option);
    let mut session = rdp::read(Path::new(&destination))?;
    let run_options = apply_options(&mut session, false, options)?.backend;
    let mut apps = Vec::new();
    if !additional_paths.is_empty() && session.app.is_none() {
        return Err("opening multiple files requires RemoteApp profiles".to_owned());
    }
    for path in additional_paths.iter().map(Path::new) {
        let mut next = rdp::read(path)?;
        apply_options(&mut next, false, options)?;
        if !session.same_connection(&next) {
            return Err(format!(
                "{}: server, account, gateway and broker routing must match the first profile",
                path.display()
            ));
        }
        apps.push(
            next.app
                .ok_or_else(|| format!("{}: expected a RemoteApp profile", path.display()))?,
        );
    }
    run_session(&session, &run_options, &apps)
}

fn run_session(
    session: &Session,
    options: &RunOptions,
    additional_apps: &[Application],
) -> Result<i32, String> {
    require_display()?;
    let backend = if additional_apps.is_empty() {
        Backend::find()?
    } else {
        Backend::find_batch()?
    };
    let status = backend.run(session, options, additional_apps)?;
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
}

fn apply_options(
    session: &mut Session,
    direct: bool,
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
            "--user" => session.user = Some(value()?),
            "--domain" => session.domain = Some(value()?),
            "--load-balance-info" => session.load_balance_info = Some(value()?),
            "--gateway" => {
                session.gateway = Some(Gateway {
                    endpoint: value()?
                        .parse()
                        .map_err(|err| format!("gateway: {}", err))?,
                    usage: 1,
                    reuse_credentials: None,
                })
            }
            "--app" if direct => options.apps.push(Application {
                program: value()?,
                arguments: pending_app_args.take(),
                name: None,
            }),
            "--app-args" if direct => {
                let value = value()?;
                if let Some(app) = options.apps.last_mut() {
                    app.arguments = Some(value);
                } else {
                    pending_app_args = Some(value);
                }
            }
            "--app" | "--app-args" => return Err(format!("{} is available with connect", option)),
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
                options.backend.certificate = match value()?.as_str() {
                    "prompt" => Certificate::Prompt,
                    "strict" => Certificate::Strict,
                    "tofu" => Certificate::Tofu,
                    _ => return Err("--cert requires prompt, strict, or tofu".to_owned()),
                };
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
            _ => return Err(format!("unknown option {}. See --help.", option)),
        }
    }

    if pending_app_args.is_some() {
        return Err("--app-args requires --app".to_owned());
    }

    if session.app.is_some() || !options.apps.is_empty() {
        if let Some(option) = desktop_only {
            return Err(format!("{} is available for desktop sessions", option));
        }
    }
    Ok(options)
}
