mod keyboard;

use super::{
    graphics::{Rect, Viewport},
    input, invalid,
    windows::Icons,
};
use std::ffi::CString;
use std::io;
use std::os::raw::{c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::os::unix::io::RawFd;
use std::ptr;

type Display = *mut c_void;
pub type Xid = c_ulong;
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
#[derive(Clone, Copy)]
struct AnyEvent {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Display,
    window: Xid,
}

#[repr(C)]
union Event {
    kind: c_int,
    any: AnyEvent,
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
    property = XChangeProperty: fn(Display, Xid, Xid, Xid, c_int, c_int, *const u8, c_int) -> c_int;
    atom = XInternAtom: fn(Display, *const c_char, c_int) -> Xid;
    protocols = XSetWMProtocols: fn(Display, Xid, *mut Xid, c_int) -> c_int;
    map = XMapWindow: fn(Display, Xid) -> c_int;
    iconify = XIconifyWindow: fn(Display, Xid, c_int) -> c_int;
    send_event = XSendEvent: fn(Display, Xid, c_int, c_long, *mut Event) -> c_int;
    destroy = XDestroyWindow: fn(Display, Xid) -> c_int;
    move_resize = XMoveResizeWindow: fn(Display, Xid, c_int, c_int, c_uint, c_uint) -> c_int;
    clear = XClearWindow: fn(Display, Xid) -> c_int;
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

pub enum WindowEvent {
    Expose,
    Close,
    Destroyed,
    Mapped,
    Unmapped,
    Focus(bool),
    Key {
        code: c_uint,
        pressed: bool,
    },
    Button {
        code: u8,
        pressed: bool,
        x: i32,
        y: i32,
    },
    Motion {
        x: i32,
        y: i32,
    },
}

pub struct Connection {
    lib: Xlib,
    display: Display,
    keyboard: Option<Keyboard>,
    protocols: Xid,
    delete: Xid,
    utf8_string: Xid,
    net_wm_name: Xid,
    motif_hints: Xid,
    wm_class: Xid,
    net_wm_icon: Xid,
    net_wm_state: Xid,
    skip_taskbar: Xid,
}

pub struct RemoteWindow<'a> {
    pub id: u32,
    pub icons: &'a Icons,
    pub skip_taskbar: bool,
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
        let atom = |name: &[u8]| unsafe { (lib.atom)(display, name.as_ptr().cast(), 0) };
        Ok(Self {
            protocols: atom(b"WM_PROTOCOLS\0"),
            delete: atom(b"WM_DELETE_WINDOW\0"),
            utf8_string: atom(b"UTF8_STRING\0"),
            net_wm_name: atom(b"_NET_WM_NAME\0"),
            motif_hints: atom(b"_MOTIF_WM_HINTS\0"),
            wm_class: atom(b"WM_CLASS\0"),
            net_wm_icon: atom(b"_NET_WM_ICON\0"),
            net_wm_state: atom(b"_NET_WM_STATE\0"),
            skip_taskbar: atom(b"_NET_WM_STATE_SKIP_TASKBAR\0"),
            lib,
            display,
            keyboard,
        })
    }

    pub fn fd(&self) -> RawFd {
        unsafe { (self.lib.connection)(self.display) }
    }

    pub fn pending(&self) -> usize {
        unsafe { (self.lib.pending)(self.display) as usize }
    }

    // Call only after pending() reported an event.
    pub fn next_event(&self) -> Option<(Xid, WindowEvent)> {
        const NOTIFY_INFERIOR: c_int = 2;
        let mut event = Event { pad: [0; 24] };
        unsafe {
            (self.lib.next)(self.display, &mut event);
            let decoded = match event.kind {
                2 | 3 => WindowEvent::Key {
                    code: event.key_or_button.code,
                    pressed: event.kind == 2,
                },
                4 | 5 => {
                    let button = event.key_or_button;
                    WindowEvent::Button {
                        code: u8::try_from(button.code).ok()?,
                        pressed: event.kind == 4,
                        x: button.position.x,
                        y: button.position.y,
                    }
                }
                6 => WindowEvent::Motion {
                    x: event.pointer.x,
                    y: event.pointer.y,
                },
                9 | 10 if event.focus.detail != NOTIFY_INFERIOR => {
                    WindowEvent::Focus(event.kind == 9)
                }
                12 => WindowEvent::Expose,
                17 => WindowEvent::Destroyed,
                18 => WindowEvent::Unmapped,
                19 => WindowEvent::Mapped,
                33 => {
                    let message = event.client_message;
                    if message.message_type != self.protocols
                        || message.format != 32
                        || message.data[0] as Xid != self.delete
                    {
                        return None;
                    }
                    WindowEvent::Close
                }
                _ => return None,
            };
            Some((event.any.window, decoded))
        }
    }

    pub fn window(
        &self,
        bounds: Rect,
        viewport: Viewport,
        title: &str,
        remote: Option<RemoteWindow<'_>>,
    ) -> io::Result<Window<'_>> {
        const ZPIXMAP: c_int = 2;
        const EXPOSE_MASK: c_long = 1 << 15;
        const STRUCTURE_NOTIFY_MASK: c_long = 1 << 17;
        const FOCUS_CHANGE_MASK: c_long = 1 << 21;
        const INPUT_MASK: c_long = 1 | 1 << 1 | 1 << 2 | 1 << 3 | 1 << 6;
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
                    "native rendering requires a 32-bit X11 image with RGB masks",
                ));
            }
            let id = (x.window)(
                display,
                (x.root)(display, screen),
                x11_position(viewport.x),
                x11_position(viewport.y),
                u32::from(viewport.width),
                u32::from(viewport.height),
                0,
                0,
                0,
            );
            let mut delete = self.delete;
            (x.protocols)(display, id, &mut delete, 1);
            (x.select)(
                display,
                id,
                EXPOSE_MASK | STRUCTURE_NOTIFY_MASK | FOCUS_CHANGE_MASK | INPUT_MASK,
            );
            if remote.is_some() {
                // MWM_HINTS_DECORATIONS is present and its value is zero.
                let hints = [2 as c_ulong, 0, 0, 0, 0];
                (x.property)(
                    display,
                    id,
                    self.motif_hints,
                    self.motif_hints,
                    32,
                    0,
                    hints.as_ptr().cast(),
                    hints.len() as c_int,
                );
            }
            let window = Window {
                connection: self,
                id,
                gc: (x.gc)(display, screen),
                image,
                bounds,
                viewport,
                live: true,
            };
            window.set_title(title)?;
            if let Some(remote) = remote {
                window.set_class(remote.id);
                window.set_icons(remote.icons);
                if remote.skip_taskbar {
                    window.set_property32(self.net_wm_state, 4, &[self.skip_taskbar]);
                    // XA_ATOM
                }
            }
            (x.map)(display, id);
            (x.flush)(display);
            Ok(window)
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
    bounds: Rect,
    viewport: Viewport,
    live: bool,
}

impl Window<'_> {
    pub fn id(&self) -> Xid {
        self.id
    }

    pub fn viewport(&self) -> Viewport {
        self.viewport
    }

    pub fn configure(&mut self, viewport: Viewport) {
        let x = &self.connection.lib;
        let display = self.connection.display;
        unsafe {
            (x.move_resize)(
                display,
                self.id,
                x11_position(viewport.x),
                x11_position(viewport.y),
                u32::from(viewport.width),
                u32::from(viewport.height),
            );
        }
        self.viewport = viewport;
    }

    pub fn set_title(&self, title: &str) -> io::Result<()> {
        let title = CString::new(title).map_err(|_| invalid("invalid window title"))?;
        let display = self.connection.display;
        let x = &self.connection.lib;
        unsafe {
            (x.name)(display, self.id, title.as_ptr());
            (x.property)(
                display,
                self.id,
                self.connection.net_wm_name,
                self.connection.utf8_string,
                8,
                0,
                title.as_ptr().cast(),
                title.as_bytes().len() as c_int,
            );
        }
        Ok(())
    }

    fn set_class(&self, remote_id: u32) {
        // Distinct classes keep class-grouping taskbars from merging unrelated remote windows.
        let class = format!("remoteapp-client-{}-{:x}", std::process::id(), remote_id);
        let value = format!("{class}\0{class}\0");
        let connection = self.connection;
        unsafe {
            (connection.lib.property)(
                connection.display,
                self.id,
                connection.wm_class,
                31, // XA_STRING
                8,
                0,
                value.as_ptr(),
                value.len() as c_int,
            );
        }
    }

    pub fn set_icons(&self, icons: &Icons) {
        let mut values = Vec::new();
        for icon in icons.images() {
            values.extend([c_ulong::from(icon.width), c_ulong::from(icon.height)]);
            values.extend(icon.pixels.iter().copied().map(c_ulong::from));
        }
        if !values.is_empty() {
            self.set_property32(self.connection.net_wm_icon, 6, &values); // XA_CARDINAL
        }
    }

    fn set_property32(&self, property: Xid, kind: Xid, values: &[c_ulong]) {
        // Xlib expects longs in memory for format 32, including when a long is 64 bits.
        let connection = self.connection;
        unsafe {
            (connection.lib.property)(
                connection.display,
                self.id,
                property,
                kind,
                32,
                0,
                values.as_ptr().cast(),
                values.len() as c_int,
            );
        }
    }

    pub fn set_skip_taskbar(&self, skip: bool) {
        let connection = self.connection;
        let x = &connection.lib;
        let mut event = Event { pad: [0; 24] };
        event.client_message = ClientMessage {
            kind: 33,
            serial: 0,
            send_event: 1,
            display: connection.display,
            window: self.id,
            message_type: connection.net_wm_state,
            format: 32,
            data: [
                c_long::from(skip),
                connection.skip_taskbar as c_long,
                0,
                1,
                0,
            ],
        };
        unsafe {
            let root = (x.root)(connection.display, (x.screen)(connection.display));
            (x.send_event)(
                connection.display,
                root,
                0,
                (1 << 19) | (1 << 20),
                &mut event,
            );
        }
    }

    pub fn set_minimized(&self, minimized: bool) {
        let connection = self.connection;
        let x = &connection.lib;
        let display = connection.display;
        unsafe {
            if minimized {
                (x.iconify)(display, self.id, (x.screen)(display));
            } else {
                (x.map)(display, self.id);
            }
        }
    }

    pub fn clear(&self) {
        unsafe { (self.connection.lib.clear)(self.connection.display, self.id) };
    }

    pub fn present(&mut self, pixels: &[u32], region: Rect) {
        assert_eq!(pixels.len(), self.bounds.right * self.bounds.bottom);
        let region = match self
            .bounds
            .intersect(region)
            .and_then(|region| self.viewport.framebuffer_rect().intersect(region))
        {
            Some(region) => region,
            None => return,
        };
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
                left - self.viewport.x,
                top - self.viewport.y,
                (region.right - region.left) as c_uint,
                (region.bottom - region.top) as c_uint,
            );
            (*self.image).data = ptr::null_mut();
            (x.flush)(display);
        }
    }

    pub fn destroyed(&mut self) {
        self.live = false;
    }

    pub fn input(&self, event: WindowEvent, input: &mut input::Queue) {
        match event {
            WindowEvent::Key { code, pressed } => {
                if let Some(key) = self
                    .connection
                    .keyboard
                    .as_ref()
                    .and_then(|keyboard| keyboard.scancodes.get(code as usize))
                    .copied()
                    .flatten()
                {
                    input.key(key, pressed);
                }
            }
            WindowEvent::Button {
                code,
                pressed,
                x,
                y,
            } => {
                if let Some(position) = self.remote_position(x, y, !pressed && input.dragging()) {
                    input.button(code, pressed, position);
                }
            }
            WindowEvent::Motion { x, y } => {
                if let Some(position) = self.remote_position(x, y, input.dragging()) {
                    input.pointer(position);
                }
            }
            WindowEvent::Focus(true) => {
                if let Some(keyboard) = &self.connection.keyboard {
                    keyboard.focus(&self.connection.lib, self.connection.display, input);
                }
            }
            WindowEvent::Focus(false) => input.release_all(),
            _ => {}
        }
    }

    fn remote_position(&self, x: i32, y: i32, clamp: bool) -> Option<(u16, u16)> {
        let convert = |local: i32, origin: i32, extent: u16, frame_size: usize| {
            let local_max = i32::from(extent) - 1;
            let remote = i64::from(local.clamp(0, local_max)) + i64::from(origin);
            let frame_max = frame_size as i64 - 1;
            if clamp || ((0..=local_max).contains(&local) && (0..=frame_max).contains(&remote)) {
                Some(remote.clamp(0, frame_max) as u16)
            } else {
                None
            }
        };
        Some((
            convert(x, self.viewport.x, self.viewport.width, self.bounds.right)?,
            convert(y, self.viewport.y, self.viewport.height, self.bounds.bottom)?,
        ))
    }
}

impl Drop for Window<'_> {
    fn drop(&mut self) {
        let x = &self.connection.lib;
        unsafe {
            if self.live {
                (x.destroy)(self.connection.display, self.id);
                (x.flush)(self.connection.display);
            }
            (x.free_image)(self.image);
        }
    }
}

fn x11_position(position: i32) -> i32 {
    position.clamp(i32::from(i16::MIN), i32::from(i16::MAX))
}
