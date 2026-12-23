// SPDX-License-Identifier: AGPL-3.0-or-later
//! The host's own windows, each holding a plugin's embedded editor (CLAP gui, not floating): Cocoa on macOS, through the
//! Objective-C runtime's C calls; X11 elsewhere, through libX11 opened at the first window (no X: none, and only a plugin
//! that floats its own window shows one). A process may give its own windows instead (set_provider: a toolkit's, such as
//! clapjack's GTK windows). All on the main thread.

use std::ffi::{c_char, c_int, c_void};

/// The person closed the window (it has hidden itself; the host destroys the plugin's view later).
pub type Closing = unsafe extern "C" fn(context: *mut c_void);
/// The person resized its content to width × height: the host asks the plugin, which may change them.
pub type Resized = unsafe extern "C" fn(context: *mut c_void, width: *mut u32, height: *mut u32);

#[cfg(not(target_os = "macos"))]
mod platform {
    //! X11 through libX11, opened with dlopen at the first window: no build dependency, and no X (no libX11, no DISPLAY)
    //! means no host windows. The plugin draws into a child of the window (its own connection); this one connection
    //! only makes, names, sizes and closes the window, on the main thread.
    use super::*;
    use std::cell::{Cell, RefCell};

    type Display = c_void;
    type Xid = u64;
    #[repr(C)]
    struct SizeHints {
        flags: i64,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        min_width: i32,
        min_height: i32,
        max_width: i32,
        max_height: i32,
        width_inc: i32,
        height_inc: i32,
        aspects: [i32; 4],
        base_width: i32,
        base_height: i32,
        win_gravity: i32,
    }
    const P_MIN_SIZE: i64 = 1 << 4;
    const P_MAX_SIZE: i64 = 1 << 5;
    const STRUCTURE_NOTIFY: i64 = 1 << 17;
    const CONFIGURE_NOTIFY: i32 = 22;
    const CLIENT_MESSAGE: i32 = 33;
    /// XEvent: 24 longs; the fields read here at their LP64 offsets (Xlib.h)
    #[repr(C)]
    struct Event([i64; 24]);
    impl Event {
        fn kind(&self) -> i32 {
            self.0[0] as i32
        }
        fn i32_at(&self, offset: usize) -> i32 {
            let word = self.0[offset / 8];
            (if offset.is_multiple_of(8) { word } else { word >> 32 }) as i32
        }
    }

    struct X {
        display: *mut Display,
        delete: Xid,
        protocols: Xid,
        root: Xid,
        black: u64,
        create: unsafe extern "C" fn(*mut Display, Xid, i32, i32, u32, u32, u32, u64, u64) -> Xid,
        store_name: unsafe extern "C" fn(*mut Display, Xid, *const c_char) -> i32,
        set_protocols: unsafe extern "C" fn(*mut Display, Xid, *mut Xid, i32) -> i32,
        select_input: unsafe extern "C" fn(*mut Display, Xid, i64) -> i32,
        map: unsafe extern "C" fn(*mut Display, Xid) -> i32,
        unmap: unsafe extern "C" fn(*mut Display, Xid) -> i32,
        resize: unsafe extern "C" fn(*mut Display, Xid, u32, u32) -> i32,
        destroy: unsafe extern "C" fn(*mut Display, Xid) -> i32,
        flush: unsafe extern "C" fn(*mut Display) -> i32,
        pending: unsafe extern "C" fn(*mut Display) -> i32,
        next_event: unsafe extern "C" fn(*mut Display, *mut Event) -> i32,
        connection: unsafe extern "C" fn(*mut Display) -> i32,
        normal_hints: unsafe extern "C" fn(*mut Display, Xid, *mut SizeHints),
        query_tree: unsafe extern "C" fn(*mut Display, Xid, *mut Xid, *mut Xid, *mut *mut Xid, *mut u32) -> i32,
        reparent: unsafe extern "C" fn(*mut Display, Xid, Xid, i32, i32) -> i32,
        x_free: unsafe extern "C" fn(*mut c_void) -> i32,
    }
    extern "C" {
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
        fn poll(fds: *mut PollFd, n: u64, timeout: c_int) -> c_int;
    }
    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: i16,
        revents: i16,
    }
    const RTLD_NOW: c_int = 2;
    const POLLIN: i16 = 1;

    thread_local! {
        static XLIB: RefCell<Option<Option<X>>> = const { RefCell::new(None) };
        static WINDOWS: RefCell<Vec<*mut Window>> = const { RefCell::new(Vec::new()) };
    }
    /// The connection, made at the first call; None without X
    fn with_x<R>(f: impl FnOnce(&X) -> R) -> Option<R> {
        XLIB.with(|x| {
            let mut x = x.borrow_mut();
            x.get_or_insert_with(open).as_ref().map(f)
        })
    }
    /// XErrorEvent's head (Xlib.h, LP64)
    #[repr(C)]
    struct ErrorEvent {
        kind: i32,
        display: *mut Display,
        resource: Xid,
        serial: u64,
        error_code: u8,
        request_code: u8,
        minor_code: u8,
    }
    /// An X error said, not fatal: a plugin's editor may make a request on a window already gone (JUCE's, closing late);
    /// Xlib's default handler would end the process for it. Process-wide (Xlib has one handler), set at the connection,
    /// before any editor: a toolkit that sets its own and restores the one before gets this one back.
    unsafe extern "C" fn x_error(_: *mut Display, e: *mut ErrorEvent) -> c_int {
        // SAFETY: Xlib's event for the call.
        if let Some(e) = unsafe { e.as_ref() } {
            eprintln!("X error {} (request {}.{}, resource {:#x}), ignored", e.error_code, e.request_code, e.minor_code, e.resource);
        }
        0
    }
    fn open() -> Option<X> {
        std::env::var_os("DISPLAY")?;
        // SAFETY: libX11's own functions, by their Xlib.h signatures; the display used on this thread only.
        unsafe {
            let lib = dlopen(c"libX11.so.6".as_ptr(), RTLD_NOW);
            if lib.is_null() {
                return None;
            }
            macro_rules! sym {
                ($name:literal: $t:ty) => {{
                    let f = dlsym(lib, $name.as_ptr());
                    if f.is_null() {
                        return None;
                    }
                    std::mem::transmute::<*mut c_void, $t>(f)
                }};
            }
            let open_display: unsafe extern "C" fn(*const c_char) -> *mut Display = sym!(c"XOpenDisplay": unsafe extern "C" fn(*const c_char) -> *mut Display);
            let default_screen: unsafe extern "C" fn(*mut Display) -> i32 = sym!(c"XDefaultScreen": unsafe extern "C" fn(*mut Display) -> i32);
            let root_window: unsafe extern "C" fn(*mut Display, i32) -> Xid = sym!(c"XRootWindow": unsafe extern "C" fn(*mut Display, i32) -> Xid);
            let black_pixel: unsafe extern "C" fn(*mut Display, i32) -> u64 = sym!(c"XBlackPixel": unsafe extern "C" fn(*mut Display, i32) -> u64);
            let intern: unsafe extern "C" fn(*mut Display, *const c_char, i32) -> Xid = sym!(c"XInternAtom": unsafe extern "C" fn(*mut Display, *const c_char, i32) -> Xid);
            type Handler = unsafe extern "C" fn(*mut Display, *mut ErrorEvent) -> c_int;
            let set_error_handler: unsafe extern "C" fn(Option<Handler>) -> Option<Handler> =
                sym!(c"XSetErrorHandler": unsafe extern "C" fn(Option<Handler>) -> Option<Handler>);
            set_error_handler(Some(x_error));
            let display = open_display(std::ptr::null());
            if display.is_null() {
                return None;
            }
            let screen = default_screen(display);
            // The atoms a window manager (or a toolkit) makes, made here too: editors look some up only if they exist and
            // then use them (JUCE's XGetWindowProperty of WM_STATE gave BadAtom, ending the process, without a manager)
            for name in [
                c"WM_STATE",
                c"_NET_WM_STATE",
                c"_NET_WM_STATE_HIDDEN",
                c"_NET_WM_STATE_FOCUSED",
                c"_NET_WM_STATE_FULLSCREEN",
                c"_NET_WM_STATE_SKIP_TASKBAR",
                c"_NET_FRAME_EXTENTS",
                c"_NET_ACTIVE_WINDOW",
                c"_NET_SUPPORTED",
                c"_NET_WM_NAME",
                c"_NET_WM_PID",
                c"_NET_WM_PING",
                c"_NET_WM_ICON",
                c"_NET_WM_WINDOW_TYPE",
                c"_NET_WM_WINDOW_TYPE_NORMAL",
                c"_NET_WORKAREA",
                c"_MOTIF_WM_HINTS",
                c"_XEMBED",
                c"_XEMBED_INFO",
                c"UTF8_STRING",
            ] {
                intern(display, name.as_ptr(), 0);
            }
            Some(X {
                display,
                delete: intern(display, c"WM_DELETE_WINDOW".as_ptr(), 0),
                protocols: intern(display, c"WM_PROTOCOLS".as_ptr(), 0),
                root: root_window(display, screen),
                black: black_pixel(display, screen),
                create: sym!(c"XCreateSimpleWindow": unsafe extern "C" fn(*mut Display, Xid, i32, i32, u32, u32, u32, u64, u64) -> Xid),
                store_name: sym!(c"XStoreName": unsafe extern "C" fn(*mut Display, Xid, *const c_char) -> i32),
                set_protocols: sym!(c"XSetWMProtocols": unsafe extern "C" fn(*mut Display, Xid, *mut Xid, i32) -> i32),
                select_input: sym!(c"XSelectInput": unsafe extern "C" fn(*mut Display, Xid, i64) -> i32),
                map: sym!(c"XMapWindow": unsafe extern "C" fn(*mut Display, Xid) -> i32),
                unmap: sym!(c"XUnmapWindow": unsafe extern "C" fn(*mut Display, Xid) -> i32),
                resize: sym!(c"XResizeWindow": unsafe extern "C" fn(*mut Display, Xid, u32, u32) -> i32),
                destroy: sym!(c"XDestroyWindow": unsafe extern "C" fn(*mut Display, Xid) -> i32),
                flush: sym!(c"XFlush": unsafe extern "C" fn(*mut Display) -> i32),
                pending: sym!(c"XPending": unsafe extern "C" fn(*mut Display) -> i32),
                next_event: sym!(c"XNextEvent": unsafe extern "C" fn(*mut Display, *mut Event) -> i32),
                connection: sym!(c"XConnectionNumber": unsafe extern "C" fn(*mut Display) -> i32),
                normal_hints: sym!(c"XSetWMNormalHints": unsafe extern "C" fn(*mut Display, Xid, *mut SizeHints)),
                query_tree: sym!(c"XQueryTree": unsafe extern "C" fn(*mut Display, Xid, *mut Xid, *mut Xid, *mut *mut Xid, *mut u32) -> i32),
                reparent: sym!(c"XReparentWindow": unsafe extern "C" fn(*mut Display, Xid, Xid, i32, i32) -> i32),
                x_free: sym!(c"XFree": unsafe extern "C" fn(*mut c_void) -> i32),
            })
        }
    }

    pub struct Window {
        id: Xid,
        context: *mut c_void,
        closing: Closing,
        resized: Resized,
        size: Cell<(u32, u32)>,
        resizable: Cell<bool>,
    }
    fn hints(x: &X, w: &Window) {
        let (width, height) = w.size.get();
        // SAFETY: plain old data, all zeros valid.
        let mut h: SizeHints = unsafe { std::mem::zeroed() };
        if !w.resizable.get() {
            h.flags = P_MIN_SIZE | P_MAX_SIZE;
            (h.min_width, h.min_height, h.max_width, h.max_height) = (width as i32, height as i32, width as i32, height as i32);
        }
        // SAFETY: our window on our connection.
        unsafe { (x.normal_hints)(x.display, w.id, &mut h) };
    }

    /// X11 where libX11 opens a display, else none (a plugin floats its own window, if it can)
    pub fn api() -> *const c_char {
        if with_x(|_| ()).is_some() {
            c"x11".as_ptr()
        } else {
            std::ptr::null()
        }
    }
    pub fn start() {}
    pub unsafe fn create(title: *const c_char, width: u32, height: u32, resizable: bool, context: *mut c_void, closing: Closing, resized: Resized) -> *mut Window {
        with_x(|x| {
            // SAFETY: our connection; the title the caller's NUL-terminated string.
            let id = unsafe { (x.create)(x.display, x.root, 0, 0, width.max(1), height.max(1), 0, x.black, x.black) };
            let w = Box::into_raw(Box::new(Window { id, context, closing, resized, size: Cell::new((width, height)), resizable: Cell::new(resizable) }));
            // SAFETY: as above; the window just made.
            unsafe {
                (x.store_name)(x.display, id, title);
                let mut delete = x.delete;
                (x.set_protocols)(x.display, id, &mut delete, 1);
                (x.select_input)(x.display, id, STRUCTURE_NOTIFY);
                hints(x, &*w);
                (x.flush)(x.display);
            }
            WINDOWS.with(|ws| ws.borrow_mut().push(w));
            w
        })
        .unwrap_or(std::ptr::null_mut())
    }
    pub unsafe fn view(w: *mut Window) -> *mut c_void {
        // SAFETY: the caller's window, or null.
        unsafe { w.as_ref() }.map_or(std::ptr::null_mut(), |w| w.id as *mut c_void)
    }
    pub unsafe fn title(w: *mut Window, title: *const c_char) {
        // SAFETY: the caller's window and string.
        if let Some(w) = unsafe { w.as_ref() } {
            with_x(|x| {
                // SAFETY: our window on our connection, the caller's string.
                unsafe { (x.store_name)(x.display, w.id, title) }
            });
        }
    }
    pub unsafe fn size(w: *mut Window, width: u32, height: u32) {
        // SAFETY: the caller's window.
        if let Some(w) = unsafe { w.as_ref() } {
            w.size.set((width, height));
            with_x(|x| {
                hints(x, w);
                // SAFETY: our window on our connection.
                unsafe {
                    (x.resize)(x.display, w.id, width.max(1), height.max(1));
                    (x.flush)(x.display);
                }
            });
        }
    }
    pub unsafe fn resizable(w: *mut Window, resizable: bool) {
        // SAFETY: the caller's window.
        if let Some(w) = unsafe { w.as_ref() } {
            w.resizable.set(resizable);
            with_x(|x| hints(x, w));
        }
    }
    pub unsafe fn show(w: *mut Window, show: bool) {
        // SAFETY: the caller's window.
        if let Some(w) = unsafe { w.as_ref() } {
            // SAFETY: our window on our connection.
            with_x(|x| unsafe {
                if show {
                    (x.map)(x.display, w.id);
                } else {
                    (x.unmap)(x.display, w.id);
                }
                (x.flush)(x.display);
            });
        }
    }
    pub unsafe fn free(w: *mut Window) {
        if w.is_null() {
            return;
        }
        WINDOWS.with(|ws| ws.borrow_mut().retain(|&o| o != w));
        // SAFETY: made by create, freed once.
        let w = unsafe { Box::from_raw(w) };
        // SAFETY: our window on our connection, destroyed once; its children (the editor's window) the plugin's: moved to
        // the root first, as GDK moves a foreign child, since an editor may destroy its own window later (JUCE does, and
        // got BadWindow when it had gone with ours).
        with_x(|x| unsafe {
            let (mut root, mut parent, mut children, mut n) = (0, 0, std::ptr::null_mut(), 0u32);
            if (x.query_tree)(x.display, w.id, &mut root, &mut parent, &mut children, &mut n) != 0 && !children.is_null() {
                for i in 0..n as usize {
                    let child = *children.add(i);
                    (x.unmap)(x.display, child);
                    (x.reparent)(x.display, child, x.root, 0, 0);
                }
                (x.x_free)(children.cast());
            }
            (x.destroy)(x.display, w.id);
            (x.flush)(x.display);
        });
    }
    /// The windows' events for up to `milliseconds`, ending early when `descriptor` can be read: a close hides the window
    /// and tells its host, a resize asks it (the plugin may change the size). False at once when no window was made.
    pub fn run_events(descriptor: c_int, milliseconds: c_int) -> bool {
        if WINDOWS.with(|ws| ws.borrow().is_empty()) {
            return false;
        }
        with_x(|x| {
            // SAFETY: our connection, the caller's descriptor.
            let mut fds = [PollFd { fd: unsafe { (x.connection)(x.display) }, events: POLLIN, revents: 0 }, PollFd { fd: descriptor, events: POLLIN, revents: 0 }];
            let n = if descriptor >= 0 { 2 } else { 1 };
            // SAFETY: as above, and below: events of our connection, our windows.
            unsafe {
                if (x.pending)(x.display) == 0 {
                    poll(fds.as_mut_ptr(), n, milliseconds);
                }
                while (x.pending)(x.display) > 0 {
                    let mut e = Event([0; 24]);
                    (x.next_event)(x.display, &mut e);
                    let id = e.0[if e.kind() == CONFIGURE_NOTIFY { 5 } else { 4 }] as Xid;
                    let Some(w) = WINDOWS.with(|ws| ws.borrow().iter().copied().find(|&w| (*w).id == id)) else { continue };
                    let w = &*w;
                    if e.kind() == CLIENT_MESSAGE && e.0[5] as Xid == x.protocols && e.0[7] as Xid == x.delete {
                        (x.unmap)(x.display, w.id);
                        (w.closing)(w.context);
                    } else if e.kind() == CONFIGURE_NOTIFY {
                        let (mut width, mut height) = (e.i32_at(56) as u32, e.i32_at(60) as u32);
                        if (width, height) != w.size.get() && width > 0 && height > 0 {
                            (w.resized)(w.context, &mut width, &mut height);
                            if (width, height) != (e.i32_at(56) as u32, e.i32_at(60) as u32) {
                                (x.resize)(x.display, w.id, width.max(1), height.max(1));
                            }
                            w.size.set((width, height));
                        }
                    }
                }
                (x.flush)(x.display);
            }
            true
        })
        .unwrap_or(false)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::cell::Cell;
    use std::sync::OnceLock;

    type Id = *mut c_void;
    type Sel = *const c_void;
    // Objective-C's BOOL: C's bool on arm64, a signed char on x86_64.
    #[cfg(target_arch = "aarch64")]
    type Bool = bool;
    #[cfg(target_arch = "aarch64")]
    const NO: Bool = false;
    #[cfg(target_arch = "aarch64")]
    const YES: Bool = true;
    #[cfg(not(target_arch = "aarch64"))]
    type Bool = i8;
    #[cfg(not(target_arch = "aarch64"))]
    const NO: Bool = 0;
    #[cfg(not(target_arch = "aarch64"))]
    const YES: Bool = 1;
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Size {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        x: f64,
        y: f64,
        size: Size,
    }
    const TITLED: usize = 1;
    const CLOSABLE: usize = 1 << 1;
    const MINIATURIZABLE: usize = 1 << 2;
    const RESIZABLE: usize = 1 << 3;
    const BACKING_BUFFERED: usize = 2;
    const ACTIVATION_ACCESSORY: isize = 1;

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn objc_getProtocol(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
        #[cfg(not(target_arch = "aarch64"))]
        fn objc_msgSend_stret();
        fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
        fn objc_registerClassPair(class: Id);
        fn class_addMethod(class: Id, name: Sel, imp: *const c_void, types: *const c_char) -> Bool;
        fn class_addProtocol(class: Id, protocol: Id) -> Bool;
        fn class_addIvar(class: Id, name: *const c_char, size: usize, alignment: u8, types: *const c_char) -> Bool;
        fn class_getInstanceVariable(class: Id, name: *const c_char) -> *const c_void;
        fn ivar_getOffset(ivar: *const c_void) -> isize;
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
    }
    #[link(name = "AppKit", kind = "framework")]
    extern "C" {
        static NSApp: Id;
    }
    #[link(name = "Foundation", kind = "framework")]
    extern "C" {
        static NSDefaultRunLoopMode: Id;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopCommonModes: *const c_void;
        fn CFFileDescriptorCreate(
            allocator: *const c_void,
            fd: c_int,
            close_on_invalidate: bool,
            callback: extern "C" fn(*mut c_void, usize, *mut c_void),
            context: *const c_void,
        ) -> *mut c_void;
        fn CFFileDescriptorCreateRunLoopSource(allocator: *const c_void, descriptor: *mut c_void, order: isize) -> *mut c_void;
        fn CFFileDescriptorEnableCallBacks(descriptor: *mut c_void, types: usize);
        fn CFFileDescriptorInvalidate(descriptor: *mut c_void);
        fn CFRunLoopGetMain() -> *mut c_void;
        fn CFRunLoopAddSource(run_loop: *mut c_void, source: *mut c_void, mode: *const c_void);
        fn CFRelease(object: *const c_void);
    }
    const READ_CALLBACK: usize = 1; // kCFFileDescriptorReadCallBack
    const EVENT_APPLICATION_DEFINED: usize = 15;

    /// objc_msgSend as the function type F, which must be the method's C signature with the receiver and selector first.
    macro_rules! send {
        ($receiver:expr, $selector:literal $(, $arg:expr)* ; $ret:ty $(, $t:ty)*) => {{
            let f: unsafe extern "C" fn(Id, Sel $(, $t)*) -> $ret = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            f($receiver, sel(concat!($selector, "\0")) $(, $arg)*)
        }};
    }
    fn sel(name: &str) -> Sel {
        // SAFETY: a NUL-terminated name (send! appends it).
        unsafe { sel_registerName(name.as_ptr().cast()) }
    }
    fn class(name: &str) -> Id {
        // SAFETY: as sel.
        unsafe { objc_getClass(name.as_ptr().cast()) }
    }
    fn app() -> Id {
        // SAFETY: AppKit's global, read on the main thread that sets it.
        unsafe { std::ptr::read_volatile(&raw const NSApp) }
    }

    /// What the window's delegate calls back, kept at a fixed address (the delegate's owner ivar points here).
    struct Owner {
        context: *mut c_void,
        closing: Closing,
        resized: Resized,
        resizing: Cell<bool>,
    }
    // owner is boxed: the delegate's ivar points into it while the Window moves.
    pub struct Window {
        window: Id,
        delegate: Id,
        owner: Box<Owner>,
    }

    /// The delegate's class (once per process) and the offset of its owner ivar.
    fn delegate_class() -> (Id, isize) {
        static CLASS: OnceLock<(usize, isize)> = OnceLock::new();
        let &(class_ptr, offset) = CLASS.get_or_init(|| {
            // SAFETY: the runtime's calls on a class made and registered here; the methods' signatures are the ones the
            // type strings give, which NSWindow calls them with.
            unsafe {
                let c = objc_allocateClassPair(class("NSObject\0"), c"OscairnClapWindowDelegate".as_ptr(), 0);
                class_addIvar(c, c"owner".as_ptr(), size_of::<*mut Owner>(), 3, c"^v".as_ptr());
                let types = if cfg!(target_arch = "aarch64") { c"B@:@" } else { c"c@:@" };
                class_addMethod(c, sel("windowShouldClose:\0"), should_close as *const c_void, types.as_ptr());
                class_addMethod(c, sel("windowDidResize:\0"), did_resize as *const c_void, c"v@:@".as_ptr());
                let protocol = objc_getProtocol(c"NSWindowDelegate".as_ptr());
                if !protocol.is_null() {
                    class_addProtocol(c, protocol);
                }
                objc_registerClassPair(c);
                (c as usize, ivar_getOffset(class_getInstanceVariable(c, c"owner".as_ptr())))
            }
        });
        (class_ptr as Id, offset)
    }
    /// The owner a delegate was given.
    unsafe fn owner<'a>(delegate: Id) -> Option<&'a Owner> {
        let (_, offset) = delegate_class();
        // SAFETY: a delegate of this class, whose owner ivar is at offset; null or a live Window's Owner.
        unsafe { (*(delegate.cast::<u8>().offset(offset).cast::<*const Owner>())).as_ref() }
    }
    extern "C" fn should_close(delegate: Id, _: Sel, sender: Id) -> Bool {
        // SAFETY: AppKit's call on our delegate, on the main thread; sender is its window.
        unsafe {
            send!(sender, "orderOut:", std::ptr::null_mut::<c_void>(); (), Id);
            if let Some(o) = owner(delegate) {
                (o.closing)(o.context);
            }
        }
        NO // the host destroys the plugin's view, then the window
    }
    extern "C" fn did_resize(delegate: Id, _: Sel, notification: Id) {
        // SAFETY: as should_close; the notification's object is the window.
        unsafe {
            let Some(o) = owner(delegate) else { return };
            if o.resizing.get() {
                return;
            }
            let window = send!(notification, "object"; Id);
            let frame = send!(window, "frame"; Rect);
            #[cfg(target_arch = "aarch64")]
            let content = send!(window, "contentRectForFrameRect:", frame; Rect, Rect);
            #[cfg(not(target_arch = "aarch64"))]
            let content = {
                let f: unsafe extern "C" fn(*mut Rect, Id, Sel, Rect) = std::mem::transmute(objc_msgSend_stret as unsafe extern "C" fn());
                let mut r = frame;
                f(&mut r, window, sel("contentRectForFrameRect:\0"), frame);
                r
            };
            let (mut width, mut height) = (content.size.width.max(1.0) as u32, content.size.height.max(1.0) as u32);
            let asked = (width, height);
            (o.resized)(o.context, &mut width, &mut height);
            if (width, height) != asked {
                o.resizing.set(true);
                send!(window, "setContentSize:", Size { width: width.into(), height: height.into() }; (), Size);
                o.resizing.set(false);
            }
        }
    }

    pub fn api() -> *const c_char {
        c"cocoa".as_ptr()
    }
    /// The process's application object, made if it has none (a plugin worker), without a Dock icon.
    pub fn start() {
        if !app().is_null() {
            return;
        }
        // SAFETY: AppKit's calls on the main thread.
        unsafe {
            send!(class("NSApplication\0"), "sharedApplication"; Id);
            send!(app(), "setActivationPolicy:", ACTIVATION_ACCESSORY; Bool, isize);
            send!(app(), "finishLaunching"; ());
        }
    }
    pub unsafe fn create(
        title: *const c_char,
        width: u32,
        height: u32,
        resizable: bool,
        context: *mut c_void,
        closing: Closing,
        resized: Resized,
    ) -> *mut Window {
        start();
        let (delegate_class, offset) = delegate_class();
        let owner = Box::new(Owner { context, closing, resized, resizing: Cell::new(false) });
        // SAFETY: AppKit's calls on the main thread: a window and a delegate, each held once (released in free).
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let mut style = TITLED | CLOSABLE | MINIATURIZABLE;
            if resizable {
                style |= RESIZABLE;
            }
            let frame = Rect { x: 0.0, y: 0.0, size: Size { width: width.max(1).into(), height: height.max(1).into() } };
            let window = send!(class("NSWindow\0"), "alloc"; Id);
            let window = send!(window, "initWithContentRect:styleMask:backing:defer:", frame, style, BACKING_BUFFERED, NO;
                Id, Rect, usize, usize, Bool);
            send!(window, "setReleasedWhenClosed:", NO; (), Bool);
            let delegate = send!(send!(delegate_class, "alloc"; Id), "init"; Id);
            *delegate.cast::<u8>().offset(offset).cast::<*const Owner>() = &*owner;
            send!(window, "setDelegate:", delegate; (), Id);
            let w = Box::into_raw(Box::new(Window { window, delegate, owner }));
            self::title(w, title);
            send!(window, "center"; ());
            objc_autoreleasePoolPop(pool);
            w
        }
    }
    /// The parent to give the plugin: the window's content view.
    pub unsafe fn view(w: *mut Window) -> *mut c_void {
        // SAFETY: create's live window.
        unsafe { send!((*w).window, "contentView"; Id) }
    }
    pub unsafe fn title(w: *mut Window, title: *const c_char) {
        // SAFETY: create's live window; title NUL-terminated (an invalid UTF-8 one gives nil, shown as none).
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let mut text = send!(class("NSString\0"), "stringWithUTF8String:", title; Id, *const c_char);
            if text.is_null() {
                text = send!(class("NSString\0"), "string"; Id);
            }
            send!((*w).window, "setTitle:", text; (), Id);
            objc_autoreleasePoolPop(pool);
        }
    }
    /// The content's size, in points.
    pub unsafe fn size(w: *mut Window, width: u32, height: u32) {
        // SAFETY: create's live window.
        unsafe {
            let w = &*w;
            w.owner.resizing.set(true);
            send!(w.window, "setContentSize:", Size { width: width.max(1).into(), height: height.max(1).into() }; (), Size);
            w.owner.resizing.set(false);
        }
    }
    pub unsafe fn resizable(w: *mut Window, resizable: bool) {
        // SAFETY: create's live window.
        unsafe {
            let mask = send!((*w).window, "styleMask"; usize);
            let mask = if resizable { mask | RESIZABLE } else { mask & !RESIZABLE };
            send!((*w).window, "setStyleMask:", mask; (), usize);
        }
    }
    pub unsafe fn show(w: *mut Window, show: bool) {
        // SAFETY: create's live window.
        unsafe {
            if show {
                send!(app(), "activateIgnoringOtherApps:", YES; (), Bool);
                send!((*w).window, "makeKeyAndOrderFront:", std::ptr::null_mut::<c_void>(); (), Id);
            } else {
                send!((*w).window, "orderOut:", std::ptr::null_mut::<c_void>(); (), Id);
            }
        }
    }
    pub unsafe fn free(w: *mut Window) {
        // SAFETY: create's window, freed once: the delegate let go of before it is released.
        unsafe {
            let w = Box::from_raw(w);
            let nil = std::ptr::null_mut::<c_void>();
            send!(w.window, "setDelegate:", nil; (), Id);
            send!(w.window, "orderOut:", nil; (), Id);
            send!(w.window, "close"; ());
            send!(w.window, "release"; ());
            send!(w.delegate, "release"; ());
        }
    }

    // run_events' watch of its descriptor, on the main thread only.
    thread_local!(static WATCHED: Cell<(*mut c_void, c_int)> = const { Cell::new((std::ptr::null_mut(), -1)) });
    thread_local!(static READABLE: Cell<bool> = const { Cell::new(false) });
    extern "C" fn wake_on_read(_: *mut c_void, _: usize, _: *mut c_void) {
        READABLE.with(|r| r.set(true));
        // SAFETY: AppKit's calls on the main thread, whose run loop calls this: an event that ends run_events' wait.
        unsafe {
            let point = Size { width: 0.0, height: 0.0 };
            let nil = std::ptr::null_mut::<c_void>();
            let event = send!(class("NSEvent\0"), "otherEventWithType:location:modifierFlags:timestamp:windowNumber:context:subtype:data1:data2:",
                EVENT_APPLICATION_DEFINED, point, 0usize, 0.0f64, 0isize, nil, 0i16, 0isize, 0isize;
                Id, usize, Size, usize, f64, isize, Id, i16, isize, isize);
            send!(app(), "postEvent:atStart:", event, NO; (), Id, Bool);
        }
    }
    /// For a process with no event loop of its own (a plugin worker) once a plugin window is open: the window events run
    /// on the main thread for up to `milliseconds`, ending early when `descriptor` can be read. False at once where no
    /// window was ever made.
    pub fn run_events(descriptor: c_int, milliseconds: c_int) -> bool {
        if app().is_null() {
            return false;
        }
        // SAFETY: CoreFoundation's and AppKit's calls on the main thread; the descriptor's watch is made once per descriptor
        // and released when another replaces it.
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let (mut watched, fd) = WATCHED.with(Cell::get);
            if descriptor >= 0 && descriptor != fd {
                if !watched.is_null() {
                    CFFileDescriptorInvalidate(watched);
                    CFRelease(watched);
                }
                watched = CFFileDescriptorCreate(std::ptr::null(), descriptor, false, wake_on_read, std::ptr::null());
                let source = CFFileDescriptorCreateRunLoopSource(std::ptr::null(), watched, 0);
                CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopCommonModes);
                CFRelease(source);
                WATCHED.with(|w| w.set((watched, descriptor)));
            }
            READABLE.with(|r| r.set(false));
            if !watched.is_null() {
                CFFileDescriptorEnableCallBacks(watched, READ_CALLBACK);
            }
            let until = send!(class("NSDate\0"), "dateWithTimeIntervalSinceNow:", f64::from(milliseconds) / 1000.0; Id, f64);
            while !READABLE.with(Cell::get) && send!(until, "timeIntervalSinceNow"; f64) > 0.0 {
                let event = send!(app(), "nextEventMatchingMask:untilDate:inMode:dequeue:", u64::MAX, until, NSDefaultRunLoopMode, YES;
                    Id, u64, Id, Id, Bool);
                if event.is_null() {
                    break;
                }
                if send!(event, "type"; usize) != EVENT_APPLICATION_DEFINED {
                    send!(app(), "sendEvent:", event; (), Id);
                }
            }
            objc_autoreleasePoolPop(pool);
        }
        true
    }
}

pub use platform::Window;

/// A process's own windows in place of the platform's (set_provider, before the first plugin window): a C table, so a
/// host written in C can give its toolkit's. `api` is the CLAP window API its views are (CLAP_WINDOW_API_X11's "x11");
/// the functions are the platform's below, a window an opaque pointer of the provider's.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Provider {
    pub api: *const c_char,
    pub create: unsafe extern "C" fn(*const c_char, u32, u32, bool, *mut c_void, Closing, Resized) -> *mut c_void,
    pub view: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pub title: unsafe extern "C" fn(*mut c_void, *const c_char),
    pub size: unsafe extern "C" fn(*mut c_void, u32, u32),
    pub resizable: unsafe extern "C" fn(*mut c_void, bool),
    pub show: unsafe extern "C" fn(*mut c_void, bool),
    pub free: unsafe extern "C" fn(*mut c_void),
    pub run_events: unsafe extern "C" fn(c_int, c_int) -> bool,
}
// SAFETY: the provider's functions are called on the main thread only; the table itself is plain data.
unsafe impl Send for Provider {}
// SAFETY: as Send.
unsafe impl Sync for Provider {}
static PROVIDER: std::sync::OnceLock<Provider> = std::sync::OnceLock::new();
/// The process's windows from `provider` from now on, once; false when one was set already.
pub fn set_provider(provider: Provider) -> bool {
    PROVIDER.set(provider).is_ok()
}

pub fn api() -> *const c_char {
    PROVIDER.get().map_or_else(platform::api, |p| p.api)
}
pub fn start() {
    if PROVIDER.get().is_none() {
        platform::start()
    }
}
/// # Safety
/// The platform's (and so the provider's) calls: the main thread, a NUL-terminated title, callbacks valid while the
/// window is.
pub unsafe fn create(title: *const c_char, width: u32, height: u32, resizable: bool, context: *mut c_void, closing: Closing, resized: Resized) -> *mut Window {
    match PROVIDER.get() {
        // SAFETY: the caller's.
        Some(p) => unsafe { (p.create)(title, width, height, resizable, context, closing, resized) }.cast(),
        // SAFETY: the caller's.
        None => unsafe { platform::create(title, width, height, resizable, context, closing, resized) },
    }
}
macro_rules! dispatch {
    ($(#[$doc:meta])* $name:ident($($arg:ident: $t:ty),*) $(-> $ret:ty)?) => {
        $(#[$doc])*
        /// # Safety
        /// A window create made, not yet freed; the main thread.
        pub unsafe fn $name(w: *mut Window $(, $arg: $t)*) $(-> $ret)? {
            match PROVIDER.get() {
                // SAFETY: the caller's.
                Some(p) => unsafe { (p.$name)(w.cast() $(, $arg)*) },
                // SAFETY: the caller's.
                None => unsafe { platform::$name(w $(, $arg)*) },
            }
        }
    };
}
dispatch!(view() -> *mut c_void);
dispatch!(title(title: *const c_char));
dispatch!(size(width: u32, height: u32));
dispatch!(resizable(resizable: bool));
dispatch!(show(show: bool));
dispatch!(free());
/// For a process with no event loop of its own once a plugin window is open: the window events for up to `milliseconds`,
/// ending early when `descriptor` can be read. False at once where no window was made.
pub fn run_events(descriptor: c_int, milliseconds: c_int) -> bool {
    match PROVIDER.get() {
        // SAFETY: the provider's own, on the main thread as its caller is.
        Some(p) => unsafe { (p.run_events)(descriptor, milliseconds) },
        None => platform::run_events(descriptor, milliseconds),
    }
}
