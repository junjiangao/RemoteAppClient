use super::transport::{wait_activity, Activity, Deadline, Socket, READABLE, WRITABLE};
use std::ffi::{CStr, CString};
use std::io::{self, Read, Write};
use std::net::IpAddr;
use std::os::raw::{c_char, c_int, c_long, c_ulong, c_void};
use std::os::unix::{
    ffi::OsStrExt,
    io::{AsRawFd, RawFd},
};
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
    fn SSL_get_peer_cert_chain(ssl: *const Ssl) -> *mut c_void;
}

#[link(name = "crypto")]
extern "C" {
    fn X509_VERIFY_PARAM_set1_ip_asc(param: *mut X509VerifyParam, ip: *const c_char) -> c_int;
    fn X509_verify_cert_error_string(error: c_long) -> *const c_char;
    fn OPENSSL_sk_value(stack: *const c_void, index: c_int) -> *mut c_void;
    fn X509_get0_pubkey_bitstr(cert: *const c_void) -> *mut c_void;
    fn ASN1_STRING_get0_data(value: *const c_void) -> *const u8;
    fn ASN1_STRING_length(value: *const c_void) -> c_int;
    fn ERR_clear_error();
    fn ERR_peek_error() -> c_ulong;
    fn ERR_get_error() -> c_ulong;
    fn ERR_error_string_n(error: c_ulong, buffer: *mut c_char, length: usize);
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
    socket: Socket,
}

impl Stream {
    pub fn peer_public_key(&self) -> io::Result<Vec<u8>> {
        let missing =
            || io::Error::new(io::ErrorKind::InvalidData, "TLS server public key missing");
        unsafe {
            // On the client, the verified peer chain starts with the end-entity certificate.
            let chain = SSL_get_peer_cert_chain(self.ssl.as_ptr());
            if chain.is_null() {
                return Err(missing());
            }
            let cert = OPENSSL_sk_value(chain, 0);
            if cert.is_null() {
                return Err(missing());
            }
            let key = X509_get0_pubkey_bitstr(cert);
            if key.is_null() {
                return Err(missing());
            }
            let bytes = ASN1_STRING_get0_data(key);
            let length = ASN1_STRING_length(key);
            if bytes.is_null() || !(1..=16_384).contains(&length) {
                return Err(missing());
            }
            Ok(std::slice::from_raw_parts(bytes, length as usize).to_vec())
        }
    }

    pub fn set_deadline(&mut self, deadline: Deadline) {
        self.socket.deadline = deadline;
    }

    pub fn wait_for_activity(
        &self,
        queue: Option<RawFd>,
        display: Option<(RawFd, bool)>,
        queue_fallback: bool,
        deadline: Option<Deadline>,
    ) -> io::Result<Activity> {
        let tls_buffered = unsafe { SSL_pending(self.ssl.as_ptr()) } > 0;
        wait_activity(
            self.socket.as_raw_fd(),
            queue,
            display,
            tls_buffered,
            queue_fallback,
            deadline,
        )
    }

    pub fn connect(socket: Socket, host: &str, ca_file: Option<&Path>) -> io::Result<Self> {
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
            let result = stream
                .transfer("TLS handshake", |ssl| SSL_connect(ssl))
                .map_err(|error| {
                    let verification = SSL_get_verify_result(ssl);
                    if verification != 0 {
                        let reason = CStr::from_ptr(X509_verify_cert_error_string(verification))
                            .to_string_lossy();
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("certificate verify failed ({})", reason),
                        )
                    } else {
                        error
                    }
                })?;
            if result != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "peer closed during TLS handshake",
                ));
            }
            Ok(stream)
        }
    }

    fn transfer(
        &self,
        operation: &str,
        mut call: impl FnMut(*mut Ssl) -> c_int,
    ) -> io::Result<usize> {
        let ssl = self.ssl.as_ptr();
        loop {
            self.socket.deadline.remaining()?;
            unsafe { ERR_clear_error() };
            let result = call(ssl);
            if result > 0 {
                return Ok(result as usize);
            }
            let socket_error = io::Error::last_os_error();
            let events = match unsafe { SSL_get_error(ssl, result) } {
                SSL_ERROR_WANT_READ => READABLE,
                SSL_ERROR_WANT_WRITE => WRITABLE,
                SSL_ERROR_ZERO_RETURN => return Ok(0),
                SSL_ERROR_SYSCALL if unsafe { ERR_peek_error() } == 0 => {
                    if result == 0 {
                        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, operation));
                    }
                    if socket_error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(io::Error::new(
                        socket_error.kind(),
                        format!("{}: {}", operation, socket_error),
                    ));
                }
                _ => return Err(ssl_error(operation)),
            };
            self.socket.deadline.poll(self.socket.as_raw_fd(), events)?;
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let length = buffer.len().min(c_int::MAX as usize) as c_int;
        self.transfer("read TLS data", |ssl| unsafe {
            SSL_read(ssl, buffer.as_mut_ptr().cast(), length)
        })
    }
}

impl Write for Stream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let length = buffer.len().min(c_int::MAX as usize) as c_int;
        self.transfer("write TLS data", |ssl| unsafe {
            SSL_write(ssl, buffer.as_ptr().cast(), length)
        })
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
