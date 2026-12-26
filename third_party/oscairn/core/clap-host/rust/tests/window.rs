// SPDX-License-Identifier: AGPL-3.0-or-later
// HostTests.cpp's plugin windows on the Rust host: the fixture's effect floats its own window, so nothing is drawn, and the host creates it
// with the title, shows it, carries out the plugin's requests in service(), and destroys it before the plugin, when closed, when the plugin
// destroys it and when it unloads. On Windows also an editor in the host's own window. Its own program (no test harness): a window is the main
// thread's. OSCAIRN_TEST_MEMORY names the fixture (core/clap-host/tests/Fixture.cpp); skipped without it.
use oscairn_clap_host::discovery::inspect;
use oscairn_clap_host::{run_window_events, Instance};
use std::ffi::{c_char, c_int, c_void, CStr, CString};

#[cfg(unix)]
unsafe fn open(path: &str) -> *mut c_void {
    extern "C" {
        fn dlopen(file: *const c_char, flags: c_int) -> *mut c_void;
    }
    let path = CString::new(path).expect("no NUL");
    // SAFETY: a NUL-terminated path; RTLD_NOW.
    unsafe { dlopen(path.as_ptr(), 2) }
}
#[cfg(unix)]
use dlsym as symbol;
#[cfg(unix)]
extern "C" {
    fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
}
#[cfg(windows)]
unsafe fn open(path: &str) -> *mut c_void {
    let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated path.
    unsafe { windows::LoadLibraryW(path.as_ptr()) }
}
#[cfg(windows)]
use windows::GetProcAddress as symbol;

/// The fixture's own account of its window.
struct Fixture {
    state: extern "C" fn() -> c_int,
    title: extern "C" fn() -> *const c_char,
    ask: extern "C" fn(c_int) -> bool,
}
impl Fixture {
    fn new(path: &str) -> Fixture {
        // SAFETY: the fixture's module, never closed, and its three exports, which have these types (Fixture.cpp).
        unsafe {
            let library = open(path);
            let [state, title, ask] = [c"fixture_gui_state", c"fixture_gui_title", c"fixture_gui_request"].map(|name| symbol(library, name.as_ptr()));
            assert!(!state.is_null() && !title.is_null() && !ask.is_null(), "fixture window controls");
            Fixture { state: std::mem::transmute::<*mut c_void, extern "C" fn() -> c_int>(state), title: std::mem::transmute::<*mut c_void, extern "C" fn() -> *const c_char>(title), ask: std::mem::transmute::<*mut c_void, extern "C" fn(c_int) -> bool>(ask) }
        }
    }
    /// 0 none, 1 hidden, 2 shown.
    fn state(&self) -> c_int {
        (self.state)()
    }
    fn title(&self) -> String {
        // SAFETY: the fixture's string, alive until its window is named anew.
        unsafe { CStr::from_ptr((self.title)()) }.to_string_lossy().into_owned()
    }
    /// The effect asks its host: 0 hide, 1 show, 2 closed and destroyed, 3 resize.
    fn ask(&self, what: c_int) -> bool {
        (self.ask)(what)
    }
}

fn main() {
    let Ok(path) = std::env::var("OSCAIRN_TEST_MEMORY") else {
        eprintln!("OSCAIRN_TEST_MEMORY not set: skipped");
        return;
    };
    let fixture = Fixture::new(&path);
    let catalog = inspect(path.as_ref(), false, None);
    let load = |index: usize| {
        let plugin = &catalog.plugins[index];
        Instance::load(&plugin.path, &plugin.id, 48000.0, 128, false, 0).map_err(|e| e.message).expect("loads")
    };
    {
        let (plain, windowed) = (load(0), load(1));
        assert!(!plain.has_window() && plain.show_window(true, "Synth").is_err(), "a plugin without a window has none to show");
        assert!(windowed.has_window() && fixture.state() == 0, "a plugin that floats its window has one");
        let show = |title: &str| windowed.show_window(true, title).map_err(|e| e.message).expect("shows");
        show("KICK effect · Lead");
        assert_eq!((fixture.state(), fixture.title().as_str()), (2, "KICK effect · Lead"), "shown, with the node and part as its title");
        show("KICK effect · Bass");
        assert_eq!((fixture.state(), fixture.title().as_str()), (2, "KICK effect · Bass"), "shown again: titled anew, not a second window");
        waiting_events_run();
        assert!(!fixture.ask(3), "a floating window asks no resize");
        assert!(fixture.ask(0) && fixture.state() == 2, "a request to hide waits for the main loop");
        windowed.service();
        assert_eq!(fixture.state(), 1, "hidden in service");
        assert!(fixture.ask(1), "a request to show");
        windowed.service();
        assert_eq!(fixture.state(), 2, "and shown again");
        assert!(windowed.show_window(false, "").is_ok() && fixture.state() == 0 && !fixture.ask(1), "closed: destroyed");
        show("KICK effect");
        assert_eq!(fixture.state(), 2, "opened again");
        assert!(fixture.ask(2), "the plugin destroys its window");
        windowed.service();
        assert!(fixture.state() == 0 && !fixture.ask(1), "the plugin destroying its window is acknowledged");
        show("KICK effect");
        assert_eq!(fixture.state(), 2, "and opened once more");
        drop(windowed);
        assert_eq!(fixture.state(), 0, "unloading destroys the window first");
    }
    #[cfg(windows)]
    windows::an_editor_in_the_hosts_window(&fixture, || load(1));
    println!("plugin windows: ok");
}

/// The engine's own loop runs the events of a plugin placed in it, between its ticks: what waits on the main queue runs, and the call does
/// not wait for more. No worker's descriptor.
#[cfg(target_os = "macos")]
fn waiting_events_run() {
    #[repr(C)]
    struct Queue {
        _opaque: [u8; 0],
    }
    extern "C" {
        static _dispatch_main_q: Queue; // dispatch_get_main_queue()
        fn dispatch_async_f(queue: *const Queue, context: *mut c_void, work: extern "C" fn(*mut c_void));
    }
    extern "C" fn set(flag: *mut c_void) {
        // SAFETY: `ran` below, alive while the queue is run, on this thread.
        unsafe { *flag.cast::<bool>() = true };
    }
    let mut ran = false;
    let ran: *mut bool = &raw mut ran;
    // SAFETY: the main queue; `ran` outlives the call below, which runs what waits.
    unsafe { dispatch_async_f(&raw const _dispatch_main_q, ran.cast(), set) };
    let before = std::time::Instant::now();
    let events = run_window_events(-1, 0);
    // SAFETY: as above; nothing else writes it now.
    assert!(events && unsafe { ran.read() }, "with a window made, the window events waiting run");
    assert!(before.elapsed() < std::time::Duration::from_secs(1), "and the caller goes on");
}
#[cfg(windows)]
fn waiting_events_run() {
    assert!(run_window_events(-1, 0), "with a window made, the window events waiting run");
}
#[cfg(not(any(target_os = "macos", windows)))]
fn waiting_events_run() {
    assert!(!run_window_events(-1, 0), "no window of the host's own: no events to run");
}

/// RFC 0041 step 5: an editor in the host's own window, which resizes with it and follows a DPI change.
#[cfg(windows)]
mod windows {
    use super::{c_char, c_int, c_void, CString, Fixture, Instance};
    type Window = *mut c_void;
    #[repr(C)]
    #[derive(Default)]
    struct Rect {
        left: c_int,
        top: c_int,
        right: c_int,
        bottom: c_int,
    }
    #[link(name = "kernel32")]
    extern "system" {
        pub fn LoadLibraryW(path: *const u16) -> *mut c_void;
        pub fn GetProcAddress(library: *mut c_void, name: *const c_char) -> *mut c_void;
        fn MulDiv(a: c_int, b: c_int, c: c_int) -> c_int;
    }
    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(class: *const u16, title: *const u16) -> Window;
        fn GetWindow(window: Window, which: u32) -> Window;
        fn IsWindow(window: Window) -> c_int;
        fn IsWindowVisible(window: Window) -> c_int;
        fn GetClientRect(window: Window, rect: *mut Rect) -> c_int;
        fn GetWindowRect(window: Window, rect: *mut Rect) -> c_int;
        fn GetDpiForWindow(window: Window) -> u32;
        fn SetWindowPos(window: Window, after: Window, x: c_int, y: c_int, width: c_int, height: c_int, flags: u32) -> c_int;
        fn SendMessageW(window: Window, message: u32, w: usize, l: isize) -> isize;
    }
    extern "C" {
        fn _putenv_s(name: *const c_char, value: *const c_char) -> c_int;
    }
    const GW_CHILD: u32 = 5;
    const SWP_NOMOVE_NOZORDER: u32 = 0x0002 | 0x0004;
    const WM_CLOSE: u32 = 0x0010;
    const WM_DPICHANGED: u32 = 0x02E0;

    fn embedded(value: &str) {
        let value = CString::new(value).expect("no NUL");
        // SAFETY: NUL-terminated; the fixture reads the C runtime's environment, on this thread. "" removes it.
        assert_eq!(unsafe { _putenv_s(c"KICK_FIXTURE_GUI_EMBEDDED".as_ptr(), value.as_ptr()) }, 0);
    }
    pub fn an_editor_in_the_hosts_window(fixture: &Fixture, load: impl Fn() -> Instance) {
        embedded("1");
        let plugin = load();
        assert!(plugin.has_window() && plugin.show_window(true, "KICK effect").is_ok() && fixture.state() == 2, "an embedded editor opens");
        let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
        // SAFETY: user32's calls on the thread that made the windows; each rectangle lives through its call.
        unsafe {
            let window = FindWindowW(wide("OscairnClapWindow").as_ptr(), wide("KICK effect").as_ptr());
            assert!(!window.is_null(), "a window of the host's, titled");
            let child = GetWindow(window, GW_CHILD);
            assert!(!child.is_null() && IsWindowVisible(child) != 0, "in the host's window, shown");
            let size = |w: Window| {
                let mut r = Rect::default();
                GetClientRect(w, &mut r);
                (r.right, r.bottom)
            };
            let frame = || {
                let mut r = Rect::default();
                GetWindowRect(window, &mut r);
                r
            };
            let dpi = GetDpiForWindow(window) as c_int;
            let opened = (MulDiv(320, dpi, 96), MulDiv(200, dpi, 96));
            assert_eq!((size(window), size(child)), (opened, opened), "at the size the plugin gives at the monitor's scale");
            let r = frame();
            SetWindowPos(window, std::ptr::null_mut(), 0, 0, r.right - r.left + 50, r.bottom - r.top + 30, SWP_NOMOVE_NOZORDER);
            let larger = (opened.0 + 50, opened.1 + 30);
            assert_eq!((size(window), size(child)), (larger, larger), "the editor resizes with its window");
            assert!(fixture.ask(3), "the plugin asks for a size");
            assert_eq!((size(window), size(child)), ((300, 200), (300, 200)), "the window resizes as the plugin asks");
            let place = Rect { left: 40, top: 40, right: 700, bottom: 500 };
            let doubled = (dpi * 2) as usize;
            SendMessageW(window, WM_DPICHANGED, doubled | doubled << 16, &raw const place as isize);
            assert_eq!(size(child), (600, 400), "the editor follows a DPI change");
            assert_eq!((frame().left, frame().top), (40, 40), "at the place Windows gives for it");
            SendMessageW(window, WM_CLOSE, 0, 0);
            assert!(IsWindowVisible(window) == 0 && fixture.state() == 2, "closed by the person: hidden until the main loop");
            plugin.service();
            assert!(IsWindow(window) == 0 && fixture.state() == 0, "then destroyed");
        }
        drop(plugin);
        embedded("");
    }
}
