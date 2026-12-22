// SPDX-License-Identifier: AGPL-3.0-or-later
//! The host's own windows, each holding a plugin's embedded editor (CLAP gui, not floating): Cocoa on macOS, through the
//! Objective-C runtime's C calls; none elsewhere yet, where only a plugin that floats its own window shows one. All on the
//! main thread.

use std::ffi::{c_char, c_int, c_void};

/// The person closed the window (it has hidden itself; the host destroys the plugin's view later).
pub type Closing = unsafe extern "C" fn(context: *mut c_void);
/// The person resized its content to width × height: the host asks the plugin, which may change them.
pub type Resized = unsafe extern "C" fn(context: *mut c_void, width: *mut u32, height: *mut u32);

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::*;
    pub struct Window;
    pub fn api() -> *const c_char {
        std::ptr::null()
    }
    pub fn start() {}
    pub unsafe fn create(_: *const c_char, _: u32, _: u32, _: bool, _: *mut c_void, _: Closing, _: Resized) -> *mut Window {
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

pub use platform::*;
