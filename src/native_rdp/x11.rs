use super::{graphics::Rect, invalid};
use std::ffi::CString;
use std::io;
use std::os::raw::{c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::os::unix::io::RawFd;
use std::ptr;

type Display = *mut c_void;
type Xid = c_ulong;
type Gc = *mut c_void;

#[repr(C)]
struct Image {
    // Public prefix of XImage, through the visual masks.
    width: c_int,
    height: c_int,
    xoffset: c_int,
    format: c_int,
    data: *mut c_char,
    byte_order: c_int,
    bitmap_unit: c_int,
    bitmap_bit_order: c_int,
    bitmap_pad: c_int,
    depth: c_int,
    bytes_per_line: c_int,
    bits_per_pixel: c_int,
    red_mask: c_ulong,
    green_mask: c_ulong,
    blue_mask: c_ulong,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ClientMessage {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Display,
    window: Xid,
    message_type: Xid,
    format: c_int,
    data: [c_long; 5],
}

#[repr(C)]
union Event {
    kind: c_int,
    client_message: ClientMessage,
    pad: [c_long; 24],
}

#[link(name = "dl")]
extern "C" {
    fn dlopen(file: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}

struct Library(*mut c_void);

impl Drop for Library {
    fn drop(&mut self) {
        unsafe { dlclose(self.0) };
    }
}

// Load Xlib only for the graphical entry point, including on Debian 10.
macro_rules! xlib {
    ($($alias:ident = $symbol:ident : fn($($arg:ty),*) -> $result:ty;)*) => {
        struct Xlib {
            _library: Library,
            $($alias: unsafe extern "C" fn($($arg),*) -> $result,)*
        }

        impl Xlib {
            fn load() -> io::Result<Self> {
                const RTLD_NOW: c_int = 2;
                let handle = unsafe { dlopen(b"libX11.so.6\0".as_ptr().cast(), RTLD_NOW) };
                if handle.is_null() {
                    return Err(io::Error::new(io::ErrorKind::NotFound, "install libX11 (libx11-6 on Debian)"));
                }
                let library = Library(handle);
                Ok(Self {
                    $($alias: {
                        let address = unsafe { dlsym(handle, concat!(stringify!($symbol), "\0").as_ptr().cast()) };
                        if address.is_null() {
                            return Err(invalid(concat!("missing Xlib function ", stringify!($symbol))));
                        }
                        unsafe { std::mem::transmute::<_, unsafe extern "C" fn($($arg),*) -> $result>(address) }
                    },)*
                    _library: library,
                })
            }
        }
    };
}

xlib! {
    open = XOpenDisplay: fn(*const c_char) -> Display;
    close = XCloseDisplay: fn(Display) -> c_int;
    screen = XDefaultScreen: fn(Display) -> c_int;
    root = XRootWindow: fn(Display, c_int) -> Xid;
    depth = XDefaultDepth: fn(Display, c_int) -> c_int;
    visual = XDefaultVisual: fn(Display, c_int) -> *mut c_void;
    connection = XConnectionNumber: fn(Display) -> c_int;
    window = XCreateSimpleWindow: fn(Display, Xid, c_int, c_int, c_uint, c_uint, c_uint, c_ulong, c_ulong) -> Xid;
    select = XSelectInput: fn(Display, Xid, c_long) -> c_int;
    name = XStoreName: fn(Display, Xid, *const c_char) -> c_int;
    atom = XInternAtom: fn(Display, *const c_char, c_int) -> Xid;
    protocols = XSetWMProtocols: fn(Display, Xid, *mut Xid, c_int) -> c_int;
    map = XMapWindow: fn(Display, Xid) -> c_int;
    gc = XDefaultGC: fn(Display, c_int) -> Gc;
    image = XCreateImage: fn(Display, *mut c_void, c_uint, c_int, c_int, *mut c_char, c_uint, c_uint, c_int, c_int) -> *mut Image;
    free_image = XDestroyImage: fn(*mut Image) -> c_int;
    put = XPutImage: fn(Display, Xid, Gc, *mut Image, c_int, c_int, c_int, c_int, c_uint, c_uint) -> c_int;
    flush = XFlush: fn(Display) -> c_int;
    pending = XPending: fn(Display) -> c_int;
    next = XNextEvent: fn(Display, *mut Event) -> c_int;
}

pub struct Connection {
    lib: Xlib,
    display: Display,
}

impl Connection {
    pub fn open() -> io::Result<Self> {
        let lib = Xlib::load()?;
        let display = unsafe { (lib.open)(ptr::null()) };
        if display.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "could not open X11 display (set DISPLAY and check X11 authorization)",
            ));
        }
        Ok(Self { lib, display })
    }

    pub fn window(&self, bounds: Rect, title: &str) -> io::Result<Window<'_>> {
        const ZPIXMAP: c_int = 2;
        const EXPOSE_MASK: c_long = 1 << 15;
        const STRUCTURE_NOTIFY_MASK: c_long = 1 << 17;
        let title = CString::new(title).map_err(|_| invalid("invalid window title"))?;
        let width = bounds.right as c_uint;
        let height = bounds.bottom as c_uint;
        let x = &self.lib;
        let display = self.display;
        unsafe {
            let screen = (x.screen)(display);
            let depth = (x.depth)(display, screen);
            let visual = (x.visual)(display, screen);
            let image = (x.image)(
                display,
                visual,
                depth as c_uint,
                ZPIXMAP,
                0,
                ptr::null_mut(),
                width,
                height,
                32,
                0,
            );
            let layout = image
                .as_ref()
                .ok_or_else(|| invalid("could not create X11 image"))?;
            if layout.bits_per_pixel != 32
                || layout.byte_order != c_int::from(cfg!(target_endian = "big"))
                || layout.bytes_per_line != (width * 4) as c_int
                || (layout.red_mask, layout.green_mask, layout.blue_mask)
                    != (0xff0000, 0xff00, 0xff)
            {
                (x.free_image)(image);
                return Err(invalid(
                    "native preview requires a 32-bit X11 image with RGB masks",
                ));
            }
            let id = (x.window)(
                display,
                (x.root)(display, screen),
                0,
                0,
                width,
                height,
                0,
                0,
                0,
            );
            let protocols = (x.atom)(display, b"WM_PROTOCOLS\0".as_ptr().cast(), 0);
            let mut delete = (x.atom)(display, b"WM_DELETE_WINDOW\0".as_ptr().cast(), 0);
            (x.protocols)(display, id, &mut delete, 1);
            (x.select)(display, id, EXPOSE_MASK | STRUCTURE_NOTIFY_MASK);
            (x.name)(display, id, title.as_ptr());
            (x.map)(display, id);
            (x.flush)(display);
            Ok(Window {
                connection: self,
                id,
                gc: (x.gc)(display, screen),
                image,
                protocols,
                delete,
                bounds,
            })
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        unsafe { (self.lib.close)(self.display) };
    }
}

pub struct Window<'a> {
    connection: &'a Connection,
    id: Xid,
    gc: Gc,
    image: *mut Image,
    protocols: Xid,
    delete: Xid,
    bounds: Rect,
}

impl Window<'_> {
    pub fn fd(&self) -> RawFd {
        unsafe { (self.connection.lib.connection)(self.connection.display) }
    }

    pub fn present(&mut self, pixels: &[u32], region: Rect) {
        assert_eq!(pixels.len(), self.bounds.right * self.bounds.bottom);
        let x = &self.connection.lib;
        let display = self.connection.display;
        let left = region.left as c_int;
        let top = region.top as c_int;
        // XPutImage copies the borrowed frame data before returning.
        unsafe {
            (*self.image).data = pixels.as_ptr() as *mut c_char;
            (x.put)(
                display,
                self.id,
                self.gc,
                self.image,
                left,
                top,
                left,
                top,
                (region.right - region.left) as c_uint,
                (region.bottom - region.top) as c_uint,
            );
            (*self.image).data = ptr::null_mut();
            (x.flush)(display);
        }
    }

    pub fn process_events(&mut self, pixels: &[u32]) -> bool {
        const EXPOSE: c_int = 12;
        const DESTROY_NOTIFY: c_int = 17;
        const CLIENT_MESSAGE: c_int = 33;
        let x = &self.connection.lib;
        let display = self.connection.display;
        let mut repaint = false;
        unsafe {
            let count = (x.pending)(display);
            for _ in 0..count {
                let mut event = Event { pad: [0; 24] };
                (x.next)(display, &mut event);
                match event.kind {
                    EXPOSE => repaint = true,
                    DESTROY_NOTIFY => return false,
                    CLIENT_MESSAGE => {
                        let message = event.client_message;
                        if message.window == self.id
                            && message.message_type == self.protocols
                            && message.format == 32
                            && message.data[0] as Xid == self.delete
                        {
                            return false;
                        }
                    }
                    _ => {}
                }
            }
        }
        if repaint {
            self.present(pixels, self.bounds);
        }
        true
    }
}

impl Drop for Window<'_> {
    fn drop(&mut self) {
        unsafe { (self.connection.lib.free_image)(self.image) };
    }
}
