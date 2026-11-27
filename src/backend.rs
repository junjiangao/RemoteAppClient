use crate::{
    rdp,
    session::{Application, Session},
};
use std::env;
use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const BATCH_MANIFEST: &str = "REMOTEAPP_BATCH_MANIFEST";

#[derive(Clone, Copy, Debug, Default)]
pub enum Certificate {
    #[default]
    Prompt,
    Strict,
    Tofu,
}

#[derive(Clone, Copy, Debug, Default)]
pub enum Performance {
    #[default]
    Balanced,
    LowBandwidth,
    Compatibility,
}

impl Performance {
    fn arguments(self) -> &'static [&'static str] {
        match self {
            Self::Balanced => &["/network:auto", "+compression", "-wallpaper", "-menu-anims"],
            Self::LowBandwidth => &[
                "/network:broadband-low",
                "+compression",
                "-wallpaper",
                "-menu-anims",
                "-window-drag",
            ],
            Self::Compatibility => &[],
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub enum LogLevel {
    Error,
    #[default]
    Warn,
    Info,
    Debug,
}

impl LogLevel {
    fn setting(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
        }
    }

    pub fn show_lifecycle(self) -> bool {
        matches!(self, Self::Info | Self::Debug)
    }
}

#[derive(Default)]
pub struct RunOptions {
    pub certificate: Certificate,
    pub performance: Performance,
    pub log_level: LogLevel,
    pub log_dir: Option<PathBuf>,
}

pub struct Backend {
    executable: OsString,
    version: String,
    major: u8,
}

impl Backend {
    pub fn find() -> Result<Self, String> {
        Self::select(false)
    }

    pub fn find_batch() -> Result<Self, String> {
        Self::select(true)
    }

    fn select(batch: bool) -> Result<Self, String> {
        if let Some(executable) = env::var_os("REMOTEAPP_FREERDP") {
            return Self::probe(executable, batch);
        }

        let mut errors = Vec::new();
        let candidates: &[_] = if batch {
            &["xfreerdp-remoteapp"]
        } else {
            &["xfreerdp3", "xfreerdp", "xfreerdp-remoteapp"]
        };
        for executable in candidates {
            match Self::probe((*executable).into(), batch) {
                Ok(backend) => return Ok(backend),
                Err(error) => errors.push(error),
            }
        }
        let guidance = if batch {
            "Shared RemoteApp requires the xfreerdp-remoteapp backend. See README.md."
        } else {
            "FreeRDP X11 backend unavailable. Install freerdp3-x11 or freerdp2-x11."
        };
        Err(format!("{}\n{}", guidance, errors.join("\n")))
    }

    fn probe(executable: OsString, batch: bool) -> Result<Self, String> {
        let label = executable.to_string_lossy();
        if batch {
            let output = Command::new(&executable)
                .env_remove(BATCH_MANIFEST)
                .arg("/remoteapp-batch-version")
                .output()
                .map_err(|err| format!("{}: {}", label, err))?;
            if !output.status.success() || output.stdout != b"remoteapp-batch-v1\n" {
                return Err(format!(
                    "{} lacks the shared RemoteApp extension. See README.md.",
                    label
                ));
            }
        }
        let output = Command::new(&executable)
            .env_remove(BATCH_MANIFEST)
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

    pub fn run(
        &self,
        session: &Session,
        options: &RunOptions,
        additional_apps: &[Application],
    ) -> Result<ExitStatus, String> {
        let profile = PrivateProfile::new(session)
            .map_err(|err| format!("could not prepare session profile: {}", err))?;
        let mut command = self.command(&profile.path(), session, options);
        if !additional_apps.is_empty() {
            validate_app_lengths(session.app.as_ref().ok_or("missing first RemoteApp")?)?;
            let manifest = profile.write_batch(additional_apps)?;
            // Reconnecting would otherwise replay the initial application.
            command.env(BATCH_MANIFEST, manifest).arg("-auto-reconnect");
        }
        let mut log = options
            .log_dir
            .as_deref()
            .map(|directory| FileLog::new(directory, &profile.id, &mut command))
            .transpose()
            .map_err(|err| format!("could not prepare session log: {}", err))?;
        let started_at = Instant::now();
        let label = match &session.app {
            Some(_) if !additional_apps.is_empty() => {
                format!(
                    "shared RemoteApp session ({} apps)",
                    additional_apps.len() + 1
                )
            }
            Some(app) => format!("RemoteApp {:?}", app.program),
            None => "desktop".to_owned(),
        };
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                let message = format!("could not start {}: {}", self.describe(), err);
                log_event(&mut log, true, &label, &message);
                return Err(message);
            }
        };
        let start = format!("started {} (pid {})", self.describe(), child.id());
        log_event(&mut log, options.log_level.show_lifecycle(), &label, &start);
        let status = child.wait().map_err(|err| {
            let message = format!("could not wait for FreeRDP: {}", err);
            log_event(&mut log, true, &label, &message);
            message
        })?;
        let end = format!(
            "ended after {:.1}s ({})",
            started_at.elapsed().as_secs_f64(),
            status
        );
        log_event(
            &mut log,
            !status.success() || options.log_level.show_lifecycle(),
            &label,
            &end,
        );
        Ok(status)
    }

    fn command(&self, profile: &Path, session: &Session, options: &RunOptions) -> Command {
        let mut command = Command::new(&self.executable);
        command.env_remove(BATCH_MANIFEST);
        command.arg(profile);
        command.arg(if session.clipboard {
            "+clipboard"
        } else {
            "-clipboard"
        });
        if session.fullscreen {
            command.arg("/f");
        }
        match (self.major, options.certificate) {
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
            .args(options.performance.arguments())
            .arg(format!("/log-level:{}", options.log_level.setting()));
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
    id: String,
}

impl PrivateProfile {
    fn new(session: &Session) -> io::Result<Self> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let id = format!("remoteapp-{}-{}", std::process::id(), stamp);
        let directory = env::temp_dir().join(&id);
        DirBuilder::new().mode(0o700).create(&directory)?;
        let profile = Self { directory, id };
        write_private(&profile.path(), rdp::render(session).as_bytes())?;
        Ok(profile)
    }

    fn path(&self) -> PathBuf {
        self.directory.join("session.rdp")
    }

    fn manifest(&self) -> PathBuf {
        self.directory.join("apps")
    }

    fn write_batch(&self, apps: &[Application]) -> Result<PathBuf, String> {
        let mut manifest = String::new();
        for app in apps {
            validate_app_lengths(app)?;
            manifest.push_str(&app.program);
            manifest.push('\n');
            manifest.push_str(app.arguments.as_deref().unwrap_or(""));
            manifest.push('\n');
        }
        let path = self.manifest();
        write_private(&path, manifest.as_bytes())
            .map_err(|err| format!("could not prepare shared RemoteApp queue: {}", err))?;
        Ok(path)
    }
}

fn write_private(path: &Path, content: &[u8]) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(content)
}

fn validate_app_lengths(app: &Application) -> Result<(), String> {
    // MS-RDPERP 2.2.2.3.1 measures the limits in UTF-16 bytes.
    if app.program.encode_utf16().count() > 260 {
        return Err("RemoteApp program exceeds 260 UTF-16 code units".to_owned());
    }
    if app
        .arguments
        .as_deref()
        .unwrap_or("")
        .encode_utf16()
        .count()
        > 8000
    {
        return Err("RemoteApp arguments exceed 8000 UTF-16 code units".to_owned());
    }
    Ok(())
}

struct FileLog {
    path: PathBuf,
    file: File,
}

impl FileLog {
    fn new(directory: &Path, id: &str, command: &mut Command) -> io::Result<Self> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
        let name = format!("{}.log", id);
        let path = directory.join(&name);
        let file = OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        command
            .env("WLOG_APPENDER", "FILE")
            .env("WLOG_FILEAPPENDER_OUTPUT_FILE_PATH", directory)
            .env("WLOG_FILEAPPENDER_OUTPUT_FILE_NAME", name);
        Ok(Self { path, file })
    }
}

fn log_event(log: &mut Option<FileLog>, show: bool, label: &str, message: &str) {
    if let Some(log) = log {
        let line = format!("[remoteapp-client] {}: {}\n", label, message);
        if let Err(err) = log.file.write_all(line.as_bytes()) {
            eprintln!("remoteapp-client: {}: {}", log.path.display(), err);
        }
        if show {
            eprintln!(
                "remoteapp-client: {}: {} [log: {}]",
                label,
                message,
                log.path.display()
            );
        }
    } else if show {
        eprintln!("remoteapp-client: {}: {}", label, message);
    }
}

impl Drop for PrivateProfile {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.manifest());
        let _ = fs::remove_file(self.path());
        let _ = fs::remove_dir(&self.directory);
    }
}
