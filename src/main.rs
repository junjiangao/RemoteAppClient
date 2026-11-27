mod backend;
mod rdp;
mod session;

use backend::{Backend, Certificate};
use session::{validate_value, Application, Gateway, Session};
use std::env;
use std::ffi::OsString;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;

const HELP: &str = "RemoteAppClient — Windows Remote Desktop and RemoteApp for Linux

Usage:
  remoteapp-client connect HOST[:PORT] [OPTIONS]
  remoteapp-client open FILE.rdp [OPTIONS]
  remoteapp-client doctor

Options:
  --user USER         Account name, DOMAIN\\USER, or user@domain
  --domain DOMAIN     Domain for an unqualified account name
  --gateway HOST      Route through an RD Gateway (optional port)
  --app PROGRAM       Published alias (such as '||calc') or Windows path
  --app-args ARGS     Arguments for the published app (requires --app)
  --size WIDTHxHEIGHT Desktop dimensions, for example 1280x800
  --fullscreen       Start the desktop in fullscreen mode
  --windowed         Override fullscreen in an imported profile
  --clipboard        Enable clipboard sharing for this session
  --cert POLICY      prompt (default), strict, or tofu
  --help             Show help
  --version          Show version

Use 'connect --app' to start an individual published app. 'open' reads the
application and connection settings from an existing RDP profile.
Passwords and interactive certificate choices are handled by FreeRDP.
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
        }
        Some(command @ ("connect" | "open")) => {
            let destination = args
                .next()
                .ok_or_else(|| format!("{} requires a destination. See --help.", command))?;
            if destination == "--help" || destination == "-h" {
                print!("{}", HELP);
                return Ok(0);
            }
            let direct = command == "connect";
            let mut session = if direct {
                let endpoint = destination
                    .to_str()
                    .ok_or_else(|| "host must be valid UTF-8".to_owned())?;
                Session::new(endpoint.parse()?)
            } else {
                rdp::read(Path::new(&destination))?
            };
            let certificate = apply_options(&mut session, direct, args)?;
            require_display()?;
            let backend = Backend::find()?;
            let status = backend.run(&session, certificate)?;
            return Ok(status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)));
        }
        _ => return Err("unknown command. See --help.".to_owned()),
    }
    Ok(0)
}

fn require_display() -> Result<(), String> {
    match env::var_os("DISPLAY") {
        Some(display) if !display.is_empty() => Ok(()),
        _ => Err("DISPLAY is unavailable. Run inside an X11 or XWayland desktop.".to_owned()),
    }
}

fn apply_options(
    session: &mut Session,
    direct: bool,
    mut args: impl Iterator<Item = OsString>,
) -> Result<Certificate, String> {
    let mut certificate = Certificate::default();
    let mut program = None;
    let mut app_args = None;
    let mut desktop_only = None;

    while let Some(option) = args.next() {
        let option = option
            .to_str()
            .ok_or_else(|| "option name must be valid UTF-8".to_owned())?;
        let mut value = || {
            let value = args
                .next()
                .and_then(|value| value.into_string().ok())
                .ok_or_else(|| format!("{} requires a UTF-8 value", option))?;
            validate_value(option, &value)?;
            if value.trim().is_empty() {
                return Err(format!("{} requires a nonempty value", option));
            }
            Ok::<_, String>(value)
        };

        match option {
            "--user" => session.user = Some(value()?),
            "--domain" => session.domain = Some(value()?),
            "--gateway" => {
                session.gateway = Some(Gateway {
                    endpoint: value()?
                        .parse()
                        .map_err(|err| format!("gateway: {}", err))?,
                    usage: 1,
                    reuse_credentials: None,
                })
            }
            "--app" if direct => program = Some(value()?),
            "--app-args" if direct => app_args = Some(value()?),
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
                certificate = match value()?.as_str() {
                    "prompt" => Certificate::Prompt,
                    "strict" => Certificate::Strict,
                    "tofu" => Certificate::Tofu,
                    _ => return Err("--cert requires prompt, strict, or tofu".to_owned()),
                };
            }
            _ => return Err(format!("unknown option {}. See --help.", option)),
        }
    }

    if let Some(program) = program {
        session.app = Some(Application {
            program,
            arguments: app_args,
            name: None,
        });
    } else if app_args.is_some() {
        return Err("--app-args requires --app".to_owned());
    }

    if let (Some(_), Some(option)) = (&session.app, desktop_only) {
        return Err(format!("{} is available for desktop sessions", option));
    }
    Ok(certificate)
}
