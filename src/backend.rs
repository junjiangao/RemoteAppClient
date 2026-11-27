use crate::{rdp, session::Session};
use std::env;
use std::ffi::OsString;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Default)]
pub enum Certificate {
    #[default]
    Prompt,
    Strict,
    Tofu,
}

pub struct Backend {
    executable: OsString,
    version: String,
    major: u8,
}

impl Backend {
    pub fn find() -> Result<Self, String> {
        if let Some(executable) = env::var_os("REMOTEAPP_FREERDP") {
            return Self::probe(executable);
        }

        let mut errors = Vec::new();
        for executable in ["xfreerdp3", "xfreerdp"] {
            match Self::probe(executable.into()) {
                Ok(backend) => return Ok(backend),
                Err(error) => errors.push(error),
            }
        }
        Err(format!(
            "FreeRDP X11 backend unavailable. Install freerdp3-x11 or freerdp2-x11.\n{}",
            errors.join("\n")
        ))
    }

    fn probe(executable: OsString) -> Result<Self, String> {
        let label = executable.to_string_lossy();
        let output = Command::new(&executable)
            .arg("/version")
            .output()
            .map_err(|err| format!("{}: {}", label, err))?;
        if !output.status.success() {
            return Err(format!(
                "{} /version exited with {}: {}",
                label,
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let (major, version) = stdout
            .lines()
            .chain(stderr.lines())
            .find_map(parse_version)
            .ok_or_else(|| format!("{} did not report a FreeRDP version", label))?;
        if !matches!(major, 2 | 3) {
            return Err(format!(
                "{}: unsupported FreeRDP version {}",
                label, version
            ));
        }
        Ok(Self {
            executable,
            version: version.to_owned(),
            major,
        })
    }

    pub fn describe(&self) -> String {
        format!(
            "{} (FreeRDP {})",
            self.executable.to_string_lossy(),
            self.version
        )
    }

    pub fn run(&self, session: &Session, certificate: Certificate) -> Result<ExitStatus, String> {
        let profile = PrivateProfile::new(session)
            .map_err(|err| format!("could not prepare session profile: {}", err))?;
        self.command(&profile.path(), session, certificate)
            .status()
            .map_err(|err| format!("could not start {}: {}", self.describe(), err))
    }

    fn command(&self, profile: &Path, session: &Session, certificate: Certificate) -> Command {
        let mut command = Command::new(&self.executable);
        command.arg(profile);
        command.arg(if session.clipboard {
            "+clipboard"
        } else {
            "-clipboard"
        });
        if session.fullscreen {
            command.arg("/f");
        }
        match (self.major, certificate) {
            (_, Certificate::Prompt) => {}
            (2, Certificate::Strict) => {
                command.arg("/cert-deny");
            }
            (2, Certificate::Tofu) => {
                command.arg("/cert-tofu");
            }
            (_, Certificate::Strict) => {
                command.arg("/cert:deny");
            }
            (_, Certificate::Tofu) => {
                command.arg("/cert:tofu");
            }
        }
        command
    }
}

fn parse_version(line: &str) -> Option<(u8, &str)> {
    let (_, banner) = line.split_once("FreeRDP version ")?;
    if let Some(banner) = banner.strip_prefix('[') {
        return version_number(banner.split_once(']')?.1.trim_start());
    }
    version_number(banner)
}

fn version_number(banner: &str) -> Option<(u8, &str)> {
    let version = banner.split_whitespace().next()?;
    let major = version.split_once('.')?.0.parse().ok()?;
    Some((major, version))
}

struct PrivateProfile {
    directory: PathBuf,
}

impl PrivateProfile {
    fn new(session: &Session) -> io::Result<Self> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory = env::temp_dir().join(format!("remoteapp-{}-{}", std::process::id(), stamp));
        DirBuilder::new().mode(0o700).create(&directory)?;
        let profile = Self { directory };
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(profile.path())?;
        file.write_all(rdp::render(session).as_bytes())?;
        Ok(profile)
    }

    fn path(&self) -> PathBuf {
        self.directory.join("session.rdp")
    }
}

impl Drop for PrivateProfile {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.path());
        let _ = fs::remove_dir(&self.directory);
    }
}
