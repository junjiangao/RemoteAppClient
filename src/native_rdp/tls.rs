use std::ffi::{CStr, CString};
use std::io::{self, Read, Write};
use std::net::{IpAddr, TcpStream};
use std::os::raw::{c_char, c_int, c_long, c_short, c_ulong, c_void};
use std::os::unix::{ffi::OsStrExt, io::AsRawFd};
use std::path::Path;
use std::ptr::{self, NonNull};

const SSL_VERIFY_PEER: c_int = 1;
const SSL_ERROR_WANT_READ: c_int = 2;
const SSL_ERROR_WANT_WRITE: c_int = 3;
const SSL_ERROR_SYSCALL: c_int = 5;
const SSL_ERROR_ZERO_RETURN: c_int = 6;
const SSL_CTRL_SET_TLSEXT_HOSTNAME: c_int = 55;
const SSL_CTRL_SET_MIN_PROTO_VERSION: c_int = 123;
const TLS1_2_VERSION: c_long = 0x0303;
const POLLIN: c_short = 1;

// This subset of the OpenSSL ABI is shared by 1.1.1 and 3.x.
#[repr(C)]
struct SslContext {
    _opaque: [u8; 0],
}

#[repr(C)]
struct Ssl {
    _opaque: [u8; 0],
}

#[repr(C)]
struct X509VerifyParam {
    _opaque: [u8; 0],
}

type VerifyCallback = Option<unsafe extern "C" fn(c_int, *mut c_void) -> c_int>;

#[link(name = "ssl")]
extern "C" {
    fn TLS_client_method() -> *const c_void;
    fn SSL_CTX_new(method: *const c_void) -> *mut SslContext;
    fn SSL_CTX_free(context: *mut SslContext);
    fn SSL_CTX_ctrl(
        context: *mut SslContext,
        command: c_int,
        argument: c_long,
        pointer: *mut c_void,
    ) -> c_long;
    fn SSL_CTX_set_verify(context: *mut SslContext, mode: c_int, callback: VerifyCallback);
    fn SSL_CTX_set_default_verify_paths(context: *mut SslContext) -> c_int;
    fn SSL_CTX_load_verify_locations(
        context: *mut SslContext,
        file: *const c_char,
        directory: *const c_char,
    ) -> c_int;

    fn SSL_new(context: *mut SslContext) -> *mut Ssl;
    fn SSL_free(ssl: *mut Ssl);
    fn SSL_set_fd(ssl: *mut Ssl, fd: c_int) -> c_int;
    fn SSL_ctrl(ssl: *mut Ssl, command: c_int, argument: c_long, pointer: *mut c_void) -> c_long;
    fn SSL_set1_host(ssl: *mut Ssl, host: *const c_char) -> c_int;
    fn SSL_get0_param(ssl: *mut Ssl) -> *mut X509VerifyParam;
    fn SSL_get_verify_result(ssl: *const Ssl) -> c_long;
    fn SSL_connect(ssl: *mut Ssl) -> c_int;
    fn SSL_read(ssl: *mut Ssl, buffer: *mut c_void, size: c_int) -> c_int;
    fn SSL_write(ssl: *mut Ssl, buffer: *const c_void, size: c_int) -> c_int;
    fn SSL_get_error(ssl: *const Ssl, result: c_int) -> c_int;
    fn SSL_pending(ssl: *const Ssl) -> c_int;
}

#[link(name = "crypto")]
extern "C" {
    fn X509_VERIFY_PARAM_set1_ip_asc(param: *mut X509VerifyParam, ip: *const c_char) -> c_int;
    fn X509_verify_cert_error_string(error: c_long) -> *const c_char;
    fn ERR_clear_error();
    fn ERR_get_error() -> c_ulong;
    fn ERR_error_string_n(error: c_ulong, buffer: *mut c_char, length: usize);
}

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: c_short,
    revents: c_short,
}

extern "C" {
    fn poll(fds: *mut PollFd, count: c_ulong, timeout_ms: c_int) -> c_int;
}

struct Context(NonNull<SslContext>);

impl Context {
    fn new(ca_file: Option<&Path>) -> io::Result<Self> {
        unsafe {
            ERR_clear_error();
            let context = Self(
                NonNull::new(SSL_CTX_new(TLS_client_method()))
                    .ok_or_else(|| ssl_error("create TLS context"))?,
            );
            let raw = context.0.as_ptr();
            if SSL_CTX_ctrl(
                raw,
                SSL_CTRL_SET_MIN_PROTO_VERSION,
                TLS1_2_VERSION,
                ptr::null_mut(),
            ) != 1
            {
                return Err(ssl_error("configure TLS minimum version"));
            }
            SSL_CTX_set_verify(raw, SSL_VERIFY_PEER, None);
            match ca_file {
                Some(path) => {
                    let file = CString::new(path.as_os_str().as_bytes())
                        .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
                    if SSL_CTX_load_verify_locations(raw, file.as_ptr(), ptr::null()) != 1 {
                        return Err(ssl_error("load specified CA certificates"));
                    }
                }
                None => {
                    if SSL_CTX_set_default_verify_paths(raw) != 1 {
                        return Err(ssl_error("load system CA certificates"));
                    }
                }
            }
            Ok(context)
        }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        unsafe { SSL_CTX_free(self.0.as_ptr()) }
    }
}

pub struct Stream {
    ssl: NonNull<Ssl>,
    // SSL_set_fd borrows this descriptor. SSL_free must precede its closure.
    socket: TcpStream,
}

impl Stream {
    pub fn wait_for_input(&self, timeout_ms: c_int) -> io::Result<bool> {
        if unsafe { SSL_pending(self.ssl.as_ptr()) } > 0 {
            return Ok(true);
        }
        let mut descriptor = PollFd {
            fd: self.socket.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        };
        let ready = unsafe { poll(&mut descriptor, 1, timeout_ms) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        Ok(ready > 0)
    }

    pub fn connect(socket: TcpStream, host: &str, ca_file: Option<&Path>) -> io::Result<Self> {
        let is_ip = host.parse::<IpAddr>().is_ok();
        let host =
            CString::new(host).map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
        let context = Context::new(ca_file)?;
        unsafe {
            ERR_clear_error();
            // SSL_new retains a reference to the context.
            let stream = Self {
                ssl: NonNull::new(SSL_new(context.0.as_ptr()))
                    .ok_or_else(|| ssl_error("create TLS session"))?,
                socket,
            };
            let ssl = stream.ssl.as_ptr();
            if SSL_set_fd(ssl, stream.socket.as_raw_fd()) != 1 {
                return Err(ssl_error("attach TCP socket to TLS session"));
            }
            if is_ip {
                if X509_VERIFY_PARAM_set1_ip_asc(SSL_get0_param(ssl), host.as_ptr()) != 1 {
                    return Err(ssl_error("configure certificate IP validation"));
                }
            } else {
                if SSL_set1_host(ssl, host.as_ptr()) != 1 {
                    return Err(ssl_error("configure certificate DNS validation"));
                }
                // SSL_set_tlsext_host_name is an SSL_ctrl macro.
                if SSL_ctrl(
                    ssl,
                    SSL_CTRL_SET_TLSEXT_HOSTNAME,
                    0,
                    host.as_ptr() as *mut c_void,
                ) != 1
                {
                    return Err(ssl_error("configure TLS server name"));
                }
            }
            ERR_clear_error();
            let result = SSL_connect(ssl);
            if let Err(error) = stream.io_result(result, "TLS handshake") {
                let verification = SSL_get_verify_result(ssl);
                if verification != 0 {
                    let reason = CStr::from_ptr(X509_verify_cert_error_string(verification))
                        .to_string_lossy();
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("certificate verify failed ({})", reason),
                    ));
                }
                return Err(error);
            }
            if result != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "peer closed during TLS handshake",
                ));
            }
            Ok(stream)
        }
    }

    fn io_result(&self, result: c_int, operation: &str) -> io::Result<usize> {
        if result > 0 {
            return Ok(result as usize);
        }
        let socket_error = io::Error::last_os_error();
        match unsafe { SSL_get_error(self.ssl.as_ptr(), result) } {
            SSL_ERROR_ZERO_RETURN => Ok(0),
            SSL_ERROR_WANT_READ | SSL_ERROR_WANT_WRITE => {
                Err(io::Error::new(io::ErrorKind::TimedOut, operation))
            }
            SSL_ERROR_SYSCALL if result == 0 => {
                Err(io::Error::new(io::ErrorKind::UnexpectedEof, operation))
            }
            SSL_ERROR_SYSCALL if socket_error.raw_os_error() != Some(0) => Err(io::Error::new(
                socket_error.kind(),
                format!("{}: {}", operation, socket_error),
            )),
            _ => Err(ssl_error(operation)),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let length = buffer.len().min(c_int::MAX as usize) as c_int;
        let result = unsafe {
            ERR_clear_error();
            SSL_read(self.ssl.as_ptr(), buffer.as_mut_ptr().cast(), length)
        };
        self.io_result(result, "read TLS data")
    }
}

impl Write for Stream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let length = buffer.len().min(c_int::MAX as usize) as c_int;
        let result = unsafe {
            ERR_clear_error();
            SSL_write(self.ssl.as_ptr(), buffer.as_ptr().cast(), length)
        };
        self.io_result(result, "write TLS data")
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe { SSL_free(self.ssl.as_ptr()) }
    }
}

fn ssl_error(operation: &str) -> io::Error {
    let error = unsafe { ERR_get_error() };
    if error == 0 {
        return io::Error::new(io::ErrorKind::Other, operation);
    }
    let mut buffer = [0; 256];
    let reason = unsafe {
        ERR_error_string_n(error, buffer.as_mut_ptr(), buffer.len());
        CStr::from_ptr(buffer.as_ptr()).to_string_lossy()
    };
    io::Error::new(io::ErrorKind::Other, format!("{}: {}", operation, reason))
}
