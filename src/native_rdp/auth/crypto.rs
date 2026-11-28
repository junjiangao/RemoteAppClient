use std::io;
use std::os::raw::{c_char, c_int, c_uint, c_void};

#[link(name = "crypto")]
extern "C" {
    fn MD4(data: *const u8, len: usize, output: *mut u8) -> *mut u8;
    fn MD5(data: *const u8, len: usize, output: *mut u8) -> *mut u8;
    fn SHA256(data: *const u8, len: usize, output: *mut u8) -> *mut u8;
    fn EVP_md5() -> *const c_void;
    fn HMAC(
        md: *const c_void,
        key: *const c_void,
        key_len: c_int,
        data: *const u8,
        data_len: usize,
        output: *mut u8,
        output_len: *mut c_uint,
    ) -> *mut u8;
    fn RAND_bytes(output: *mut u8, len: c_int) -> c_int;
    fn CRYPTO_memcmp(a: *const c_void, b: *const c_void, len: usize) -> c_int;
    fn OPENSSL_cleanse(data: *mut c_void, len: usize);
    fn EVP_read_pw_string(
        buffer: *mut c_char,
        length: c_int,
        prompt: *const c_char,
        verify: c_int,
    ) -> c_int;
}

fn digest<const N: usize>(
    input: &[u8],
    compute: unsafe extern "C" fn(*const u8, usize, *mut u8) -> *mut u8,
) -> io::Result<[u8; N]> {
    let mut output = [0; N];
    if unsafe { compute(input.as_ptr(), input.len(), output.as_mut_ptr()) }.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            "OpenSSL digest failed",
        ));
    }
    Ok(output)
}

pub fn md4(data: &[u8]) -> io::Result<[u8; 16]> {
    digest(data, MD4)
}
pub fn md5(data: &[u8]) -> io::Result<[u8; 16]> {
    digest(data, MD5)
}
pub fn sha256(data: &[u8]) -> io::Result<[u8; 32]> {
    digest(data, SHA256)
}

pub fn hmac_md5(key: &[u8; 16], data: &[u8]) -> io::Result<[u8; 16]> {
    let mut output = [0; 16];
    let mut length = 0;
    let written = unsafe {
        HMAC(
            EVP_md5(),
            key.as_ptr().cast(),
            16,
            data.as_ptr(),
            data.len(),
            output.as_mut_ptr(),
            &mut length,
        )
    };
    if written.is_null() || length != 16 {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            "OpenSSL HMAC-MD5 failed",
        ));
    }
    Ok(output)
}

pub fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut output = [0; N];
    if unsafe { RAND_bytes(output.as_mut_ptr(), N as c_int) } != 1 {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            "OpenSSL random generator failed",
        ));
    }
    Ok(output)
}

pub fn equal(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && unsafe { CRYPTO_memcmp(a.as_ptr().cast(), b.as_ptr().cast(), a.len()) == 0 }
}

pub fn wipe(bytes: &mut [u8]) {
    unsafe { OPENSSL_cleanse(bytes.as_mut_ptr().cast(), bytes.len()) };
}

pub fn read_terminal_password(buffer: &mut [u8]) -> io::Result<usize> {
    let prompt = b"Windows password: \0";
    let status = unsafe {
        EVP_read_pw_string(
            buffer.as_mut_ptr().cast(),
            buffer.len() as c_int,
            prompt.as_ptr().cast(),
            0,
        )
    };
    if status != 0 {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Windows password prompt interrupted or unavailable",
        ));
    }
    buffer
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unterminated Windows password"))
}

// NTLM session security requires a distinct RC4 state for each direction.
pub struct Rc4 {
    state: [u8; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    pub fn new(key: &[u8; 16]) -> Self {
        let mut state = std::array::from_fn(|index| index as u8);
        let mut j = 0u8;
        for i in 0..256 {
            j = j.wrapping_add(state[i]).wrapping_add(key[i % key.len()]);
            state.swap(i, usize::from(j));
        }
        Self { state, i: 0, j: 0 }
    }

    pub fn apply(&mut self, data: &mut [u8]) {
        for byte in data {
            self.i = self.i.wrapping_add(1);
            self.j = self.j.wrapping_add(self.state[usize::from(self.i)]);
            self.state.swap(usize::from(self.i), usize::from(self.j));
            let index =
                self.state[usize::from(self.i)].wrapping_add(self.state[usize::from(self.j)]);
            *byte ^= self.state[usize::from(index)];
        }
    }
}

impl Drop for Rc4 {
    fn drop(&mut self) {
        wipe(&mut self.state);
    }
}
