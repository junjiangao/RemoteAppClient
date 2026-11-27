use crate::backend::LogLevel;
use std::env;
use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::{Child, Command, Stdio};

pub struct Job {
    pub title: String,
    pub command: Vec<OsString>,
}

pub fn run(jobs: impl IntoIterator<Item = Job>, level: LogLevel) -> Result<i32, String> {
    let executable = env::current_exe().map_err(|err| err.to_string())?;
    let configured = env::var_os("REMOTEAPP_TERMINAL");
    let mut children = Vec::new();
    let mut failures = 0;
    for job in jobs {
        match spawn(&job, &executable, configured.as_deref()) {
            Ok(child) => {
                if level.show_lifecycle() {
                    eprintln!(
                        "remoteapp-client: started terminal for {:?} (pid {})",
                        job.title,
                        child.id()
                    );
                }
                children.push((job.title, child));
            }
            Err(err) => {
                eprintln!(
                    "remoteapp-client: could not open terminal for {:?}: {}",
                    job.title, err
                );
                failures += 1;
            }
        }
    }
    for (title, mut child) in children {
        match child.wait() {
            Ok(status) if status.success() => {}
            Ok(status) => {
                eprintln!(
                    "remoteapp-client: terminal for {:?} ended with {}",
                    title, status
                );
                failures += 1;
            }
            Err(err) => {
                eprintln!(
                    "remoteapp-client: could not wait for terminal for {:?}: {}",
                    title, err
                );
                failures += 1;
            }
        }
    }
    Ok(i32::from(failures != 0))
}

fn spawn(job: &Job, executable: &Path, configured: Option<&std::ffi::OsStr>) -> io::Result<Child> {
    let start = |terminal: &std::ffi::OsStr| {
        Command::new(terminal)
            .arg("-T")
            .arg(format!("RemoteApp: {}", job.title))
            .arg("-e")
            .arg(executable)
            .args(&job.command)
            .stdin(Stdio::null())
            .spawn()
    };
    if let Some(terminal) = configured {
        return start(terminal);
    }
    match start("x-terminal-emulator".as_ref()) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            start("xterm".as_ref()).map_err(|err| {
                io::Error::new(
                    err.kind(),
                    format!("install xterm or set REMOTEAPP_TERMINAL: {}", err),
                )
            })
        }
        result => result,
    }
}
