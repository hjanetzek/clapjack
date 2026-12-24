// SPDX-License-Identifier: AGPL-3.0-or-later
//! X11 windows for plugins' embedded editors, through libxcb opened at run time: a process that shows none, or a device
//! without X, needs no such library. The plugin draws on a connection of its own, in a window it puts inside this one
//! (XEMBED, https://specifications.freedesktop.org/xembed-spec/latest/). Unlike Xlib, xcb ends no process on an error.
//! A Wayland desktop shows these through its Xwayland.

use super::Calls;
use crate::isolated::{poll, PollFd, POLLIN};
use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_int, c_void, CStr};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

type Conn = *mut c_void;
type Xid = u32;
#[repr(C)]
#[derive(Clone, Copy)]
struct Cookie(u32);
#[repr(C)]
struct Screen {
    root: Xid, // the fields after it are not read here
    _colormap: Xid,
    _white: u32,
    black: u32,
}
#[repr(C)]
struct ScreenIterator {
    data: *mut Screen,
    rem: c_int,
    _index: c_int,
}
#[repr(C)]
struct AtomReply {
    _head: [u32; 2],
    atom: Xid,
}
extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    #[link_name = "free"]
    fn libc_free(p: *mut c_void);
}

/// libxcb's calls, as xcb.h and xproto.h declare them.
macro_rules! library {
    ($($name:ident: $symbol:literal fn($($t:ty),*) $(-> $r:ty)?;)*) => {
        struct Xcb { $($name: unsafe extern "C" fn($($t),*) $(-> $r)?,)* }
        impl Xcb {
            fn open() -> Option<Xcb> {
                // SAFETY: NUL-terminated names; the library stays open for the process's life, so its symbols do; each is
                // checked, and called with the signature its header gives.
                unsafe {
                    let library = dlopen(c"libxcb.so.1".as_ptr(), 2); // RTLD_NOW
                    if library.is_null() {
                        return None;
                    }
                    Some(Xcb { $($name: {
                        let f = dlsym(library, $symbol.as_ptr());
                        if f.is_null() {
                            return None;
                        }
                        std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($t),*) $(-> $r)?>(f)
                    },)* })
                }
            }
        }
    };
}
library! {
    connect: c"xcb_connect" fn(*const c_char, *mut c_int) -> Conn;
    disconnect: c"xcb_disconnect" fn(Conn);
    has_error: c"xcb_connection_has_error" fn(Conn) -> c_int;
    descriptor: c"xcb_get_file_descriptor" fn(Conn) -> c_int;
    setup: c"xcb_get_setup" fn(Conn) -> *const c_void;
    screens: c"xcb_setup_roots_iterator" fn(*const c_void) -> ScreenIterator;
    next_screen: c"xcb_screen_next" fn(*mut ScreenIterator);
    generate_id: c"xcb_generate_id" fn(Conn) -> Xid;
    flush: c"xcb_flush" fn(Conn) -> c_int;
    next_event: c"xcb_poll_for_event" fn(Conn) -> *mut [u8; 32];
    create_window: c"xcb_create_window" fn(Conn, u8, Xid, Xid, i16, i16, u16, u16, u16, u16, u32, u32, *const u32) -> Cookie;
    destroy_window: c"xcb_destroy_window" fn(Conn, Xid) -> Cookie;
    map_window: c"xcb_map_window" fn(Conn, Xid) -> Cookie;
    unmap_window: c"xcb_unmap_window" fn(Conn, Xid) -> Cookie;
    configure_window: c"xcb_configure_window" fn(Conn, Xid, u16, *const u32) -> Cookie;
    change_property: c"xcb_change_property" fn(Conn, u8, Xid, Xid, Xid, u8, u32, *const c_void) -> Cookie;
    intern_atom: c"xcb_intern_atom" fn(Conn, u8, u16, *const c_char) -> Cookie;
    intern_atom_reply: c"xcb_intern_atom_reply" fn(Conn, Cookie, *mut *mut c_void) -> *mut AtomReply;
    get_property: c"xcb_get_property" fn(Conn, u8, Xid, Xid, Xid, u32, u32) -> Cookie;
    get_property_reply: c"xcb_get_property_reply" fn(Conn, Cookie, *mut *mut c_void) -> *mut c_void;
    property_value: c"xcb_get_property_value" fn(*const c_void) -> *mut c_void;
    property_length: c"xcb_get_property_value_length" fn(*const c_void) -> c_int;
    send_event: c"xcb_send_event" fn(Conn, u8, Xid, u32, *const c_char) -> Cookie;
}
fn library() -> Option<&'static Xcb> {
    static XCB: OnceLock<Option<Xcb>> = OnceLock::new();
    XCB.get_or_init(Xcb::open).as_ref()
}

// X11's own numbers (X.h, Xatom.h, Xutil.h) and XEMBED's.
const ATOM: Xid = 4;
const ANY: Xid = 0; // AnyPropertyType
const RESOURCE_MANAGER: Xid = 23;
const STRING: Xid = 31;
const WM_NAME: Xid = 39;
const WM_NORMAL_HINTS: Xid = 40;
const WM_SIZE_HINTS: Xid = 41;
const WM_CLASS: Xid = 67;
const CW_BACK_PIXEL: u32 = 1 << 1;
const CW_EVENT_MASK: u32 = 1 << 11;
const STRUCTURE_NOTIFY: u32 = 1 << 17;
const SUBSTRUCTURE_NOTIFY: u32 = 1 << 19;
const SUBSTRUCTURE_REDIRECT: u32 = 1 << 20;
const FOCUS_CHANGE: u32 = 1 << 21;
const FOCUS_IN: u8 = 9;
const FOCUS_OUT: u8 = 10;
const CREATE_NOTIFY: u8 = 16;
const DESTROY_NOTIFY: u8 = 17;
const REPARENT_NOTIFY: u8 = 21;
const CONFIGURE_NOTIFY: u8 = 22;
const CLIENT_MESSAGE: u8 = 33;
const XEMBED_EMBEDDED_NOTIFY: u32 = 0;
const XEMBED_WINDOW_ACTIVATE: u32 = 1;
const XEMBED_WINDOW_DEACTIVATE: u32 = 2;
const XEMBED_FOCUS_IN: u32 = 4;
const XEMBED_FOCUS_OUT: u32 = 5;
const MOST: u32 = 32767; // a window's largest side

struct Atoms {
    protocols: Xid,
    delete: Xid,
    net_name: Xid,
    utf8: Xid,
    active: Xid,
    xembed: Xid,
    xembed_info: Xid,
}
/// The main thread's connection to the X server, made with its first window and closed with its last.
struct Display {
    x: &'static Xcb,
    c: Conn,
    root: Xid,
    black: u32,
    atoms: Atoms,
    windows: RefCell<Vec<Rc<Inner>>>,
}
struct Inner {
    id: Xid,
    calls: Calls,
    size: Cell<(u32, u32)>,
    resizable: Cell<bool>,
    /// The plugin's window in this one, once it speaks XEMBED (its _XEMBED_INFO is there).
    child: Cell<Xid>,
}
pub struct Window {
    display: Rc<Display>,
    inner: Rc<Inner>,
}
thread_local!(static DISPLAY: RefCell<std::rc::Weak<Display>> = const { RefCell::new(std::rc::Weak::new()) });

impl Drop for Display {
    fn drop(&mut self) {
        // SAFETY: open's connection, closed once.
        unsafe { (self.x.disconnect)(self.c) }
    }
}
impl Display {
    /// The thread's connection, or a new one to $DISPLAY.
    fn get() -> Option<Rc<Display>> {
        if let Some(d) = Self::current().filter(|d| d.alive()) {
            return Some(d);
        }
        let d = Rc::new(Self::open()?);
        DISPLAY.with(|t| *t.borrow_mut() = Rc::downgrade(&d));
        Some(d)
    }
    fn current() -> Option<Rc<Display>> {
        DISPLAY.with(|t| t.borrow().upgrade())
    }
    fn alive(&self) -> bool {
        // SAFETY: the live connection.
        unsafe { (self.x.has_error)(self.c) == 0 }
    }
    fn open() -> Option<Display> {
        let x = library()?;
        let mut number = 0;
        let none = Atoms { protocols: 0, delete: 0, net_name: 0, utf8: 0, active: 0, xembed: 0, xembed_info: 0 };
        // SAFETY: xcb_connect's own connection, never null, disconnected by Display's drop; the setup and its screens are the
        // connection's, read while it has no error.
        let mut d = unsafe { Display { x, c: (x.connect)(std::ptr::null(), &mut number), root: 0, black: 0, atoms: none, windows: RefCell::default() } };
        if !d.alive() {
            return None;
        }
        // SAFETY: as above; the iterator stays within its rem screens.
        unsafe {
            let mut i = (x.screens)((x.setup)(d.c));
            while number > 0 && i.rem > 1 {
                (x.next_screen)(&mut i);
                number -= 1;
            }
            if i.rem < 1 {
                return None;
            }
            (d.root, d.black) = ((*i.data).root, (*i.data).black);
        }
        d.atoms = Atoms {
            protocols: d.atom("WM_PROTOCOLS")?,
            delete: d.atom("WM_DELETE_WINDOW")?,
            net_name: d.atom("_NET_WM_NAME")?,
            utf8: d.atom("UTF8_STRING")?,
            active: d.atom("_NET_ACTIVE_WINDOW")?,
            xembed: d.atom("_XEMBED")?,
            xembed_info: d.atom("_XEMBED_INFO")?,
        };
        Some(d)
    }
    /// An atom by name. Its answer comes after the server has done all asked before it on this connection.
    fn atom(&self, name: &str) -> Option<Xid> {
        // SAFETY: the name's bytes and length; the reply is malloc's, freed here.
        unsafe {
            let reply = (self.x.intern_atom_reply)(self.c, (self.x.intern_atom)(self.c, 0, name.len() as u16, name.as_ptr().cast()), std::ptr::null_mut());
            let atom = reply.as_ref().map(|r| r.atom);
            libc_free(reply.cast());
            atom
        }
    }
    /// A window's property, up to 64 KiB of it; empty where it has none (or is gone).
    fn property(&self, window: Xid, name: Xid) -> Vec<u8> {
        // SAFETY: the reply is malloc's and holds property_length bytes at property_value; freed here.
        unsafe {
            let reply = (self.x.get_property_reply)(self.c, (self.x.get_property)(self.c, 0, window, name, ANY, 0, 16384), std::ptr::null_mut());
            if reply.is_null() {
                return Vec::new();
            }
            let length = (self.x.property_length)(reply).max(0) as usize;
            let bytes = if length == 0 { Vec::new() } else { std::slice::from_raw_parts((self.x.property_value)(reply).cast::<u8>(), length).to_vec() };
            libc_free(reply);
            bytes
        }
    }
    fn set_property(&self, window: Xid, name: Xid, type_: Xid, format: u8, bytes: &[u8]) {
        let count = bytes.len() as u32 / (u32::from(format) / 8);
        // SAFETY: count items of format bits, which bytes holds.
        unsafe { (self.x.change_property)(self.c, 0, window, name, type_, format, count, bytes.as_ptr().cast()) };
    }
    /// A client message about `window`, sent to `to`.
    fn message(&self, to: Xid, mask: u32, window: Xid, type_: Xid, data: [u32; 5]) {
        let mut event = [0u8; 32];
        (event[0], event[1]) = (CLIENT_MESSAGE, 32);
        event[4..8].copy_from_slice(&window.to_ne_bytes());
        event[8..12].copy_from_slice(&type_.to_ne_bytes());
        event[12..].copy_from_slice(&words(&data));
        // SAFETY: an event's 32 bytes.
        unsafe { (self.x.send_event)(self.c, 0, to, mask, event.as_ptr().cast()) };
    }
    fn xembed(&self, child: Xid, what: u32, data: u32) {
        self.message(child, 0, child, self.atoms.xembed, [0, what, 0, data, 0]);
    }
    fn flush(&self) {
        // SAFETY: the live connection.
        unsafe { (self.x.flush)(self.c) };
    }

    /// The events waiting, handled. A window's sizes come down to its last: a drag sends many.
    fn events(&self) {
        let mut sized: Vec<(Rc<Inner>, (u32, u32))> = Vec::new();
        for _ in 0..1000 {
            // SAFETY: an event of at least 32 bytes, malloc's, freed here.
            let event = unsafe {
                let e = (self.x.next_event)(self.c);
                if e.is_null() {
                    break;
                }
                let copy = *e;
                libc_free(e.cast());
                copy
            };
            let word = |at: usize| u32::from_ne_bytes([event[at], event[at + 1], event[at + 2], event[at + 3]]);
            let half = |at: usize| u32::from(u16::from_ne_bytes([event[at], event[at + 1]]));
            let ours = |id: Xid| self.windows.borrow().iter().find(|w| w.id == id).cloned();
            let Some(w) = ours(word(4)) else { continue };
            match event[0] & 0x7f {
                CLIENT_MESSAGE if word(8) == self.atoms.protocols && word(12) == self.atoms.delete => {
                    // SAFETY: the window's own; its context is its host, alive while it is.
                    unsafe {
                        (self.x.unmap_window)(self.c, w.id);
                        (w.calls.closing)(w.calls.context); // the host destroys the plugin's view, then the window
                    }
                }
                CONFIGURE_NOTIFY if word(8) == w.id => {
                    sized.retain(|(other, _)| other.id != w.id);
                    sized.push((w, (half(20), half(22))));
                }
                CREATE_NOTIFY => self.embed(&w, word(8)),
                REPARENT_NOTIFY if word(8) != w.id && word(12) == w.id => self.embed(&w, word(8)),
                DESTROY_NOTIFY if word(8) == w.child.get() => w.child.set(0),
                // Not the focus's moves within the window, nor those that follow the pointer (NotifyInferior, NotifyPointer).
                kind @ (FOCUS_IN | FOCUS_OUT) if w.child.get() != 0 && event[1] != 2 && event[1] != 5 => {
                    for what in if kind == FOCUS_IN { [XEMBED_WINDOW_ACTIVATE, XEMBED_FOCUS_IN] } else { [XEMBED_FOCUS_OUT, XEMBED_WINDOW_DEACTIVATE] } {
                        self.xembed(w.child.get(), what, 0);
                    }
                }
                _ => {}
            }
        }
        for (w, size) in sized {
            if size == w.size.get() {
                continue; // moved, or a size asked here
            }
            w.size.set(size);
            let (mut width, mut height) = size;
            // SAFETY: as closing.
            unsafe { (w.calls.resized)(w.calls.context, &mut width, &mut height) };
            if (width, height) != size {
                self.resize(&w, width, height);
            }
        }
        self.flush();
    }
    /// The plugin's window put in the host's: XEMBED's welcome where it speaks that.
    fn embed(&self, w: &Inner, child: Xid) {
        if self.property(child, self.atoms.xembed_info).len() >= 8 {
            w.child.set(child);
            self.xembed(child, XEMBED_EMBEDDED_NOTIFY, w.id);
        }
    }
    fn resize(&self, w: &Inner, width: u32, height: u32) {
        let size = [width.clamp(1, MOST), height.clamp(1, MOST)];
        w.size.set((size[0], size[1]));
        self.hints(w);
        // SAFETY: the width's and height's values, as the mask says.
        unsafe { (self.x.configure_window)(self.c, w.id, 4 | 8, size.as_ptr()) };
        self.flush();
    }
    /// WM_NORMAL_HINTS: a window that is not resizable keeps its size.
    fn hints(&self, w: &Inner) {
        let mut hints = [0u32; 18];
        if !w.resizable.get() {
            let (width, height) = w.size.get();
            hints[0] = 1 << 4 | 1 << 5; // PMinSize, PMaxSize
            (hints[5], hints[6], hints[7], hints[8]) = (width, height, width, height);
        }
        self.set_property(w.id, WM_NORMAL_HINTS, WM_SIZE_HINTS, 32, &words(&hints));
    }
}
fn words<const N: usize>(w: &[u32; N]) -> Vec<u8> {
    w.iter().flat_map(|w| w.to_ne_bytes()).collect()
}
/// Xft.dpi in the server's resources (the desktop's scale, 96 at 100%), as a scale.
fn dpi_scale(resources: &[u8]) -> Option<f64> {
    let dpi: f64 = String::from_utf8_lossy(resources).lines().find_map(|l| l.strip_prefix("Xft.dpi:")?.trim().parse().ok())?;
    (24.0..=960.0).contains(&dpi).then_some(dpi / 96.0)
}

/// X11, where there is a display to try and a libxcb to try it with.
pub fn api() -> *const c_char {
    if std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty()) && library().is_some() {
        c"x11".as_ptr()
    } else {
        std::ptr::null()
    }
}

/// The atoms a window manager makes, made on the server too: an editor's toolkit may look some up only if they exist and
/// then use them (JUCE 8 asks for all it uses so, WM_PROTOCOLS too; its XGetWindowProperty of WM_STATE gave BadAtom
/// without a manager, ending the process). Not KDE's or GNOME's own (_KDE_NET_WM_WINDOW_TYPE_OVERRIDE, _WIN_HINTS,
/// KWM_WIN_DECORATION): JUCE takes those as the desktop's, and sets them. JUCE
/// caches them as the plugin starts (its entry, its init, sometimes on a thread of its own): made by prepare, before the
/// binary loads.
const MANAGER_ATOMS: [&str; 31] = [
    "WM_PROTOCOLS",
    "WM_DELETE_WINDOW",
    "WM_TAKE_FOCUS",
    "WM_CHANGE_STATE",
    "WM_STATE",
    "_NET_WM_STATE",
    "_NET_WM_STATE_HIDDEN",
    "_NET_WM_STATE_FOCUSED",
    "_NET_WM_STATE_FULLSCREEN",
    "_NET_WM_STATE_SKIP_TASKBAR",
    "_NET_FRAME_EXTENTS",
    "_NET_ACTIVE_WINDOW",
    "_NET_SUPPORTED",
    "_NET_WM_NAME",
    "_NET_WM_PID",
    "_NET_WM_PING",
    "_NET_WM_ICON",
    "_NET_WM_WINDOW_TYPE",
    "_NET_WM_WINDOW_TYPE_NORMAL",
    "_NET_WM_WINDOW_TYPE_COMBO",
    "_NET_WM_STATE_MAXIMIZED_HORZ",
    "_NET_WM_STATE_MAXIMIZED_VERT",
    "_NET_WM_STATE_ABOVE",
    "_NET_WM_ALLOWED_ACTIONS",
    "_NET_WM_MOVERESIZE",
    "_NET_WM_USER_TIME",
    "_NET_WORKAREA",
    "_MOTIF_WM_HINTS",
    "_XEMBED",
    "_XEMBED_INFO",
    "UTF8_STRING",
];
/// XErrorEvent's head (Xlib.h, LP64)
#[repr(C)]
struct XErrorEvent {
    kind: c_int,
    display: *mut c_void,
    resource: Xid64,
    serial: u64,
    error_code: u8,
    request_code: u8,
    minor_code: u8,
}
type Xid64 = u64;
/// An editor's own Xlib connection's error, said, not fatal: Xlib's default handler ends the process, and an editor makes
/// requests on windows already gone (JUCE's, closing late). Xlib has one handler for the process.
unsafe extern "C" fn x_error(_: *mut c_void, e: *mut XErrorEvent) -> c_int {
    // SAFETY: Xlib's event for the call.
    if let Some(e) = unsafe { e.as_ref() } {
        eprintln!("X error {} (request {}.{}, resource {:#x}), ignored", e.error_code, e.request_code, e.minor_code, e.resource);
    }
    0
}
/// Once a process, before a plugin's binary loads, where there is a display: the window manager's atoms on the server, and
/// libX11's error handler set (libX11 opened for it, as editors use it), so a toolkit that saves the handler it finds
/// and restores it gets this one back. The connection that made the atoms stays open: a server with no other client
/// (Xvfb without -noreset) resets when its last one closes, and forgets them.
pub fn prepare() {
    static DONE: OnceLock<()> = OnceLock::new();
    DONE.get_or_init(|| {
        if !std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty()) {
            return;
        }
        let Some(x) = library() else { return };
        let mut number = 0;
        // SAFETY: xcb_connect's own connection, kept for the process; the names' bytes and lengths; replies malloc's, freed.
        unsafe {
            let c = (x.connect)(std::ptr::null(), &mut number);
            if (x.has_error)(c) == 0 {
                for name in MANAGER_ATOMS {
                    libc_free((x.intern_atom_reply)(c, (x.intern_atom)(c, 0, name.len() as u16, name.as_ptr().cast()), std::ptr::null_mut()).cast());
                }
            } else {
                (x.disconnect)(c);
            }
        }
        // SAFETY: libX11's own XSetErrorHandler, by its Xlib.h signature; the library stays open for the process.
        unsafe {
            let xlib = dlopen(c"libX11.so.6".as_ptr(), 2);
            if !xlib.is_null() {
                let set = dlsym(xlib, c"XSetErrorHandler".as_ptr());
                if !set.is_null() {
                    type Handler = unsafe extern "C" fn(*mut c_void, *mut XErrorEvent) -> c_int;
                    let set: unsafe extern "C" fn(Option<Handler>) -> Option<Handler> = std::mem::transmute::<*mut c_void, _>(set);
                    set(Some(x_error));
                }
            }
        }
    });
}
pub fn start() {}
/// The scale the plugin draws at: X11's sizes are pixels. None where the desktop says none.
pub fn scale() -> Option<f64> {
    let d = Display::get()?;
    dpi_scale(&d.property(d.root, RESOURCE_MANAGER))
}
/// Null where the display does not answer.
pub unsafe fn create(name: *const c_char, width: u32, height: u32, resizable: bool, calls: Calls) -> *mut Window {
    let Some(display) = Display::get() else { return std::ptr::null_mut() };
    let d = &*display;
    let size = (width.clamp(1, MOST), height.clamp(1, MOST));
    let values = [d.black, STRUCTURE_NOTIFY | SUBSTRUCTURE_NOTIFY | FOCUS_CHANGE];
    // SAFETY: a new window of the root's depth and visual (0), with the two values the mask names, in its bits' order.
    let id = unsafe {
        let id = (d.x.generate_id)(d.c);
        (d.x.create_window)(d.c, 0, id, d.root, 0, 0, size.0 as u16, size.1 as u16, 0, 1, 0, CW_BACK_PIXEL | CW_EVENT_MASK, values.as_ptr());
        id
    };
    let inner = Rc::new(Inner { id, calls, size: Cell::new(size), resizable: Cell::new(resizable), child: Cell::new(0) });
    d.set_property(id, d.atoms.protocols, ATOM, 32, &d.atoms.delete.to_ne_bytes());
    d.set_property(id, WM_CLASS, STRING, 8, b"oscairn-plugin\0Oscairn\0");
    d.hints(&inner);
    d.windows.borrow_mut().push(inner.clone());
    let w = Box::into_raw(Box::new(Window { display: display.clone(), inner }));
    // SAFETY: the window just made; the caller's title.
    unsafe { title(w, name) };
    d.atom("WM_PROTOCOLS"); // the server has made the window before the plugin's own connection names it
    if d.alive() {
        return w;
    }
    // SAFETY: made here, given to no one.
    unsafe { free(w) };
    std::ptr::null_mut()
}
/// The parent to give the plugin: the window's ID, in the place of clap_window's pointer (one union).
pub unsafe fn view(w: *mut Window) -> *mut c_void {
    // SAFETY: create's live window (and so below).
    unsafe { (&*w).inner.id as usize as *mut c_void }
}
pub unsafe fn title(w: *mut Window, title: *const c_char) {
    // SAFETY: as view; title NUL-terminated.
    let (w, text) = unsafe { (&*w, CStr::from_ptr(title)) };
    let d = &w.display;
    d.set_property(w.inner.id, d.atoms.net_name, d.atoms.utf8, 8, text.to_bytes());
    d.set_property(w.inner.id, WM_NAME, d.atoms.utf8, 8, text.to_bytes());
    d.flush();
}
/// The content's size, in pixels.
pub unsafe fn size(w: *mut Window, width: u32, height: u32) {
    // SAFETY: as view.
    let w = unsafe { &*w };
    w.display.resize(&w.inner, width, height);
}
pub unsafe fn resizable(w: *mut Window, resizable: bool) {
    // SAFETY: as view.
    let w = unsafe { &*w };
    w.inner.resizable.set(resizable);
    w.display.hints(&w.inner);
    w.display.flush();
}
pub unsafe fn show(w: *mut Window, show: bool) {
    // SAFETY: as view.
    let w = unsafe { &*w };
    let (d, id) = (&w.display, w.inner.id);
    // SAFETY: the window's own; the stack mode's value (Above), as the mask says.
    unsafe {
        if show {
            (d.x.map_window)(d.c, id);
            (d.x.configure_window)(d.c, id, 1 << 6, [0u32].as_ptr());
            // The window manager raises it too (EWMH; 1: an application asks).
            d.message(d.root, SUBSTRUCTURE_NOTIFY | SUBSTRUCTURE_REDIRECT, id, d.atoms.active, [1, 0, 0, 0, 0]);
        } else {
            (d.x.unmap_window)(d.c, id);
        }
    }
    d.flush();
}
pub unsafe fn free(w: *mut Window) {
    // SAFETY: create's window, freed once.
    let w = unsafe { Box::from_raw(w) };
    w.display.windows.borrow_mut().retain(|i| i.id != w.inner.id);
    // SAFETY: the window's own.
    unsafe { (w.display.x.destroy_window)(w.display.c, w.inner.id) };
    w.display.flush();
}

/// For a process with no event loop of its own (a plugin worker, the engine) once a plugin window is open: the window
/// events run on the main thread for up to `milliseconds`, ending early when `descriptor` (-1: none) can be read; 0 runs
/// those waiting. False at once where no window is open.
pub fn run_events(descriptor: c_int, milliseconds: c_int) -> bool {
    let Some(d) = Display::current() else { return false };
    let end = Instant::now() + Duration::from_millis(milliseconds.max(0) as u64);
    loop {
        d.events();
        if !d.alive() {
            // The X server is gone, and the windows with it. The caller waits by itself.
            for w in d.windows.borrow().iter() {
                // SAFETY: the window's own; its context is its host, alive while it is.
                unsafe { (w.calls.closing)(w.calls.context) };
            }
            return false;
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        // SAFETY: two pollfds; a negative descriptor is skipped.
        let mut fds = unsafe { [PollFd { fd: descriptor, events: POLLIN, revents: 0 }, PollFd { fd: (d.x.descriptor)(d.c), events: POLLIN, revents: 0 }] };
        // SAFETY: as above.
        unsafe { poll(fds.as_mut_ptr(), 2, left.as_millis() as c_int + 1) };
        if fds[0].revents != 0 {
            return true;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_desktops_scale_is_its_dpi() {
        assert_eq!(super::dpi_scale(b"Xcursor.size:\t24\nXft.dpi:\t192\n"), Some(2.0));
        for none in [&b""[..], b"Xft.dpi:\t0", b"Xft.dpi:\tNaN", b"Xft.dpi:\t1e9", b"Xft.dpi:", b"\xff\xfe"] {
            assert_eq!(super::dpi_scale(none), None);
        }
    }
}
