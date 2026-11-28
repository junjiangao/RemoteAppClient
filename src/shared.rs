use crate::{
    backend::RunOptions,
    session::{Application, Session},
};
use std::env;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::raw::c_int;
use std::os::unix::{
    fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    io::AsRawFd,
    process::CommandExt,
};
use std::path::{Path, PathBuf};
use std::process::Command;

const LOCK_EX: c_int = 2;
const LOCK_NB: c_int = 4;
const F_SETFD: c_int = 2;

extern "C" {
    fn geteuid() -> u32;
    fn flock(fd: c_int, operation: c_int) -> c_int;
    fn fcntl(fd: c_int, command: c_int, ...) -> c_int;
}

pub const QUEUE_ENV: &str = "REMOTEAPP_LAUNCH_QUEUE";

pub enum SessionAccess {
    Leader(Owner),
    Submitted,
}

pub struct Owner {
    slot: PathBuf,
    lease: File,
    gate: Option<File>,
}

impl Owner {
    pub fn configure(&self, command: &mut Command) {
        let fd = self.lease.as_raw_fd();
        command.env(QUEUE_ENV, self.slot.join("queue"));
        // Keep the lock for the backend's lifetime, even if its Rust launcher is killed.
        unsafe {
            command.pre_exec(move || {
                if fcntl(fd, F_SETFD, 0 as c_int) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    pub fn started(&mut self) {
        self.gate.take();
    }

    pub fn finished(mut self) {
        let gate = self.gate.take().or_else(|| take_gate(&self.slot).ok());
        if gate.is_some() {
            self.clear();
        }
        drop(self);
        drop(gate);
    }

    fn clear(&self) {
        let _ = fs::remove_dir_all(self.slot.join("queue"));
        let _ = fs::remove_file(self.slot.join("identity"));
        let _ = fs::remove_file(self.slot.join("certificate"));
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        if self.gate.is_some() {
            self.clear();
        }
    }
}

pub fn open(
    session: &Session,
    options: &RunOptions,
    extra: &[Application],
) -> Result<SessionAccess, String> {
    let first = session.app.as_ref().ok_or("missing RemoteApp program")?;
    for app in std::iter::once(first).chain(extra) {
        validate(app)?;
    }
    let identity = session.sharing_identity();
    let slot = runtime_slot(&identity).map_err(local_error)?;
    let gate = take_gate(&slot).map_err(local_error)?;

    let lease = lock_file(&slot.join("lease")).map_err(local_error)?;
    let queue = slot.join("queue");
    if lock(&lease, true).map_err(local_error)? {
        remove_stale_queue(&queue).map_err(local_error)?;
        private_directory(&queue).map_err(local_error)?;
        fs::write(slot.join("identity"), &identity).map_err(local_error)?;
        fs::write(slot.join("certificate"), options.certificate_policy()).map_err(local_error)?;
        if !extra.is_empty() {
            enqueue(&queue, extra.iter()).map_err(local_error)?;
        }
        Ok(SessionAccess::Leader(Owner {
            slot,
            gate: Some(gate),
            lease,
        }))
    } else {
        if fs::read(slot.join("identity")).map_err(local_error)? != identity {
            return Err("the session key is already used by a different connection".to_owned());
        }
        if options.certificate.is_some()
            && fs::read(slot.join("certificate")).map_err(local_error)?
                != options.certificate_policy().as_bytes()
        {
            return Err("the active session uses a different certificate policy".to_owned());
        }
        enqueue(&queue, std::iter::once(first).chain(extra)).map_err(local_error)?;
        Ok(SessionAccess::Submitted)
    }
}

fn local_error(err: io::Error) -> String {
    format!("could not access the shared RemoteApp session: {}", err)
}

fn validate(app: &Application) -> Result<(), String> {
    if app.program.trim().is_empty() || app.program == "||" {
        return Err("expected a nonempty RemoteApp program".to_owned());
    }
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

fn runtime_slot(identity: &[u8]) -> io::Result<PathBuf> {
    let uid = unsafe { geteuid() };
    let base = match env::var_os("XDG_RUNTIME_DIR").filter(|value| !value.is_empty()) {
        Some(value) => {
            let path = PathBuf::from(value);
            if !path.is_absolute() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "XDG_RUNTIME_DIR must be absolute",
                ));
            }
            check_private_directory(&path)?;
            path
        }
        None => PathBuf::from("/tmp"),
    };
    let root = base.join(format!("remoteapp-client-{}", uid));
    private_directory(&root)?;
    // A stable directory name, with the complete identity checked before reuse.
    let key = identity.iter().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
    });
    let slot = root.join(format!("{:016x}", key));
    private_directory(&slot)?;
    Ok(slot)
}

fn private_directory(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    check_private_directory(path)
}

fn check_private_directory(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.uid() != unsafe { geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} must be an owner-only directory", path.display()),
        ));
    }
    Ok(())
}

fn lock_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
}

fn take_gate(slot: &Path) -> io::Result<File> {
    let gate = lock_file(&slot.join("gate"))?;
    lock(&gate, false)?;
    Ok(gate)
}

fn lock(file: &File, nonblocking: bool) -> io::Result<bool> {
    let operation = if nonblocking {
        LOCK_EX | LOCK_NB
    } else {
        LOCK_EX
    };
    loop {
        if unsafe { flock(file.as_raw_fd(), operation) } == 0 {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        match err.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock if nonblocking => return Ok(false),
            _ => return Err(err),
        }
    }
}

fn remove_stale_queue(queue: &Path) -> io::Result<()> {
    match fs::remove_dir_all(queue) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn enqueue<'a>(queue: &Path, apps: impl Iterator<Item = &'a Application>) -> io::Result<()> {
    // The gate serializes submissions. The next number follows the last published batch.
    let mut next = 0;
    for entry in fs::read_dir(queue)? {
        let name = entry?.file_name();
        if let Some(number) = name.to_str().and_then(|name| name.parse::<u64>().ok()) {
            let following = number.checked_add(1).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "RemoteApp queue number overflow",
                )
            })?;
            next = next.max(following);
        }
    }

    // The consumer only opens numbered files. A crash leaves at most this staging file.
    let pending = queue.join("pending");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&pending)?;
    for app in apps {
        writeln!(file, "{}", app.program)?;
        writeln!(file, "{}", app.arguments.as_deref().unwrap_or(""))?;
    }
    drop(file);
    fs::rename(&pending, queue.join(next.to_string()))
}
