use crate::{
    backend::RunOptions,
    native_rdp::{Account, ClientSettings},
    session::{validate_value, Application, Endpoint, Session},
};
use std::env;
use std::ffi::CString;
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::raw::{c_char, c_int};
use std::os::unix::{
    ffi::OsStrExt,
    fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    io::{AsRawFd, FromRawFd, RawFd},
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
    fn inotify_init1(flags: c_int) -> c_int;
    fn inotify_add_watch(fd: c_int, path: *const c_char, mask: u32) -> c_int;
}

pub const QUEUE_ENV: &str = "REMOTEAPP_LAUNCH_QUEUE";
const CLOSE_WINDOW: &str = "\tclose-window";
const LAUNCH_WITH_WORKDIR: &str = "\tlaunch-with-workdir";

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
    native_queue: Option<NativeQueue>,
}

#[derive(Default)]
struct NativeQueue {
    batch: Option<u64>,
    sent: usize,
}

pub struct QueueWatch(File);

impl QueueWatch {
    fn new(directory: &Path) -> io::Result<Self> {
        const IN_CLOEXEC: c_int = 0o2_000_000;
        const IN_NONBLOCK: c_int = 0o4_000;
        const QUEUE_EVENTS: u32 = 0x80 | 0x400 | 0x800; // MOVED_TO, DELETE_SELF, MOVE_SELF
        let directory = CString::new(directory.as_os_str().as_bytes())?;
        let fd = unsafe { inotify_init1(IN_CLOEXEC | IN_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let watch = Self(unsafe { File::from_raw_fd(fd) });
        if unsafe { inotify_add_watch(fd, directory.as_ptr(), QUEUE_EVENTS) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(watch)
    }

    pub fn drain(&mut self) -> io::Result<()> {
        const WATCH_LOST: u32 = 0x400 | 0x800 | 0x8000; // DELETE_SELF, MOVE_SELF, IGNORED
        let mut events = [0; 4096];
        let size = match self.0.read(&mut events) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "queue notification closed",
                ))
            }
            Ok(size) => size,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let mut remaining = &events[..size];
        while remaining.len() >= 16 {
            let mask = u32::from_ne_bytes([remaining[4], remaining[5], remaining[6], remaining[7]]);
            if mask & WATCH_LOST != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "native queue was moved or removed",
                ));
            }
            let name =
                u32::from_ne_bytes([remaining[12], remaining[13], remaining[14], remaining[15]])
                    as usize;
            remaining = remaining[16..].get(name..).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "truncated queue notification")
            })?;
        }
        Ok(())
    }
}

impl AsRawFd for QueueWatch {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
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

    pub fn watch_queue(&self) -> io::Result<QueueWatch> {
        QueueWatch::new(&self.slot.join("queue"))
    }

    fn read_batch(&self, number: u64) -> Result<Vec<NativeRequest>, String> {
        let path = self.slot.join("queue").join(number.to_string());
        let data = fs::read_to_string(&path).map_err(local_error)?;
        let data = data
            .strip_suffix('\n')
            .ok_or("incomplete RemoteApp launch batch")?;
        let mut apps = Vec::new();
        let mut lines = data.split('\n');
        while let Some(entry) = lines.next() {
            if entry == CLOSE_WINDOW {
                let id = lines
                    .next()
                    .and_then(|value| value.parse().ok())
                    .ok_or("invalid queued window ID")?;
                apps.push(NativeRequest::CloseWindow(id));
                continue;
            }
            let program = if entry == LAUNCH_WITH_WORKDIR {
                lines.next().ok_or("missing queued RemoteApp program")?
            } else {
                entry
            };
            let arguments = lines.next().ok_or("incomplete RemoteApp launch request")?;
            let workdir = if entry == LAUNCH_WITH_WORKDIR {
                Some(
                    lines
                        .next()
                        .ok_or("missing queued RemoteApp working directory")?
                        .to_owned(),
                )
            } else {
                None
            };
            let app = Application {
                program: program.to_owned(),
                arguments: Some(arguments.to_owned()).filter(|value| !value.is_empty()),
                name: None,
                workdir,
            };
            validate(&app)?;
            apps.push(NativeRequest::Launch(app));
        }
        Ok(apps)
    }

    pub fn read_current_batch(&mut self) -> Result<Option<Vec<NativeRequest>>, String> {
        let _gate = take_gate(&self.slot).map_err(local_error)?;
        self.read_native_queue()
    }

    fn read_native_queue(&mut self) -> Result<Option<Vec<NativeRequest>>, String> {
        let queue = self
            .native_queue
            .as_mut()
            .ok_or("missing native queue position")?;
        if queue.batch.is_none() {
            let mut batches = batch_numbers(&self.slot.join("queue")).map_err(local_error)?;
            queue.batch = batches
                .try_fold(None::<u64>, |first, number| {
                    number.map(|number| Some(first.map_or(number, |first| first.min(number))))
                })
                .map_err(local_error)?;
        }
        let sent = queue.sent;
        match queue.batch {
            Some(number) => Ok(Some(
                self.read_batch(number)?.into_iter().skip(sent).collect(),
            )),
            None => Ok(None),
        }
    }

    pub fn advance_app(&mut self) {
        if let Some(queue) = &mut self.native_queue {
            queue.sent += 1;
        }
    }

    pub fn advance_batch(&mut self) -> Result<(), String> {
        // A producer may reuse a batch number once the queue is empty.
        let _gate = take_gate(&self.slot).map_err(local_error)?;
        self.remove_current_batch()
    }

    fn remove_current_batch(&mut self) -> Result<(), String> {
        let queue = self
            .native_queue
            .as_mut()
            .ok_or("missing native queue position")?;
        let number = queue.batch.ok_or("no native batch to remove")?;
        fs::remove_file(self.slot.join("queue").join(number.to_string())).map_err(local_error)?;
        *queue = NativeQueue::default();
        Ok(())
    }

    pub fn finished(mut self) {
        let gate = self.gate.take().or_else(|| take_gate(&self.slot).ok());
        if gate.is_some() {
            if self.native_queue.is_some() {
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
        while let Some(requests) = self.read_native_queue()? {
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
            self.remove_current_batch()?;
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
        Some(first),
        extra,
        None,
    )
}

pub fn open_native(
    endpoint: &Endpoint,
    ca_file: Option<&Path>,
    account: Option<&Account>,
    launches: &[Application],
    settings: &ClientSettings,
    explicit_settings: bool,
    render_windows: bool,
) -> Result<SessionAccess, String> {
    let first = launches.first();
    let extra = launches.get(1..).unwrap_or_default();
    let identity = native_identity(endpoint, ca_file, account)?;
    let record = settings.session_record();
    let mut access = open_requests(
        identity,
        "strict",
        true,
        first,
        extra,
        Some((&record, explicit_settings, render_windows)),
    )?;
    if let SessionAccess::Leader(owner) = &mut access {
        owner.native_queue = Some(NativeQueue::default());
        // The queue can receive submissions while the session connects or retries.
        owner.started();
    }
    Ok(access)
}

pub fn close_native_window(
    endpoint: &Endpoint,
    ca_file: Option<&Path>,
    account: Option<&Account>,
    window_id: u32,
) -> Result<(), String> {
    let identity = native_identity(endpoint, ca_file, account)?;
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

fn native_identity(
    endpoint: &Endpoint,
    ca_file: Option<&Path>,
    account: Option<&Account>,
) -> Result<Vec<u8>, String> {
    let trust_path = ca_file
        .map(fs::canonicalize)
        .transpose()
        .map_err(local_error)?;
    let mut key = format!(
        "native-rdp-tls-v2\n{}\n{:?}",
        endpoint.address(),
        trust_path
    );
    if let Some(account) = account {
        write!(&mut key, "\n{:?}, {:?}", account.domain, account.user)
            .expect("writing to a String");
    }
    Ok(key.into_bytes())
}

fn open_requests(
    identity: Vec<u8>,
    certificate_policy: &str,
    match_policy: bool,
    first: Option<&Application>,
    extra: &[Application],
    native_settings: Option<(&str, bool, bool)>,
) -> Result<SessionAccess, String> {
    for app in first.into_iter().chain(extra) {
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
        if let Some((settings, _, render_windows)) = native_settings {
            fs::write(queue.join("native-settings"), settings).map_err(local_error)?;
            if render_windows {
                fs::write(queue.join("render-windows"), []).map_err(local_error)?;
            }
        }
        if !extra.is_empty() {
            enqueue(&queue, extra.iter()).map_err(local_error)?;
        }
        Ok(SessionAccess::Leader(Owner {
            slot,
            gate: Some(gate),
            lease,
            native_queue: None,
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
        if let Some((settings, explicit, render_windows)) = native_settings {
            if render_windows && !queue.join("render-windows").is_file() {
                return Err(
                    "the active native RemoteApp session was started without --render".to_owned(),
                );
            }
            let has_workdir = first
                .into_iter()
                .chain(extra)
                .any(|app| app.workdir.is_some());
            if explicit || has_workdir {
                let active = fs::read_to_string(queue.join("native-settings")).map_err(|error| {
                    if error.kind() == io::ErrorKind::NotFound {
                        "the active native session predates client settings and working directory support".to_owned()
                    } else {
                        local_error(error)
                    }
                })?;
                if explicit && active != settings {
                    return Err(
                        "the active native session uses different client settings".to_owned()
                    );
                }
            }
        }
        if let Some(first) = first {
            enqueue(&queue, std::iter::once(first).chain(extra)).map_err(local_error)?;
        }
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
    if let Some(workdir) = &app.workdir {
        validate_value("RemoteApp working directory", workdir)?;
        if workdir.trim().is_empty() || workdir.encode_utf16().count() > 260 {
            return Err(
                "RemoteApp working directory requires 1 to 260 UTF-16 code units".to_owned(),
            );
        }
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
            if app.workdir.is_some() {
                writeln!(file, "{}", LAUNCH_WITH_WORKDIR)?;
            }
            writeln!(file, "{}", app.program)?;
            writeln!(file, "{}", app.arguments.as_deref().unwrap_or(""))?;
            if let Some(workdir) = &app.workdir {
                writeln!(file, "{}", workdir)?;
            }
        }
        Ok(())
    })
}

fn publish_batch(queue: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    // The gate serializes submissions. The next number follows the last published batch.
    let mut next = 0;
    for number in batch_numbers(queue)? {
        let following = number?.checked_add(1).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "RemoteApp queue number overflow",
            )
        })?;
        next = next.max(following);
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

fn batch_numbers(queue: &Path) -> io::Result<impl Iterator<Item = io::Result<u64>>> {
    Ok(fs::read_dir(queue)?.filter_map(|entry| match entry {
        Ok(entry) => entry.file_name().to_str()?.parse().ok().map(Ok),
        Err(error) => Some(Err(error)),
    }))
}
