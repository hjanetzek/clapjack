// SPDX-License-Identifier: AGPL-3.0-or-later
//! The host's own windows, each holding a plugin's embedded editor (CLAP gui, not floating): Cocoa on macOS, through the
//! Objective-C runtime's C calls; Win32 on Windows; X11 on Linux, through libxcb (window/x11.rs); none elsewhere, where
//! only a plugin that floats its own window shows one. All on the main thread.

use std::ffi::{c_char, c_int, c_void};

/// The person closed the window (it has hidden itself; the host destroys the plugin's view later).
pub type Closing = unsafe extern "C" fn(context: *mut c_void);
/// The person resized its content to width × height: the host asks the plugin, which may change them.
pub type Resized = unsafe extern "C" fn(context: *mut c_void, width: *mut u32, height: *mut u32);
/// The window moved to a monitor of another scale (2: 200%): the host tells the plugin and gives the size it then wants.
#[cfg(windows)]
pub type Scaled = unsafe extern "C" fn(context: *mut c_void, scale: f64, width: *mut u32, height: *mut u32);
/// What a window calls back, each with `context`.
#[cfg_attr(not(any(windows, target_os = "macos", target_os = "linux")), allow(dead_code))] // no windows there
pub struct Calls {
    pub context: *mut c_void,
    pub closing: Closing,
    pub resized: Resized,
    #[cfg(windows)]
    pub scaled: Scaled,
}

#[cfg(target_os = "linux")]
#[path = "window/x11.rs"]
mod platform;

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod platform {
    use super::*;
    pub struct Window;
    pub fn api() -> *const c_char {
        std::ptr::null()
    }
    pub fn start() {}
    pub fn scale() -> Option<f64> {
        None
    }
    pub unsafe fn create(_: *const c_char, _: u32, _: u32, _: bool, _: Calls) -> *mut Window {
        std::ptr::null_mut()
    }
    pub unsafe fn view(_: *mut Window) -> *mut c_void {
        std::ptr::null_mut()
    }
    pub unsafe fn title(_: *mut Window, _: *const c_char) {}
    pub unsafe fn size(_: *mut Window, _: u32, _: u32) {}
    pub unsafe fn resizable(_: *mut Window, _: bool) {}
    pub unsafe fn show(_: *mut Window, _: bool) {}
    pub unsafe fn free(_: *mut Window) {}
    pub fn run_events(_: c_int, _: c_int) -> bool {
        false
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::cell::Cell;
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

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
        calls: Calls,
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
                (o.calls.closing)(o.calls.context);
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
            (o.calls.resized)(o.calls.context, &mut width, &mut height);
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
    /// None: Cocoa's sizes are in points, whatever the display's scale.
    pub fn scale() -> Option<f64> {
        None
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
    pub unsafe fn create(title: *const c_char, width: u32, height: u32, resizable: bool, calls: Calls) -> *mut Window {
        start();
        let (delegate_class, offset) = delegate_class();
        let owner = Box::new(Owner { calls, resizing: Cell::new(false) });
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
    /// For a process with no event loop of its own (a plugin worker, the engine) once a plugin window is open: the window
    /// events run on the main thread for up to `milliseconds`, ending early when `descriptor` (-1: none) can be read; 0 runs
    /// those waiting. False at once where no window was ever made.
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
            // At least one look for an event, and with 0 all those waiting, but for 10 ms at most: the caller has other work.
            let end = Instant::now() + Duration::from_millis(if milliseconds > 0 { milliseconds as u64 } else { 10 });
            loop {
                let event = send!(app(), "nextEventMatchingMask:untilDate:inMode:dequeue:", u64::MAX, until, NSDefaultRunLoopMode, YES;
                    Id, u64, Id, Id, Bool);
                if event.is_null() {
                    break;
                }
                if send!(event, "type"; usize) != EVENT_APPLICATION_DEFINED {
                    send!(app(), "sendEvent:", event; (), Id);
                }
                if READABLE.with(Cell::get) || Instant::now() >= end {
                    break;
                }
            }
            objc_autoreleasePoolPop(pool);
        }
        true
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::cell::Cell;
    use std::ffi::CStr;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::sync::Once;
    use std::time::{Duration, Instant};

    type Hwnd = *mut c_void;
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[repr(C)]
    struct Msg {
        window: Hwnd,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        point: [i32; 2],
    }
    #[repr(C)]
    struct Class {
        size: u32,
        style: u32,
        procedure: unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize,
        class_extra: i32,
        window_extra: i32,
        instance: *mut c_void,
        icon: *mut c_void,
        cursor: *mut c_void,
        background: *mut c_void,
        menu: *const u16,
        name: *const u16,
        small_icon: *mut c_void,
    }
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    }
    // A staticlib carries no #[link]: its consumers name user32 too (core/CMakeLists.txt).
    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassExW(class: *const Class) -> u16;
        fn CreateWindowExW(
            extended: u32,
            class: *const u16,
            title: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: Hwnd,
            menu: *mut c_void,
            instance: *mut c_void,
            parameter: *mut c_void,
        ) -> Hwnd;
        fn DefWindowProcW(window: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize;
        fn DestroyWindow(window: Hwnd) -> i32;
        fn SetWindowLongPtrW(window: Hwnd, index: i32, value: isize) -> isize;
        fn GetWindowLongPtrW(window: Hwnd, index: i32) -> isize;
        fn SetWindowTextW(window: Hwnd, text: *const u16) -> i32;
        fn SetWindowPos(window: Hwnd, after: Hwnd, x: i32, y: i32, width: i32, height: i32, flags: u32) -> i32;
        fn GetClientRect(window: Hwnd, rect: *mut Rect) -> i32;
        fn AdjustWindowRectExForDpi(rect: *mut Rect, style: u32, menu: i32, extended: u32, dpi: u32) -> i32;
        fn GetDpiForWindow(window: Hwnd) -> u32;
        fn GetDpiForSystem() -> u32;
        fn SetThreadDpiAwarenessContext(context: isize) -> isize;
        fn ShowWindow(window: Hwnd, command: i32) -> i32;
        fn SetForegroundWindow(window: Hwnd) -> i32;
        fn LoadCursorW(instance: *mut c_void, name: usize) -> *mut c_void;
        fn PeekMessageW(message: *mut Msg, window: Hwnd, first: u32, last: u32, remove: u32) -> i32;
        fn TranslateMessage(message: *const Msg) -> i32;
        fn DispatchMessageW(message: *const Msg) -> isize;
        fn MsgWaitForMultipleObjectsEx(count: u32, handles: *const *mut c_void, milliseconds: u32, wake: u32, flags: u32) -> u32;
    }
    const WM_SIZE: u32 = 0x0005;
    const WM_CLOSE: u32 = 0x0010;
    const WM_DPICHANGED: u32 = 0x02E0;
    const SIZE_MINIMIZED: usize = 1;
    const GWLP_USERDATA: i32 = -21;
    const GWL_STYLE: i32 = -16;
    /// WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN
    const FIXED: u32 = 0x00C0_0000 | 0x0008_0000 | 0x0002_0000 | 0x0200_0000;
    /// WS_THICKFRAME | WS_MAXIMIZEBOX
    const RESIZABLE: u32 = 0x0004_0000 | 0x0001_0000;
    /// SWP_NOZORDER | SWP_NOACTIVATE
    const IN_PLACE: u32 = 0x0004 | 0x0010;
    const NO_MOVE: u32 = 0x0002;
    const FRAME_CHANGED: u32 = 0x0020;

    /// What the window calls back, kept at a fixed address (the window's user data points here).
    struct Owner {
        calls: Calls,
        resizing: Cell<bool>,
    }
    pub struct Window {
        window: Hwnd,
        owner: Box<Owner>,
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }
    /// The content's size, in pixels.
    fn content(window: Hwnd) -> (u32, u32) {
        let mut r = Rect { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: our window, our rectangle.
        unsafe { GetClientRect(window, &mut r) };
        (r.right.max(1) as u32, r.bottom.max(1) as u32)
    }
    /// The whole window's size for a content of width x height (a plugin's numbers: held to what a window can be).
    fn outer(style: u32, dpi: u32, width: u32, height: u32) -> (i32, i32) {
        let mut r = Rect { left: 0, top: 0, right: width.clamp(1, 16384) as i32, bottom: height.clamp(1, 16384) as i32 };
        // SAFETY: our rectangle.
        unsafe { AdjustWindowRectExForDpi(&mut r, style, 0, 0, dpi) };
        (r.right - r.left, r.bottom - r.top)
    }
    fn style(window: Hwnd) -> u32 {
        // SAFETY: our window.
        unsafe { GetWindowLongPtrW(window, GWL_STYLE) as u32 }
    }
    /// The content made width x height where the window is.
    fn fit(window: Hwnd, width: u32, height: u32, flags: u32) {
        // SAFETY: our window.
        unsafe {
            let (w, h) = outer(style(window), GetDpiForWindow(window), width, height);
            SetWindowPos(window, std::ptr::null_mut(), 0, 0, w, h, IN_PLACE | NO_MOVE | flags);
        }
    }

    unsafe extern "system" fn procedure(window: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize {
        // SAFETY: Windows' call on our window, on its thread; its user data is null or a live Window's Owner.
        unsafe {
            let Some(o) = (GetWindowLongPtrW(window, GWLP_USERDATA) as *const Owner).as_ref() else {
                return DefWindowProcW(window, message, wparam, lparam);
            };
            match message {
                WM_CLOSE => {
                    ShowWindow(window, 0);
                    (o.calls.closing)(o.calls.context);
                    0 // the host destroys the plugin's view, then the window
                }
                WM_SIZE => {
                    if !o.resizing.get() && wparam != SIZE_MINIMIZED {
                        let asked = content(window);
                        let (mut width, mut height) = asked;
                        (o.calls.resized)(o.calls.context, &mut width, &mut height);
                        if (width, height) != asked {
                            o.resizing.set(true);
                            fit(window, width, height, 0);
                            o.resizing.set(false);
                        }
                    }
                    0
                }
                WM_DPICHANGED => {
                    let (mut width, mut height) = content(window);
                    (o.calls.scaled)(o.calls.context, (wparam & 0xFFFF) as f64 / 96.0, &mut width, &mut height);
                    // At the place Windows suggests for the new monitor, which keeps the window under the pointer.
                    let at = &*(lparam as *const Rect);
                    let (w, h) = outer(style(window), GetDpiForWindow(window), width, height);
                    SetWindowPos(window, std::ptr::null_mut(), at.left, at.top, w, h, IN_PLACE);
                    0
                }
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }

    pub fn api() -> *const c_char {
        c"win32".as_ptr()
    }
    /// Whether a plugin window was ever asked for here.
    static STARTED: AtomicBool = AtomicBool::new(false);
    /// This thread's windows, the plugin's within ours among them, drawn in real pixels at each monitor's scale.
    pub fn start() {
        STARTED.store(true, Relaxed);
        // SAFETY: a plain call: DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2.
        unsafe { SetThreadDpiAwarenessContext(-4) };
    }
    /// The scale a new window opens at (the primary monitor's); WM_DPICHANGED tells of another.
    pub fn scale() -> Option<f64> {
        // SAFETY: a plain call.
        Some(f64::from(unsafe { GetDpiForSystem() }.max(1)) / 96.0)
    }
    /// Null when Windows makes no window.
    pub unsafe fn create(title: *const c_char, width: u32, height: u32, resizable: bool, calls: Calls) -> *mut Window {
        start();
        let class = wide("OscairnClapWindow");
        static CLASS: Once = Once::new();
        // SAFETY: plain calls with our own structures; the class's name outlives the calls that read it.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            CLASS.call_once(|| {
                RegisterClassExW(&Class {
                    size: size_of::<Class>() as u32,
                    style: 0,
                    procedure,
                    class_extra: 0,
                    window_extra: 0,
                    instance,
                    icon: std::ptr::null_mut(),
                    cursor: LoadCursorW(std::ptr::null_mut(), 32512), // IDC_ARROW
                    background: 6 as *mut c_void,                     // COLOR_WINDOW + 1
                    menu: std::ptr::null(),
                    name: class.as_ptr(),
                    small_icon: std::ptr::null_mut(),
                });
            });
            let style = if resizable { FIXED | RESIZABLE } else { FIXED };
            let (w, h) = outer(style, GetDpiForSystem(), width, height);
            let nil = std::ptr::null_mut();
            let default = i32::MIN; // CW_USEDEFAULT
            let window = CreateWindowExW(0, class.as_ptr(), std::ptr::null(), style, default, default, w, h, nil, nil, instance, nil);
            if window.is_null() {
                return std::ptr::null_mut();
            }
            let owner = Box::new(Owner { calls, resizing: Cell::new(false) });
            SetWindowLongPtrW(window, GWLP_USERDATA, std::ptr::from_ref(&*owner) as isize);
            let w = Box::into_raw(Box::new(Window { window, owner }));
            self::title(w, title);
            w
        }
    }
    /// The parent to give the plugin: the window itself, whose client area is the content.
    pub unsafe fn view(w: *mut Window) -> *mut c_void {
        // SAFETY: create's live window.
        unsafe { (*w).window }
    }
    pub unsafe fn title(w: *mut Window, title: *const c_char) {
        // SAFETY: create's live window; title NUL-terminated.
        unsafe { SetWindowTextW((*w).window, wide(&CStr::from_ptr(title).to_string_lossy()).as_ptr()) };
    }
    /// The content's size, in pixels.
    pub unsafe fn size(w: *mut Window, width: u32, height: u32) {
        // SAFETY: create's live window.
        let w = unsafe { &*w };
        w.owner.resizing.set(true);
        fit(w.window, width, height, 0);
        w.owner.resizing.set(false);
    }
    pub unsafe fn resizable(w: *mut Window, resizable: bool) {
        // SAFETY: create's live window; its frame changes, its content's size does not.
        unsafe {
            let w = &*w;
            let (width, height) = content(w.window);
            let style = if resizable { style(w.window) | RESIZABLE } else { style(w.window) & !RESIZABLE };
            w.owner.resizing.set(true);
            SetWindowLongPtrW(w.window, GWL_STYLE, style as isize);
            fit(w.window, width, height, FRAME_CHANGED);
            w.owner.resizing.set(false);
        }
    }
    pub unsafe fn show(w: *mut Window, show: bool) {
        // SAFETY: create's live window. SW_SHOW, SW_HIDE.
        unsafe {
            ShowWindow((*w).window, if show { 5 } else { 0 });
            if show {
                SetForegroundWindow((*w).window);
            }
        }
    }
    pub unsafe fn free(w: *mut Window) {
        // SAFETY: create's window, freed once: the owner let go of before the window ends.
        unsafe {
            let w = Box::from_raw(w);
            SetWindowLongPtrW(w.window, GWLP_USERDATA, 0);
            DestroyWindow(w.window);
        }
    }
    /// For a process with no event loop of its own (a plugin worker, the engine) once a plugin window is open: this thread's
    /// window messages handled, waiting up to `milliseconds` for the first; 0 handles those waiting. False at once where no
    /// window was ever made. shortcut: the socket does not end the wait, so with a
    /// window open a request waits up to `milliseconds`, and all of a drag of the window (Windows runs its own loop until
    /// the button is released); a window thread of its own when that shows.
    pub fn run_events(_: c_int, milliseconds: c_int) -> bool {
        if !STARTED.load(Relaxed) {
            return false;
        }
        // SAFETY: plain calls with our own message. QS_ALLINPUT, MWMO_INPUTAVAILABLE, PM_REMOVE.
        unsafe {
            MsgWaitForMultipleObjectsEx(0, std::ptr::null(), milliseconds.max(0) as u32, 0x04FF, 0x0004);
            let until = Instant::now() + Duration::from_millis(if milliseconds > 0 { milliseconds as u64 } else { 10 }); // a flood of messages ends here
            let mut m: Msg = std::mem::zeroed();
            while PeekMessageW(&mut m, std::ptr::null_mut(), 0, 0, 1) != 0 {
                TranslateMessage(&m);
                DispatchMessageW(&m);
                if Instant::now() >= until {
                    break;
                }
            }
        }
        true
    }
}

pub use platform::Window;

/// A process's own windows in place of the platform's (set_provider, before the first plugin window): a C table, so a
/// host written in C can give its toolkit's (clapjack's GTK windows). `api` is the CLAP window API its views are
/// ("x11"); the functions are the platform's below, a window an opaque pointer of the provider's.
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
/// Before a plugin's binary loads (any thread, once a process counts): what its editor's toolkit finds there already
/// (X11: the window manager's atoms, a non-fatal error handler). Nothing for a provider's windows (its toolkit's own,
/// set before) or elsewhere.
pub fn prepare() {
    #[cfg(target_os = "linux")]
    if PROVIDER.get().is_none() {
        platform::prepare()
    }
}
pub fn start() {
    if PROVIDER.get().is_none() {
        platform::start()
    }
}
/// The platform's scale; none for a provider's windows (its toolkit scales them)
pub fn scale() -> Option<f64> {
    if PROVIDER.get().is_some() {
        return None;
    }
    platform::scale()
}
/// # Safety
/// The platform's (and so the provider's) calls: the main thread, a NUL-terminated title, callbacks valid while the
/// window is.
pub unsafe fn create(title: *const c_char, width: u32, height: u32, resizable: bool, calls: Calls) -> *mut Window {
    match PROVIDER.get() {
        // SAFETY: the caller's.
        Some(p) => unsafe { (p.create)(title, width, height, resizable, calls.context, calls.closing, calls.resized) }.cast(),
        // SAFETY: the caller's.
        None => unsafe { platform::create(title, width, height, resizable, calls) },
    }
}
macro_rules! dispatch {
    ($name:ident($($arg:ident: $t:ty),*) $(-> $ret:ty)?) => {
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
