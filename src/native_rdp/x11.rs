mod keyboard;

use super::{graphics::Rect, input, invalid};
use std::ffi::CString;
use std::io;
use std::os::raw::{c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::os::unix::io::RawFd;
use std::ptr;

type Display = *mut c_void;
type Xid = c_ulong;
type Gc = *mut c_void;
const XKB_CORE_KEYBOARD: c_uint = 0x0100;

#[repr(C)]
struct KeyboardNames {
    // Public XkbNamesRec prefix through the physical key names.
    keycodes: Xid,
    geometry: Xid,
    symbols: Xid,
    types: Xid,
    compat: Xid,
    virtual_modifiers: [Xid; 16],
    indicators: [Xid; 32],
    groups: [Xid; 4],
    keys: *const [u8; 4],
}

#[repr(C)]
struct KeyboardDescription {
    // Public XkbDescRec prefix through the names pointer.
    display: Display,
    flags: u16,
    device_spec: u16,
    min_key_code: u8,
    max_key_code: u8,
    controls: *mut c_void,
    server: *mut c_void,
    map: *mut c_void,
    indicators: *mut c_void,
    names: *const KeyboardNames,
}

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
#[derive(Clone, Copy)]
struct PointerPosition {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Display,
    window: Xid,
    root: Xid,
    subwindow: Xid,
    time: c_ulong,
    x: c_int,
    y: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct KeyOrButton {
    // XKeyEvent and XButtonEvent share this layout through keycode/button.
    position: PointerPosition,
    root_x: c_int,
    root_y: c_int,
    state: c_uint,
    code: c_uint,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FocusChange {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Display,
    window: Xid,
    mode: c_int,
    detail: c_int,
}

#[repr(C)]
union Event {
    kind: c_int,
    client_message: ClientMessage,
    pointer: PointerPosition,
    key_or_button: KeyOrButton,
    focus: FocusChange,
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
    keyboard = XkbGetMap: fn(Display, c_uint, c_uint) -> *mut KeyboardDescription;
    key_names = XkbGetNames: fn(Display, c_uint, *mut KeyboardDescription) -> c_int;
    free_keyboard = XkbFreeKeyboard: fn(*mut KeyboardDescription, c_uint, c_int) -> ();
    indicators = XkbGetIndicatorState: fn(Display, c_uint, *mut c_uint) -> c_int;
    autorepeat = XkbSetDetectableAutoRepeat: fn(Display, c_int, *mut c_int) -> c_int;
    query_keys = XQueryKeymap: fn(Display, *mut c_char) -> c_int;
}

struct Keyboard {
    scancodes: [Option<input::ScanCode>; 256],
    lock_masks: [u32; 4],
}

impl Keyboard {
    fn load(x: &Xlib, display: Display) -> Option<Self> {
        const XKB_NAMES_MASK: c_uint = (1 << 8) | (1 << 9); // Indicator and key names.
        const XKB_ALL_COMPONENTS: c_uint = 0x7f;
        unsafe {
            let keyboard = (x.keyboard)(display, 0, XKB_CORE_KEYBOARD);
            if keyboard.is_null() {
                return None;
            }
            if (x.key_names)(display, XKB_NAMES_MASK, keyboard) != 0 {
                (x.free_keyboard)(keyboard, XKB_ALL_COMPONENTS, 1);
                return None;
            }
            let desc = &*keyboard;
            let result = desc
                .names
                .as_ref()
                .filter(|names| !names.keys.is_null())
                .map(|names| {
                    let mut scancodes = [None; 256];
                    let key_names =
                        std::slice::from_raw_parts(names.keys, usize::from(desc.max_key_code) + 1);
                    for index in usize::from(desc.min_key_code)..key_names.len() {
                        scancodes[index] = keyboard::key(key_names[index]);
                    }
                    let indicators = [
                        b"Scroll Lock\0".as_slice(),
                        b"Num Lock\0",
                        b"Caps Lock\0",
                        b"Kana\0",
                    ];
                    let lock_masks = indicators.map(|name| {
                        let atom = (x.atom)(display, name.as_ptr().cast(), 1);
                        if atom == 0 {
                            return 0;
                        }
                        names
                            .indicators
                            .iter()
                            .position(|&indicator| indicator == atom)
                            .map_or(0, |index| 1 << index)
                    });
                    (x.autorepeat)(display, 1, ptr::null_mut());
                    Self {
                        scancodes,
                        lock_masks,
                    }
                });
            (x.free_keyboard)(keyboard, XKB_ALL_COMPONENTS, 1);
            result
        }
    }

    fn focus(&self, x: &Xlib, display: Display, input: &mut input::Queue) {
        let mut indicators = 0;
        if unsafe { (x.indicators)(display, XKB_CORE_KEYBOARD, &mut indicators) } == 0 {
            let mut locks = 0;
            for (index, mask) in self.lock_masks.iter().enumerate() {
                if mask & indicators != 0 {
                    locks |= 1 << index;
                }
            }
            input.synchronize(locks);
        }
        let mut pressed = [0u8; 32];
        unsafe { (x.query_keys)(display, pressed.as_mut_ptr().cast()) };
        // Restore held modifiers without replaying text keys used during a local focus switch.
        for (code, &key) in self.scancodes.iter().enumerate() {
            if let Some(key) = key {
                if key.is_modifier() && pressed[code / 8] & (1 << (code % 8)) != 0 {
                    input.key(key, true);
                }
            }
        }
    }
}

pub struct Connection {
    lib: Xlib,
    display: Display,
    keyboard: Option<Keyboard>,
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
        let keyboard = Keyboard::load(&lib, display);
        if keyboard.is_none() {
            eprintln!("X11 keyboard input is unavailable because XKB physical key names could not be read.");
        }
        Ok(Self {
            lib,
            display,
            keyboard,
        })
    }

    pub fn window(&self, bounds: Rect, title: &str) -> io::Result<Window<'_>> {
        const ZPIXMAP: c_int = 2;
        const EXPOSE_MASK: c_long = 1 << 15;
        const STRUCTURE_NOTIFY_MASK: c_long = 1 << 17;
        const FOCUS_CHANGE_MASK: c_long = 1 << 21;
        const INPUT_MASK: c_long = 1 | 1 << 1 | 1 << 2 | 1 << 3 | 1 << 6;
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
            (x.select)(
                display,
                id,
                EXPOSE_MASK | STRUCTURE_NOTIFY_MASK | FOCUS_CHANGE_MASK | INPUT_MASK,
            );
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
                focused: false,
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
    focused: bool,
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

    pub fn has_events(&self) -> bool {
        unsafe { (self.connection.lib.pending)(self.connection.display) > 0 }
    }

    pub fn process_events(&mut self, pixels: &[u32], input: &mut input::Queue) -> bool {
        const KEY_PRESS: c_int = 2;
        const KEY_RELEASE: c_int = 3;
        const BUTTON_PRESS: c_int = 4;
        const BUTTON_RELEASE: c_int = 5;
        const MOTION: c_int = 6;
        const FOCUS_IN: c_int = 9;
        const FOCUS_OUT: c_int = 10;
        const NOTIFY_INFERIOR: c_int = 2;
        const EXPOSE: c_int = 12;
        const DESTROY_NOTIFY: c_int = 17;
        const CLIENT_MESSAGE: c_int = 33;
        let x = &self.connection.lib;
        let display = self.connection.display;
        let mut repaint = false;
        unsafe {
            let count = (x.pending)(display).min(128);
            for _ in 0..count {
                let mut event = Event { pad: [0; 24] };
                (x.next)(display, &mut event);
                match event.kind {
                    KEY_PRESS | KEY_RELEASE if self.focused => {
                        let code = event.key_or_button.code as usize;
                        if let Some(key) = self
                            .connection
                            .keyboard
                            .as_ref()
                            .and_then(|keyboard| keyboard.scancodes.get(code))
                            .copied()
                            .flatten()
                        {
                            input.key(key, event.kind == KEY_PRESS);
                        }
                    }
                    BUTTON_PRESS | BUTTON_RELEASE => {
                        let button = event.key_or_button;
                        let pressed = event.kind == BUTTON_PRESS;
                        if let (Ok(code), Some(position)) = (
                            u8::try_from(button.code),
                            self.remote_position(button.position, !pressed && input.dragging()),
                        ) {
                            input.button(code, pressed, position);
                        }
                    }
                    MOTION => {
                        if let Some(position) =
                            self.remote_position(event.pointer, input.dragging())
                        {
                            input.pointer(position);
                        }
                    }
                    FOCUS_IN if event.focus.detail != NOTIFY_INFERIOR && !self.focused => {
                        self.focused = true;
                        if let Some(keyboard) = &self.connection.keyboard {
                            keyboard.focus(x, display, input);
                        }
                    }
                    FOCUS_OUT if event.focus.detail != NOTIFY_INFERIOR => {
                        self.focused = false;
                        input.release_all();
                    }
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

    fn remote_position(&self, pointer: PointerPosition, clamp: bool) -> Option<(u16, u16)> {
        let max_x = self.bounds.right as c_int - 1;
        let max_y = self.bounds.bottom as c_int - 1;
        if clamp || ((0..=max_x).contains(&pointer.x) && (0..=max_y).contains(&pointer.y)) {
            Some((
                pointer.x.clamp(0, max_x) as u16,
                pointer.y.clamp(0, max_y) as u16,
            ))
        } else {
            None
        }
    }
}

impl Drop for Window<'_> {
    fn drop(&mut self) {
        unsafe { (self.connection.lib.free_image)(self.image) };
    }
}
