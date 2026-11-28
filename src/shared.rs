use crate::{
    backend::RunOptions,
    session::{Application, Endpoint, Session},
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
const CLOSE_WINDOW: &str = "\tclose-window";

pub enum SessionAccess {
    Leader(Owner),
    Submitted,
}

pub enum NativeRequest {
    Launch(Application),
    CloseWindow(u32),
}

pub struct Owner {
    slot: PathBuf,
    lease: File,
    gate: Option<File>,
    native_position: Option<(u64, usize)>,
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

    fn read_batch(&self, number: u64) -> Result<Option<Vec<NativeRequest>>, String> {
        let path = self.slot.join("queue").join(number.to_string());
        let data = match fs::read_to_string(&path) {
            Ok(data) => data,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(local_error(err)),
        };
        let data = data
            .strip_suffix('\n')
            .ok_or("incomplete RemoteApp launch batch")?;
        let mut apps = Vec::new();
        let mut lines = data.split('\n');
        while let Some(program) = lines.next() {
            let arguments = lines.next().ok_or("incomplete RemoteApp launch request")?;
            if program == CLOSE_WINDOW {
                let id = arguments.parse().map_err(|_| "invalid queued window ID")?;
                apps.push(NativeRequest::CloseWindow(id));
                continue;
            }
            let app = Application {
                program: program.to_owned(),
                arguments: Some(arguments.to_owned()).filter(|value| !value.is_empty()),
                name: None,
            };
            validate(&app)?;
            apps.push(NativeRequest::Launch(app));
        }
        Ok(Some(apps))
    }

    pub fn read_current_batch(&self) -> Result<Option<Vec<NativeRequest>>, String> {
        let (number, index) = self
            .native_position
            .ok_or("missing native queue position")?;
        Ok(self
            .read_batch(number)?
            .map(|apps| apps.into_iter().skip(index).collect()))
    }

    pub fn advance_app(&mut self) {
        if let Some((_, index)) = &mut self.native_position {
            *index += 1;
        }
    }

    pub fn advance_batch(&mut self) -> Result<(), String> {
        let (number, index) = self
            .native_position
            .as_mut()
            .ok_or("missing native queue position")?;
        *number = number
            .checked_add(1)
            .ok_or("RemoteApp launch batch number overflow")?;
        *index = 0;
        Ok(())
    }

    pub fn finished(mut self) {
        let gate = self.gate.take().or_else(|| take_gate(&self.slot).ok());
        if gate.is_some() {
            if self.native_position.is_some() {
                if let Err(error) = self.report_unsent() {
                    eprintln!("could not report unsent RAIL launches: {}", error);
                }
            }
            self.clear();
        }
        drop(self);
        drop(gate);
    }

    fn report_unsent(&mut self) -> Result<(), String> {
        while let Some(requests) = self.read_current_batch()? {
            for request in requests {
                match request {
                    NativeRequest::Launch(app) => {
                        eprintln!("RAIL {} not sent (session ended)", app.program)
                    }
                    NativeRequest::CloseWindow(id) => {
                        eprintln!("RAIL window {:#x} close not sent (session ended)", id)
                    }
                }
            }
            self.advance_batch()?;
        }
        Ok(())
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
    open_requests(
        session.sharing_identity(),
        options.certificate_policy(),
        options.certificate.is_some(),
        first,
        extra,
    )
}

pub fn open_native(
    endpoint: &Endpoint,
    ca_file: Option<&Path>,
    launches: &[Application],
) -> Result<SessionAccess, String> {
    let (first, extra) = launches.split_first().ok_or("missing RemoteApp program")?;
    let identity = native_identity(endpoint, ca_file)?;
    let mut access = open_requests(identity, "strict", true, first, extra)?;
    if let SessionAccess::Leader(owner) = &mut access {
        owner.native_position = Some((0, 0));
        // The queue can receive submissions while the session connects or retries.
        owner.started();
    }
    Ok(access)
}

pub fn close_native_window(
    endpoint: &Endpoint,
    ca_file: Option<&Path>,
    window_id: u32,
) -> Result<(), String> {
    let identity = native_identity(endpoint, ca_file)?;
    let slot = runtime_slot(&identity).map_err(local_error)?;
    let _gate = take_gate(&slot).map_err(local_error)?;
    let lease = lock_file(&slot.join("lease")).map_err(local_error)?;
    if lock(&lease, true).map_err(local_error)? {
        return Err(
            "no active native RemoteApp session for this endpoint and CA configuration".to_owned(),
        );
    }
    if fs::read(slot.join("identity")).map_err(local_error)? != identity {
        return Err("the session key is already used by a different connection".to_owned());
    }
    publish_batch(&slot.join("queue"), |file| {
        writeln!(file, "{}\n{}", CLOSE_WINDOW, window_id)
    })
    .map_err(local_error)
}

fn native_identity(endpoint: &Endpoint, ca_file: Option<&Path>) -> Result<Vec<u8>, String> {
    let trust_path = ca_file
        .map(fs::canonicalize)
        .transpose()
        .map_err(local_error)?;
    Ok(format!(
        "native-rdp-tls-v2\n{}\n{:?}",
        endpoint.address(),
        trust_path
    )
    .into_bytes())
}

fn open_requests(
    identity: Vec<u8>,
    certificate_policy: &str,
    match_policy: bool,
    first: &Application,
    extra: &[Application],
) -> Result<SessionAccess, String> {
    for app in std::iter::once(first).chain(extra) {
        validate(app)?;
    }
    let slot = runtime_slot(&identity).map_err(local_error)?;
    let gate = take_gate(&slot).map_err(local_error)?;

    let lease = lock_file(&slot.join("lease")).map_err(local_error)?;
    let queue = slot.join("queue");
    if lock(&lease, true).map_err(local_error)? {
        remove_stale_queue(&queue).map_err(local_error)?;
        private_directory(&queue).map_err(local_error)?;
        fs::write(slot.join("identity"), &identity).map_err(local_error)?;
        fs::write(slot.join("certificate"), certificate_policy).map_err(local_error)?;
        if !extra.is_empty() {
            enqueue(&queue, extra.iter()).map_err(local_error)?;
        }
        Ok(SessionAccess::Leader(Owner {
            slot,
            gate: Some(gate),
            lease,
            native_position: None,
        }))
    } else {
        if fs::read(slot.join("identity")).map_err(local_error)? != identity {
            return Err("the session key is already used by a different connection".to_owned());
        }
        if match_policy
            && fs::read(slot.join("certificate")).map_err(local_error)?
                != certificate_policy.as_bytes()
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

pub fn validate(app: &Application) -> Result<(), String> {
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
    publish_batch(queue, |file| {
        for app in apps {
            writeln!(file, "{}", app.program)?;
            writeln!(file, "{}", app.arguments.as_deref().unwrap_or(""))?;
        }
        Ok(())
    })
}

fn publish_batch(queue: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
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
    write(&mut file)?;
    drop(file);
    fs::rename(&pending, queue.join(next.to_string()))
}
