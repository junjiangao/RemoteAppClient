use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::raw::{c_int, c_short, c_ulong, c_void};
use std::os::unix::io::{AsRawFd, RawFd};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

pub const READABLE: c_short = 1;
pub const WRITABLE: c_short = 4;

#[derive(Clone, Copy)]
pub struct Keepalive {
    pub idle: u16,
    pub interval: u16,
    pub probes: u8,
}

impl Default for Keepalive {
    fn default() -> Self {
        Self {
            idle: 30,
            interval: 10,
            probes: 3,
        }
    }
}

#[repr(C)]
struct PollFd {
    fd: RawFd,
    events: c_short,
    revents: c_short,
}

extern "C" {
    fn poll(fds: *mut PollFd, count: c_ulong, timeout_ms: c_int) -> c_int;
    fn setsockopt(fd: RawFd, level: c_int, name: c_int, value: *const c_void, length: u32)
        -> c_int;
}

// A deadline is shared by all I/O calls in a phase, including partial reads.
#[derive(Clone, Copy)]
pub struct Deadline(Instant);

impl Deadline {
    pub fn after(duration: Duration) -> Self {
        Self(Instant::now() + duration)
    }

    pub fn remaining(self) -> io::Result<Duration> {
        let remaining = self.0.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "operation deadline elapsed",
            ))
        } else {
            Ok(remaining)
        }
    }

    pub fn poll(self, fd: RawFd, events: c_short) -> io::Result<()> {
        let mut descriptor = PollFd {
            fd,
            events,
            revents: 0,
        };
        loop {
            let remaining = self.remaining()?;
            let milliseconds = (remaining.as_millis() + 1).min(c_int::MAX as u128) as c_int;
            match unsafe { poll(&mut descriptor, 1, milliseconds) } {
                0 => continue,
                rc if rc > 0 => return self.remaining().map(|_| ()),
                _ => {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
        }
    }
}

pub struct Activity {
    pub socket: bool,
    pub queue: bool,
}

pub fn wait_activity(
    socket: RawFd,
    queue: Option<RawFd>,
    display: Option<(RawFd, bool)>,
    tls_buffered: bool,
    queue_fallback: bool,
    deadline: Option<Deadline>,
) -> io::Result<Activity> {
    let mut descriptors = [
        PollFd {
            fd: socket,
            events: READABLE,
            revents: 0,
        },
        PollFd {
            fd: queue.unwrap_or(-1),
            events: READABLE,
            revents: 0,
        },
        PollFd {
            fd: display.map_or(-1, |(fd, _)| fd),
            events: READABLE,
            revents: 0,
        },
    ];
    let idle_timeout = if tls_buffered || display.map_or(false, |(_, buffered)| buffered) {
        0
    } else if queue_fallback {
        100
    } else {
        -1
    };
    loop {
        let timeout = if let Some(deadline) = deadline {
            let millis = (deadline.remaining()?.as_millis() + 1).min(c_int::MAX as u128) as c_int;
            if idle_timeout < 0 {
                millis
            } else {
                idle_timeout.min(millis)
            }
        } else {
            idle_timeout
        };
        let ready = unsafe { poll(descriptors.as_mut_ptr(), 3, timeout) };
        if ready >= 0 {
            return Ok(Activity {
                socket: tls_buffered || descriptors[0].revents != 0,
                queue: queue_fallback || descriptors[1].revents != 0,
            });
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

pub struct Socket {
    stream: TcpStream,
    pub deadline: Deadline,
}

impl Socket {
    pub fn connect(address: &str, deadline: Deadline) -> io::Result<Self> {
        let addresses = resolve(address, deadline)?;
        let mut last_error = io::Error::new(io::ErrorKind::NotFound, "no resolved IP address");
        for (index, addr) in addresses.iter().enumerate() {
            // Give later candidates some of the remaining time as well.
            let candidates = (addresses.len() - index).min(1024) as u32;
            let timeout = (deadline.remaining()? / candidates).max(Duration::from_nanos(1));
            match TcpStream::connect_timeout(addr, timeout) {
                Ok(stream) => {
                    stream.set_nonblocking(true)?;
                    stream.set_nodelay(true)?;
                    return Ok(Self { stream, deadline });
                }
                Err(error) => last_error = error,
            }
        }
        Err(last_error)
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.stream.local_addr()
    }

    pub fn enable_keepalive(&self, settings: Keepalive) -> io::Result<()> {
        const SOL_SOCKET: c_int = 1;
        const SO_KEEPALIVE: c_int = 9;
        const IPPROTO_TCP: c_int = 6;
        const TCP_KEEPIDLE: c_int = 4;
        const TCP_KEEPINTVL: c_int = 5;
        const TCP_KEEPCNT: c_int = 6;
        for (level, option, value) in [
            (IPPROTO_TCP, TCP_KEEPIDLE, c_int::from(settings.idle)),
            (IPPROTO_TCP, TCP_KEEPINTVL, c_int::from(settings.interval)),
            (IPPROTO_TCP, TCP_KEEPCNT, c_int::from(settings.probes)),
            (SOL_SOCKET, SO_KEEPALIVE, 1),
        ] {
            let status = unsafe {
                setsockopt(
                    self.as_raw_fd(),
                    level,
                    option,
                    (&value as *const c_int).cast(),
                    std::mem::size_of::<c_int>() as u32,
                )
            };
            if status != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    fn transfer<T>(
        &mut self,
        events: c_short,
        mut operation: impl FnMut(&mut TcpStream) -> io::Result<T>,
    ) -> io::Result<T> {
        loop {
            self.deadline.remaining()?;
            match operation(&mut self.stream) {
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    self.deadline.poll(self.as_raw_fd(), events)?;
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                result => return result,
            }
        }
    }
}

impl AsRawFd for Socket {
    fn as_raw_fd(&self) -> RawFd {
        self.stream.as_raw_fd()
    }
}

impl Read for Socket {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.transfer(READABLE, |stream| stream.read(buffer))
    }
}

impl Write for Socket {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.transfer(WRITABLE, |stream| stream.write(buffer))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn resolve(address: &str, deadline: Deadline) -> io::Result<Vec<SocketAddr>> {
    if let Ok(addr) = address.parse::<SocketAddr>() {
        return Ok(vec![addr]);
    }
    let address = address.to_owned();
    let (send, receive) = mpsc::sync_channel(1);
    // libc resolver calls are blocking. The command can exit if a resolver stalls.
    thread::Builder::new()
        .name("rdp-resolver".to_owned())
        .spawn(move || {
            let _ = send.send(
                address
                    .to_socket_addrs()
                    .map(|addresses| addresses.collect()),
            );
        })?;
    receive
        .recv_timeout(deadline.remaining()?)
        .map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => {
                io::Error::new(io::ErrorKind::TimedOut, "DNS resolution")
            }
            mpsc::RecvTimeoutError::Disconnected => {
                io::Error::new(io::ErrorKind::Other, "resolver stopped")
            }
        })?
}
