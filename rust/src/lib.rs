// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: AGPL-3.0-or-later

//! clapjack's C interface (src/clap_plugin.h) to one CLAP plugin, hosted by Oscairn's CLAP host
//! (`oscairn_clap_host::Instance`, imported into third_party/oscairn).
//!
//! Threads as the header says: everything but `process` and `output_events` on the main thread that loaded the
//! plugin, those two on one audio thread. No function unwinds into C: a panic is caught and becomes the failure value.
//! The audio thread's calls allocate nothing: the event buffer is made at load.

pub mod json;
pub mod mpe;
pub mod params;
pub mod pool;
pub mod presets;
pub mod tool;

use std::cell::UnsafeCell;
use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::Mutex;

use clap_sys::events::{
    clap_event_header, clap_event_midi, clap_event_note, clap_event_param_mod, clap_event_param_value, clap_event_transport,
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI, CLAP_EVENT_NOTE_OFF, CLAP_EVENT_NOTE_ON, CLAP_EVENT_PARAM_MOD, CLAP_EVENT_PARAM_VALUE,
    CLAP_EVENT_TRANSPORT, CLAP_TRANSPORT_HAS_BEATS_TIMELINE, CLAP_TRANSPORT_HAS_TEMPO, CLAP_TRANSPORT_HAS_TIME_SIGNATURE,
    CLAP_TRANSPORT_IS_PLAYING,
};
use clap_sys::fixedpoint::CLAP_BEATTIME_FACTOR;
use oscairn_clap_host::event::Event;
use oscairn_clap_host::{Instance, Parameter};

/// Events a block takes at most (Oscairn's host takes 512 a block).
pub const MAX_EVENTS: usize = 512;

pub const CLAPJACK_MIDI: u32 = 1;
pub const CLAPJACK_PARAM_VALUE: u32 = 2;
pub const CLAPJACK_PARAM_MOD: u32 = 3;
pub const CLAPJACK_RING_NOTE: u32 = 4;
pub const CLAPJACK_RING_EXPRESSION: u32 = 5;
pub const CLAPJACK_RING_PARAM_MOD: u32 = 6;

/// ClapjackEvent
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ClapjackEvent {
    pub frame: u32,
    pub kind: u32,
    pub id: u32,
    pub size: u32,
    pub data: [u8; 4],
    pub value: f64,
}

/// ClapjackTransport
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ClapjackTransport {
    pub valid: bool,
    pub playing: bool,
    pub tempo: f64,
    pub beat: f64,
    pub bar_start: f64,
    pub bar: i32,
    pub numerator: u16,
    pub denominator: u16,
}

/// ClapjackParam
#[repr(C)]
pub struct ClapjackParam {
    pub id: u32,
    pub flags: u32,
    pub minimum: f64,
    pub maximum: f64,
    pub default_value: f64,
    pub name: [c_char; 256],
    pub module: [c_char; 256],
}

struct AudioPort {
    name: CString,
    channels: u32,
}

/// ClapjackPlugin
pub struct ClapjackPluginImpl {
    instance: Instance,
    id: CString,
    name: CString,
    vendor: CString,
    inputs: Vec<AudioPort>,
    outputs: Vec<AudioPort>,
    note_inputs: u32,
    note_outputs: u32,
    params: Vec<Parameter>,
    max_frames: u32,
    /// The audio thread's: a block's events, made at load.
    events: UnsafeCell<Box<[Event]>>,
    /// The audio thread's: JACK MIDI as the note port takes it (CLAP notes with ids and MPE as expressions, or MIDI)
    notes: UnsafeCell<Box<mpe::NoteIn>>,
    /// The main thread's: the plugin's own presets (preset-discovery: asked once, it may take a while), and the
    /// list clapjack_preset_count made last (theirs, then the host-side ones), as (URI, name).
    plugin_presets: Mutex<Option<Vec<(String, String)>>>,
    listed: Mutex<Vec<(CString, CString)>>,
    /// Audio thread to main thread: the voices the plugin ended (#NOTE> end), and the ones lost for want of room
    note_ends: EndRing,
    /// Main thread to audio thread: the notes come from a note ring (CLAPJACK_RING_NOTE), JACK MIDI's are skipped
    ring_notes: std::sync::atomic::AtomicBool,
    /// Audio thread: JACK MIDI note ons and offs it skipped for the ring
    ring_ignored: std::sync::atomic::AtomicU64,
    /// Audio thread: the ring's expression and modulation records it skipped (no such note, or parameter)
    ring_unknown: std::sync::atomic::AtomicU64,
    /// The parameters that take per-note modulation (CLAP_PARAM_IS_MODULATABLE_PER_NOTE_ID), sorted
    per_note: Box<[u32]>,
    /// The main thread's: the parameters as last told (rescans report what changed from them)
    params_seen: Mutex<params::Seen>,
}

/// One writer (the audio thread), one reader (the main thread): the voices the plugin ended, in order
struct EndRing {
    slots: Box<[UnsafeCell<mpe::End>]>,
    head: std::sync::atomic::AtomicUsize,
    tail: std::sync::atomic::AtomicUsize,
    lost: std::sync::atomic::AtomicU64,
}
// SAFETY: a slot is written by the writer only before head passes it, and read by the reader only after.
unsafe impl Sync for EndRing {}
const END_RING: usize = 1024;

impl EndRing {
    fn new() -> EndRing {
        EndRing {
            slots: (0..END_RING).map(|_| UnsafeCell::new(mpe::End::default())).collect(),
            head: 0.into(),
            tail: 0.into(),
            lost: 0.into(),
        }
    }
    /// The audio thread's
    fn push(&self, e: mpe::End) {
        use std::sync::atomic::Ordering::*;
        let (head, tail) = (self.head.load(Relaxed), self.tail.load(Acquire));
        if head.wrapping_sub(tail) >= END_RING {
            self.lost.fetch_add(1, Relaxed);
            return;
        }
        // SAFETY: the writer's slot (head not yet past it).
        unsafe { *self.slots[head % END_RING].get() = e };
        self.head.store(head.wrapping_add(1), Release);
    }
    /// The main thread's
    fn pop(&self) -> Option<mpe::End> {
        use std::sync::atomic::Ordering::*;
        let (head, tail) = (self.head.load(Acquire), self.tail.load(Relaxed));
        if head == tail {
            return None;
        }
        // SAFETY: the reader's slot (head past it, tail not).
        let e = unsafe { *self.slots[tail % END_RING].get() };
        self.tail.store(tail.wrapping_add(1), Release);
        Some(e)
    }
}

fn guard<T>(failed: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(failed)
}

/// Copy `text` into `out` (`size` bytes), cut to fit, NUL-terminated.
unsafe fn copy_out(text: &[u8], out: *mut c_char, size: usize) {
    if out.is_null() || size == 0 {
        return;
    }
    let n = text.len().min(size - 1);
    // SAFETY: the caller's: `size` bytes at `out`; n + 1 <= size.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr().cast::<c_char>(), out, n);
        *out.add(n) = 0;
    }
}

fn copy_into(text: &CStr, out: &mut [c_char]) {
    let bytes = text.to_bytes();
    let n = bytes.len().min(out.len() - 1);
    for (o, b) in out.iter_mut().zip(&bytes[..n]) {
        *o = *b as c_char;
    }
    out[n] = 0;
}

/// A C string argument, or "" for NULL or invalid UTF-8.
unsafe fn arg<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        return "";
    }
    // SAFETY: the caller's NUL-terminated string.
    unsafe { CStr::from_ptr(p) }.to_str().unwrap_or_default()
}

impl ClapjackPluginImpl {
    fn load(path: &str, id: &str, rate: f64, max_frames: u32) -> Result<ClapjackPluginImpl, String> {
        if max_frames == 0 || !rate.is_finite() || rate <= 0.0 {
            return Err("invalid sample rate or block size".into());
        }
        let instance = Instance::load(path, id, rate, max_frames, false, 0).map_err(|f| f.message)?;
        Ok(ClapjackPluginImpl::from_instance(instance, rate, max_frames))
    }

    /// clapjack's plugin around an Instance (one clapjack_load made, or a stand-in for a test): for clapjack_process and
    /// the other functions through Box::into_raw. `rate` and `max_frames` as the Instance was made for.
    pub fn from_instance(instance: Instance, rate: f64, max_frames: u32) -> ClapjackPluginImpl {
        let (id, name, vendor) = instance.descriptor(|d| (d.id.clone(), d.name.clone(), d.vendor.clone()));
        let ports = |input: bool| instance.ports(input, |p| p.iter().map(|p| AudioPort { name: p.name.clone(), channels: p.channels }).collect());
        let (inputs, outputs) = (ports(true), ports(false));
        let params = instance.parameters(|p| p.to_vec());
        let (note_inputs, note_outputs) = (instance.note_input_ports(), instance.note_output_ports());
        let notes = mpe::NoteIn::new(mpe::Mode::of(instance.note_dialects(0)), rate);
        let seen = params::Seen::new(&instance);
        let mut per_note: Vec<u32> = params.iter().filter(|p| p.flags & clap_sys::ext::params::CLAP_PARAM_IS_MODULATABLE_PER_NOTE_ID != 0).map(|p| p.id).collect();
        per_note.sort_unstable();
        ClapjackPluginImpl {
            instance,
            id,
            name,
            vendor,
            inputs,
            outputs,
            note_inputs,
            note_outputs,
            params,
            max_frames,
            events: UnsafeCell::new(vec![Event::default(); MAX_EVENTS].into_boxed_slice()),
            notes: UnsafeCell::new(notes),
            plugin_presets: Mutex::new(None),
            listed: Mutex::new(Vec::new()),
            params_seen: Mutex::new(seen),
            note_ends: EndRing::new(),
            ring_notes: std::sync::atomic::AtomicBool::new(false),
            ring_ignored: std::sync::atomic::AtomicU64::new(0),
            ring_unknown: std::sync::atomic::AtomicU64::new(0),
            per_note: per_note.into_boxed_slice(),
        }
    }

    fn port(&self, input: bool, port: u32) -> Option<&AudioPort> {
        if input { &self.inputs } else { &self.outputs }.get(port as usize)
    }
}

/// An input event as the CLAP event Oscairn's host takes; None for what it can't be (a long MIDI message, a bad kind).
pub fn to_event(e: &ClapjackEvent) -> Option<Event> {
    let header = |size: usize, kind: u16| clap_event_header { size: size as u32, time: e.frame, space_id: CLAP_CORE_EVENT_SPACE_ID, type_: kind, flags: 0 };
    match e.kind {
        CLAPJACK_MIDI if (1..=3).contains(&e.size) => Some(Event::midi(e.data[0], e.data[1], e.data[2], e.frame, 0)),
        CLAPJACK_PARAM_VALUE if e.value.is_finite() => Some(Event::from(&clap_event_param_value {
            header: header(size_of::<clap_event_param_value>(), CLAP_EVENT_PARAM_VALUE),
            param_id: e.id,
            cookie: null_mut(),
            note_id: -1,
            port_index: -1,
            channel: -1,
            key: -1,
            value: e.value,
        })),
        CLAPJACK_PARAM_MOD if e.value.is_finite() => Some(Event::from(&clap_event_param_mod {
            header: header(size_of::<clap_event_param_mod>(), CLAP_EVENT_PARAM_MOD),
            param_id: e.id,
            cookie: null_mut(),
            note_id: -1,
            port_index: -1,
            channel: -1,
            key: -1,
            amount: e.value,
        })),
        _ => None,
    }
}

/// An output event of the plugin as a ClapjackEvent: MIDI, notes as MIDI, parameter values; None for the rest.
pub fn from_event(e: &Event) -> Option<ClapjackEvent> {
    let h = e.header();
    if h.space_id != CLAP_CORE_EVENT_SPACE_ID {
        return None;
    }
    let midi = |frame: u32, bytes: [u8; 3]| ClapjackEvent { frame, kind: CLAPJACK_MIDI, size: 3, data: [bytes[0], bytes[1], bytes[2], 0], ..Default::default() };
    match h.type_ {
        CLAP_EVENT_MIDI if h.size as usize >= size_of::<clap_event_midi>() => Some(midi(h.time, e.get::<clap_event_midi>().data)),
        CLAP_EVENT_NOTE_ON | CLAP_EVENT_NOTE_OFF if h.size as usize >= size_of::<clap_event_note>() => {
            let n: clap_event_note = e.get();
            if !(0..=15).contains(&n.channel) || !(0..=127).contains(&n.key) {
                return None; // a wildcard address has no MIDI form
            }
            let status = if h.type_ == CLAP_EVENT_NOTE_ON { 0x90 } else { 0x80 } | n.channel as u8;
            let velocity = (n.velocity.clamp(0.0, 1.0) * 127.0).round() as u8;
            // A note-on of velocity 0 is a note-off in MIDI: a CLAP note-on keeps at least 1.
            let velocity = if h.type_ == CLAP_EVENT_NOTE_ON { velocity.max(1) } else { velocity };
            Some(midi(h.time, [status, n.key as u8, velocity]))
        }
        CLAP_EVENT_PARAM_VALUE if h.size as usize >= size_of::<clap_event_param_value>() => {
            let p: clap_event_param_value = e.get();
            Some(ClapjackEvent { frame: h.time, kind: CLAPJACK_PARAM_VALUE, id: p.param_id, value: p.value, ..Default::default() })
        }
        _ => None,
    }
}

/// The transport as CLAP's, at the block's start.
pub fn to_transport(t: &ClapjackTransport) -> clap_event_transport {
    let beats = |b: f64| if b.is_finite() { (b * CLAP_BEATTIME_FACTOR as f64).round() as i64 } else { 0 };
    let mut flags = CLAP_TRANSPORT_HAS_BEATS_TIMELINE;
    if t.tempo.is_finite() && t.tempo > 0.0 {
        flags |= CLAP_TRANSPORT_HAS_TEMPO;
    }
    if t.numerator > 0 && t.denominator > 0 {
        flags |= CLAP_TRANSPORT_HAS_TIME_SIGNATURE;
    }
    if t.playing {
        flags |= CLAP_TRANSPORT_IS_PLAYING;
    }
    clap_event_transport {
        header: clap_event_header {
            size: size_of::<clap_event_transport>() as u32,
            time: 0,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            type_: CLAP_EVENT_TRANSPORT,
            flags: 0,
        },
        flags,
        song_pos_beats: beats(t.beat),
        song_pos_seconds: 0,
        tempo: if t.tempo.is_finite() { t.tempo } else { 0.0 },
        tempo_inc: 0.0,
        loop_start_beats: 0,
        loop_end_beats: 0,
        loop_start_seconds: 0,
        loop_end_seconds: 0,
        bar_start: beats(t.bar_start),
        bar_number: t.bar,
        tsig_num: t.numerator,
        tsig_denom: t.denominator,
    }
}

/// # Safety
/// `path` and `id` NUL-terminated or NULL, `error` `size` bytes or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_load(path: *const c_char, id: *const c_char, rate: f64, max_frames: u32, error: *mut c_char, size: usize) -> *mut ClapjackPluginImpl {
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the caller's strings.
        let (path, id) = unsafe { (arg(path), arg(id)) };
        ClapjackPluginImpl::load(path, id, rate, max_frames)
    }));
    let why = match result {
        Ok(Ok(plugin)) => return Box::into_raw(Box::new(plugin)),
        Ok(Err(why)) => why,
        Err(_) => "the plugin host failed".to_owned(),
    };
    // SAFETY: the caller's buffer.
    unsafe { copy_out(why.as_bytes(), error, size) };
    null_mut()
}

/// # Safety
/// A plugin clapjack_load made, or NULL; not used after.
#[no_mangle]
pub unsafe extern "C" fn clapjack_free(plugin: *mut ClapjackPluginImpl) {
    guard((), || {
        if !plugin.is_null() {
            // SAFETY: made by clapjack_load, freed once.
            drop(unsafe { Box::from_raw(plugin) });
        }
    })
}

macro_rules! text {
    ($name:ident, $field:ident) => {
        /// # Safety
        /// A live plugin or NULL.
        #[no_mangle]
        pub unsafe extern "C" fn $name(plugin: *const ClapjackPluginImpl) -> *const c_char {
            // SAFETY: the caller's.
            unsafe { plugin.as_ref() }.map_or(c"".as_ptr(), |p| p.$field.as_ptr())
        }
    };
}
text!(clapjack_id, id);
text!(clapjack_name, name);
text!(clapjack_vendor, vendor);

/// # Safety
/// A live plugin or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_audio_ports(plugin: *const ClapjackPluginImpl, input: bool) -> u32 {
    // SAFETY: the caller's.
    unsafe { plugin.as_ref() }.map_or(0, |p| if input { p.inputs.len() } else { p.outputs.len() } as u32)
}

/// # Safety
/// A live plugin or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_audio_port_channels(plugin: *const ClapjackPluginImpl, input: bool, port: u32) -> u32 {
    // SAFETY: the caller's.
    unsafe { plugin.as_ref() }.and_then(|p| p.port(input, port)).map_or(0, |p| p.channels)
}

/// # Safety
/// A live plugin or NULL, `name` `size` bytes or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_audio_port_name(plugin: *const ClapjackPluginImpl, input: bool, port: u32, name: *mut c_char, size: usize) {
    // SAFETY: the caller's.
    let text = unsafe { plugin.as_ref() }.and_then(|p| p.port(input, port)).map_or(&b""[..], |p| p.name.to_bytes());
    // SAFETY: the caller's buffer.
    unsafe { copy_out(text, name, size) };
}

/// clapjack's command-line modes (`--scan`, `--describe`, the scan's helper): its exit status, or -1 when `argv` asks
/// for none of them (run a plugin).
///
/// # Safety
/// `argc` NUL-terminated strings at `argv`.
#[no_mangle]
pub unsafe extern "C" fn clapjack_tool(argc: i32, argv: *const *const c_char) -> i32 {
    guard(1, || {
        if argv.is_null() || argc < 2 {
            return -1;
        }
        // SAFETY: the caller's `argc` strings.
        let args: Vec<String> = (0..argc as usize).map(|i| unsafe { CStr::from_ptr(*argv.add(i)) }.to_string_lossy().into_owned()).collect();
        tool::main(&args).unwrap_or(-1)
    })
}

/// Parameter `index` as one line of JSON (as `--describe` gives it) into `out` (`size` bytes, cut to fit,
/// NUL-terminated): the bytes it takes without the NUL, 0 for none. The plugin's current list (see
/// clapjack_params_report). Main thread.
///
/// # Safety
/// A live plugin or NULL; `out` `size` bytes or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_param_json(plugin: *const ClapjackPluginImpl, index: u32, out: *mut c_char, size: usize) -> usize {
    guard(0, || {
        // SAFETY: the caller's.
        let Some(p) = (unsafe { plugin.as_ref() }) else { return 0 };
        if index as usize >= p.instance.parameters(|ps| ps.len()) {
            return 0;
        }
        let line = tool::param_line(&p.instance, index as usize);
        // SAFETY: the caller's buffer.
        unsafe { copy_out(line.as_bytes(), out, size) };
        line.len()
    })
}

/// How many parameters the plugin has now (clapjack_param_json's), which changes when clapjack_params_report tells.
///
/// # Safety
/// A live plugin or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_param_list_count(plugin: *const ClapjackPluginImpl) -> u32 {
    // SAFETY: the caller's.
    guard(0, || unsafe { plugin.as_ref() }.map_or(0, |p| p.instance.parameters(|ps| ps.len()) as u32))
}

/// What a rescan of the plugin's parameters changed since clapjack loaded it or last reported, printed to stdout
/// (params.rs: `#PAR> changed all|info|text`, the changed parameters, `#PAR> end N`); nothing when nothing changed.
/// The caller flushes its own stdout first. Main thread.
///
/// # Safety
/// A live plugin or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_params_report(plugin: *const ClapjackPluginImpl) {
    use std::io::Write;
    guard((), || {
        // SAFETY: the caller's.
        let Some(p) = (unsafe { plugin.as_ref() }) else { return };
        let Ok(mut seen) = p.params_seen.lock() else { return };
        let lines = seen.report(&p.instance);
        if lines.is_empty() {
            return;
        }
        let mut out = std::io::stdout().lock();
        for line in lines {
            let _ = writeln!(out, "{line}");
        }
        let _ = out.flush();
    })
}

/// The process's pool for CLAP's thread-pool (pool.rs), once
static POOL: std::sync::OnceLock<&'static pool::Pool> = std::sync::OnceLock::new();

/// `helpers` threads for the plugins' tasks (clap.thread-pool, offered from now on): before the plugin is loaded, once
/// per process. False when it was done already or the threads couldn't be made.
#[no_mangle]
pub extern "C" fn clapjack_set_threads(helpers: u32) -> bool {
    guard(false, || {
        if POOL.get().is_some() {
            return false;
        }
        let pool: &'static pool::Pool = Box::leak(Box::new(pool::Pool::new(helpers.min(64))));
        struct Runner(&'static pool::Pool);
        impl oscairn_clap_host::TaskRunner for Runner {
            fn run(&self, tasks: u32, task: &(dyn Fn(u32) + Sync)) -> bool {
                self.0.run(tasks, task)
            }
        }
        POOL.set(pool).is_ok() && oscairn_clap_host::set_task_runner(Box::new(Runner(pool)))
    })
}

/// The pool's helpers, what it ran (requests, tasks, the tasks a helper ran) and whether the helpers were refused
/// real-time scheduling (1: tasks run serially); all 0 without one.
///
/// # Safety
/// `out` five numbers or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_thread_stats(out: *mut u64) {
    guard((), || {
        let st = POOL.get().map(|p| p.stats()).unwrap_or_default();
        if !out.is_null() {
            // SAFETY: the caller's five numbers.
            unsafe { std::slice::from_raw_parts_mut(out, 5) }.copy_from_slice(&[u64::from(st.helpers), st.requests, st.tasks, st.helped, u64::from(st.refused)]);
        }
    })
}

/// The plugin's processed blocks, their time in all and the longest, in microseconds, the blocks it slept through and
/// its process errors (a failed plugin is called no more), into `out[5]` (Oscairn's statistics). Any thread.
///
/// # Safety
/// A live plugin or NULL; `out` five numbers or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_block_stats(plugin: *const ClapjackPluginImpl, out: *mut f64) {
    guard((), || {
        // SAFETY: the caller's.
        let (Some(p), false) = (unsafe { plugin.as_ref() }, out.is_null()) else { return };
        let st = p.instance.statistics();
        // SAFETY: the caller's five numbers.
        unsafe { std::slice::from_raw_parts_mut(out, 5) }.copy_from_slice(&[
            st.blocks as f64,
            st.cpu_microseconds,
            st.maximum_microseconds,
            st.idle_blocks as f64,
            st.process_errors as f64,
        ]);
    })
}

/// The next voice the plugin ended (or whose NOTE_END didn't come within the hold): its note id (-1: none), the
/// MIDI channel (0 to 15) and key it was played on, and whether the hold ran out (`timeout`). False when there is none.
/// Main thread.
///
/// # Safety
/// A live plugin or NULL; the pointers valid or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_pop_note_end(
    plugin: *const ClapjackPluginImpl,
    id: *mut i32,
    channel: *mut i16,
    key: *mut i16,
    timeout: *mut bool,
) -> bool {
    guard(false, || {
        // SAFETY: the caller's.
        let Some(p) = (unsafe { plugin.as_ref() }) else { return false };
        let Some(e) = p.note_ends.pop() else { return false };
        // SAFETY: the caller's pointers, each valid or NULL.
        unsafe {
            id.as_mut().map(|x| *x = e.id);
            channel.as_mut().map(|x| *x = e.channel);
            key.as_mut().map(|x| *x = e.key);
            timeout.as_mut().map(|x| *x = e.timeout);
        }
        true
    })
}

/// Ends lost for want of room (the ring or a block's list full) since the last call. Main thread.
///
/// # Safety
/// A live plugin or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_note_ends_lost(plugin: *const ClapjackPluginImpl) -> u64 {
    // SAFETY: the caller's.
    guard(0, || unsafe { plugin.as_ref() }.map_or(0, |p| p.note_ends.lost.swap(0, std::sync::atomic::Ordering::Relaxed)))
}

/// Whether the notes come from a note ring (events CLAPJACK_RING_NOTE): JACK MIDI's note ons and offs are skipped from
/// the next block on. Any thread.
///
/// # Safety
/// A live plugin or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_set_ring_notes(plugin: *const ClapjackPluginImpl, ring: bool) {
    // SAFETY: the caller's.
    guard((), || {
        if let Some(p) = unsafe { plugin.as_ref() } {
            p.ring_notes.store(ring, std::sync::atomic::Ordering::Release);
        }
    })
}

/// The ring's expression and modulation records skipped so far: for an id with no note (none yet, or ended), a
/// parameter that takes no per-note modulation, or a port that takes MIDI. Any thread.
///
/// # Safety
/// A live plugin or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_ring_unknown(plugin: *const ClapjackPluginImpl) -> u64 {
    // SAFETY: the caller's.
    guard(0, || unsafe { plugin.as_ref() }.map_or(0, |p| p.ring_unknown.load(std::sync::atomic::Ordering::Relaxed)))
}

/// JACK MIDI note ons and offs skipped for the note ring so far. Any thread.
///
/// # Safety
/// A live plugin or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_ring_ignored(plugin: *const ClapjackPluginImpl) -> u64 {
    // SAFETY: the caller's.
    guard(0, || unsafe { plugin.as_ref() }.map_or(0, |p| p.ring_ignored.load(std::sync::atomic::Ordering::Relaxed)))
}

/// Show or hide the plugin's own window (its CLAP editor, embedded in a host window: X11 from libX11, or the provider's
/// set by clapjack_set_window_provider), titled `title`. False with why in `error` (`size` bytes) when it can't: the
/// plugin has none, no X display, the plugin refused. Main thread.
///
/// # Safety
/// A live plugin or NULL; `title` NUL-terminated or NULL; `error` `size` bytes or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_show_window(plugin: *const ClapjackPluginImpl, show: bool, title: *const c_char, error: *mut c_char, size: usize) -> bool {
    guard(false, || {
        // SAFETY: the caller's.
        let Some(p) = (unsafe { plugin.as_ref() }) else { return false };
        // SAFETY: the caller's string.
        let title = unsafe { arg(title) };
        match p.instance.show_window(show, title) {
            Ok(()) => true,
            // SAFETY: the caller's buffer.
            Err(f) => unsafe { report(error, size, &f.message) },
        }
    })
}

/// Whether the plugin's window is open (shown, not closed by the person). Main thread.
///
/// # Safety
/// A live plugin or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_window_open(plugin: *const ClapjackPluginImpl) -> bool {
    // SAFETY: the caller's.
    guard(false, || unsafe { plugin.as_ref() }.is_some_and(|p| p.instance.window_open()))
}

/// The plugin windows' events for up to `milliseconds`, ending early when `descriptor` (stdin) can be read; false at
/// once when no window was made. Main thread.
#[no_mangle]
pub extern "C" fn clapjack_run_window_events(descriptor: i32, milliseconds: i32) -> bool {
    guard(false, || oscairn_clap_host::run_window_events(descriptor, milliseconds))
}

/// The process's plugin windows from `provider` (a toolkit's: clapjack's GTK windows), before the plugin is loaded; false
/// when one was set already. The table as Oscairn's window::Provider (src/clap_plugin.h).
///
/// # Safety
/// A valid table, its functions valid for the process.
#[no_mangle]
pub unsafe extern "C" fn clapjack_set_window_provider(provider: *const oscairn_clap_host::WindowProvider) -> bool {
    // SAFETY: the caller's table.
    guard(false, || unsafe { provider.as_ref() }.is_some_and(|p| oscairn_clap_host::set_window_provider(*p)))
}

/// # Safety
/// A live plugin or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_latency(plugin: *const ClapjackPluginImpl) -> u32 {
    // SAFETY: the caller's.
    guard(0, || unsafe { plugin.as_ref() }.map_or(0, |p| p.instance.latency()))
}

/// # Safety
/// A live plugin or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_note_ports(plugin: *const ClapjackPluginImpl, input: bool) -> u32 {
    // SAFETY: the caller's.
    unsafe { plugin.as_ref() }.map_or(0, |p| if input { p.note_inputs } else { p.note_outputs })
}

/// # Safety
/// A live plugin or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_param_count(plugin: *const ClapjackPluginImpl) -> u32 {
    // SAFETY: the caller's.
    unsafe { plugin.as_ref() }.map_or(0, |p| p.params.len() as u32)
}

/// # Safety
/// A live plugin or NULL, `param` writable or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_param_info(plugin: *const ClapjackPluginImpl, index: u32, param: *mut ClapjackParam) -> bool {
    // SAFETY: the caller's.
    let (Some(p), Some(out)) = (unsafe { plugin.as_ref() }, unsafe { param.as_mut() }) else { return false };
    let Some(info) = p.params.get(index as usize) else { return false };
    out.id = info.id;
    out.flags = info.flags;
    out.minimum = info.minimum;
    out.maximum = info.maximum;
    out.default_value = info.default_value;
    copy_into(&info.name, &mut out.name);
    copy_into(&info.module, &mut out.module);
    true
}

/// # Safety
/// A live plugin or NULL; main thread.
#[no_mangle]
pub unsafe extern "C" fn clapjack_param_value(plugin: *const ClapjackPluginImpl, id: u32) -> f64 {
    // SAFETY: the caller's.
    guard(0.0, || unsafe { plugin.as_ref() }.map_or(0.0, |p| p.instance.parameter_value(id)))
}

/// # Safety
/// A live plugin or NULL; main thread.
#[no_mangle]
pub unsafe extern "C" fn clapjack_set_param(plugin: *mut ClapjackPluginImpl, id: u32, value: f64) -> bool {
    // SAFETY: the caller's.
    guard(false, || unsafe { plugin.as_ref() }.is_some_and(|p| value.is_finite() && p.instance.set_parameter(id, value)))
}

/// # Safety
/// A live plugin or NULL; main thread.
#[no_mangle]
pub unsafe extern "C" fn clapjack_service(plugin: *mut ClapjackPluginImpl) {
    // SAFETY: the caller's.
    guard((), || {
        if let Some(p) = unsafe { plugin.as_ref() } {
            p.instance.service();
        }
    })
}

/// # Safety
/// A live plugin or NULL; its audio thread; `inputs`/`outputs` `ni`/`no` channel pointers of `frames` samples each (an
/// input may be NULL), `events` `count` of them or NULL, `transport` NULL or valid.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn clapjack_process(
    plugin: *mut ClapjackPluginImpl,
    inputs: *const *const f32,
    ni: u32,
    outputs: *const *mut f32,
    no: u32,
    frames: u32,
    events: *const ClapjackEvent,
    count: u32,
    transport: *const ClapjackTransport,
) -> bool {
    guard(false, || {
        // SAFETY: the caller's.
        let Some(p) = (unsafe { plugin.as_ref() }) else { return false };
        if frames > p.max_frames {
            return false;
        }
        // SAFETY: the audio thread's own buffer; nothing else touches it.
        let buffer = unsafe { &mut *p.events.get() };
        // SAFETY: as the buffer.
        let notes = unsafe { &mut *p.notes.get() };
        notes.set_ring(p.ring_notes.load(std::sync::atomic::Ordering::Acquire));
        notes.begin_block();
        let given: &[ClapjackEvent] = if events.is_null() || count == 0 {
            &[]
        } else {
            // SAFETY: the caller's `count` events.
            unsafe { std::slice::from_raw_parts(events, count as usize) }
        };
        let mut n = 0;
        for e in given.iter().filter(|e| e.frame < frames.max(1)) {
            if n == buffer.len() {
                break; // more than a block takes: the rest are dropped
            }
            let mut push = |event| {
                if n == buffer.len() {
                    return false;
                }
                buffer[n] = event;
                n += 1;
                true
            };
            if e.kind == CLAPJACK_MIDI && (1..=3).contains(&e.size) {
                // As the note port takes it: one message may be several events (a master's expression, one a note)
                notes.midi(e.frame, &e.data[..e.size as usize], 0, &mut push);
            } else if e.kind == CLAPJACK_RING_NOTE && e.size == 3 {
                // A note of the note ring, under its own id (i32: zynthian's ids have bit 31 clear)
                notes.ring_note(e.frame, &e.data[..3], e.id as i32, 0, &mut push);
            } else if e.kind == CLAPJACK_RING_EXPRESSION && e.value.is_finite() {
                notes.ring_expression(e.frame, e.id as i32, usize::from(e.data[0]), e.value, 0, &mut push);
            } else if e.kind == CLAPJACK_RING_PARAM_MOD && e.value.is_finite() {
                let param = u32::from_ne_bytes(e.data);
                if p.per_note.binary_search(&param).is_ok() {
                    notes.ring_param_mod(e.frame, e.id as i32, param, e.value, 0, &mut push);
                } else {
                    notes.unknown += 1; // a parameter that takes no per-note modulation
                }
            } else if let Some(event) = to_event(e) {
                buffer[n] = event;
                n += 1;
            }
        }
        // SAFETY: the caller's.
        let t = unsafe { transport.as_ref() }.filter(|t| t.valid).map(to_transport);
        let t_ptr = t.as_ref().map_or(std::ptr::null(), |t| t as *const clap_event_transport);
        // SAFETY: the caller's buffers; our events; the transport lives through the call.
        let ok = unsafe { p.instance.process(inputs, ni, outputs, no, frames, buffer.as_ptr(), n as u32, t_ptr) };
        notes.end_block(frames, p.instance.output_events());
        for e in notes.take_ends() {
            p.note_ends.push(*e);
        }
        if notes.ignored > 0 {
            p.ring_ignored.fetch_add(std::mem::take(&mut notes.ignored), std::sync::atomic::Ordering::Relaxed);
        }
        if notes.unknown > 0 {
            p.ring_unknown.fetch_add(std::mem::take(&mut notes.unknown), std::sync::atomic::Ordering::Relaxed);
        }
        let lost = notes.take_lost();
        if lost > 0 {
            p.note_ends.lost.fetch_add(lost, std::sync::atomic::Ordering::Relaxed);
        }
        ok
    })
}

/// # Safety
/// A live plugin or NULL; its audio thread, after clapjack_process; `events` `max` of them or NULL.
#[no_mangle]
pub unsafe extern "C" fn clapjack_output_events(plugin: *mut ClapjackPluginImpl, events: *mut ClapjackEvent, max: u32) -> u32 {
    guard(0, || {
        // SAFETY: the caller's.
        let Some(p) = (unsafe { plugin.as_ref() }) else { return 0 };
        if events.is_null() || max == 0 {
            return 0;
        }
        // SAFETY: the caller's `max` events.
        let out = unsafe { std::slice::from_raw_parts_mut(events, max as usize) };
        let mut n = 0;
        for e in p.instance.output_events().iter().filter_map(from_event) {
            if n == out.len() {
                break;
            }
            out[n] = e;
            n += 1;
        }
        n as u32
    })
}

/// Report `why` into the caller's `error` (`size` bytes); false.
unsafe fn report(error: *mut c_char, size: usize, why: &str) -> bool {
    // SAFETY: the caller's buffer.
    unsafe { copy_out(why.as_bytes(), error, size) };
    false
}

/// A state into `dir`, which may exist: see presets::save_into.
fn save_state_into(p: &ClapjackPluginImpl, dir: &Path) -> Result<(), String> {
    presets::save_into(dir, |fresh| p.instance.save_state(&fresh.to_string_lossy()).map_err(|f| f.message))
}

/// # Safety
/// A live plugin or NULL, `dir` NUL-terminated, `error` `size` bytes or NULL; main thread.
#[no_mangle]
pub unsafe extern "C" fn clapjack_save_state(plugin: *mut ClapjackPluginImpl, dir: *const c_char, error: *mut c_char, size: usize) -> bool {
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the caller's.
        let (Some(p), dir) = (unsafe { plugin.as_ref() }, unsafe { arg(dir) }) else { return Err("no plugin".to_owned()) };
        if dir.is_empty() {
            return Err("no directory".to_owned());
        }
        save_state_into(p, Path::new(dir))
    }));
    match result {
        Ok(Ok(())) => true,
        // SAFETY: the caller's buffer.
        Ok(Err(why)) => unsafe { report(error, size, &why) },
        Err(_) => unsafe { report(error, size, "the plugin host failed") },
    }
}

/// # Safety
/// A live plugin or NULL, `path` NUL-terminated, `error` `size` bytes or NULL; main thread.
#[no_mangle]
pub unsafe extern "C" fn clapjack_load_state(plugin: *mut ClapjackPluginImpl, path: *const c_char, error: *mut c_char, size: usize) -> bool {
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the caller's.
        let (Some(p), path) = (unsafe { plugin.as_ref() }, unsafe { arg(path) }) else { return Err("no plugin".to_owned()) };
        p.instance.load_state(&presets::state_dir(path).to_string_lossy()).map_err(|f| f.message)
    }));
    match result {
        Ok(Ok(())) => true,
        // SAFETY: the caller's buffer.
        Ok(Err(why)) => unsafe { report(error, size, &why) },
        Err(_) => unsafe { report(error, size, "the plugin host failed") },
    }
}

/// # Safety
/// A live plugin or NULL, the strings NUL-terminated (`bank` may be NULL), `uri` `uri_size` and `error` `size` bytes
/// or NULL; main thread.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn clapjack_save_preset(
    plugin: *mut ClapjackPluginImpl,
    base: *const c_char,
    bank: *const c_char,
    label: *const c_char,
    uri: *mut c_char,
    uri_size: usize,
    error: *mut c_char,
    size: usize,
) -> bool {
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the caller's.
        let Some(p) = (unsafe { plugin.as_ref() }) else { return Err("no plugin".to_owned()) };
        // SAFETY: the caller's strings.
        let (base, bank, label) = unsafe { (arg(base), arg(bank), arg(label)) };
        if label.is_empty() {
            return Err("no label".to_owned());
        }
        let dir = presets::preset_dir(Path::new(if base.is_empty() { "." } else { base }), &p.name.to_string_lossy(), label);
        save_state_into(p, &dir)?;
        let info = presets::PresetInfo { label: label.to_owned(), bank: bank.to_owned(), plugin: p.id.to_string_lossy().into_owned() };
        presets::write_info(&dir, &info).map_err(|e| format!("can't write {}: {e}", dir.display()))?;
        Ok(presets::preset_uri(&dir))
    }));
    match result {
        Ok(Ok(made)) => {
            // SAFETY: the caller's buffer.
            unsafe { copy_out(made.as_bytes(), uri, uri_size) };
            true
        }
        // SAFETY: the caller's buffer.
        Ok(Err(why)) => unsafe { report(error, size, &why) },
        Err(_) => unsafe { report(error, size, "the plugin host failed") },
    }
}

/// A clap-preset: URI with its spaces as %20 (Oscairn's encoding keeps them; its decoding reads %20 back). zynthian
/// reads a `#PRS> URI (NAME)` line's URI up to its first space, as an LV2 URI never has one.
pub fn uri_without_spaces(uri: &str) -> String {
    uri.replace(' ', "%20")
}

/// # Safety
/// A live plugin or NULL, `bases` NUL-terminated or NULL; main thread.
#[no_mangle]
pub unsafe extern "C" fn clapjack_preset_count(plugin: *mut ClapjackPluginImpl, bases: *const c_char) -> u32 {
    guard(0, || {
        // SAFETY: the caller's.
        let (Some(p), bases) = (unsafe { plugin.as_ref() }, unsafe { arg(bases) }) else { return 0 };
        let Ok(mut cached) = p.plugin_presets.lock() else { return 0 };
        // In URI order: a plugin may list them in another order each time (Surge XT does)
        let theirs = cached
            .get_or_insert_with(|| {
                let mut list: Vec<_> = p.instance.presets().into_iter().map(|(uri, name)| (uri_without_spaces(&uri), name)).collect();
                list.sort();
                list
            })
            .clone();
        let dirs: Vec<PathBuf> = bases.split(':').filter(|b| !b.is_empty()).map(PathBuf::from).collect();
        let ours = presets::scan(&dirs, &p.id.to_string_lossy());
        let c = |s: String| CString::new(s.replace('\0', "")).unwrap_or_default();
        let list: Vec<(CString, CString)> = theirs.into_iter().chain(ours).map(|(u, n)| (c(u), c(n))).collect();
        let n = list.len() as u32;
        if let Ok(mut listed) = p.listed.lock() {
            *listed = list;
        }
        n
    })
}

/// # Safety
/// A live plugin or NULL, `uri` `uri_size` and `name` `name_size` bytes or NULL; main thread.
#[no_mangle]
pub unsafe extern "C" fn clapjack_preset(plugin: *const ClapjackPluginImpl, index: u32, uri: *mut c_char, uri_size: usize, name: *mut c_char, name_size: usize) -> bool {
    guard(false, || {
        // SAFETY: the caller's.
        let Some(p) = (unsafe { plugin.as_ref() }) else { return false };
        let Ok(listed) = p.listed.lock() else { return false };
        let Some((u, n)) = listed.get(index as usize) else { return false };
        // SAFETY: the caller's buffers.
        unsafe {
            copy_out(u.to_bytes(), uri, uri_size);
            copy_out(n.to_bytes(), name, name_size);
        }
        true
    })
}

/// # Safety
/// A live plugin or NULL, `uri` NUL-terminated, `error` `size` bytes or NULL; main thread.
#[no_mangle]
pub unsafe extern "C" fn clapjack_load_preset(plugin: *mut ClapjackPluginImpl, uri: *const c_char, error: *mut c_char, size: usize) -> bool {
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the caller's.
        let (Some(p), uri) = (unsafe { plugin.as_ref() }, unsafe { arg(uri) }) else { return Err("no plugin".to_owned()) };
        match presets::uri_dir(uri) {
            Some(dir) => p.instance.load_state(&dir.to_string_lossy()).map_err(|f| f.message),
            None => p.instance.load_preset(uri).map_err(|f| f.message),
        }
    }));
    match result {
        Ok(Ok(())) => true,
        // SAFETY: the caller's buffer.
        Ok(Err(why)) => unsafe { report(error, size, &why) },
        Err(_) => unsafe { report(error, size, "the plugin host failed") },
    }
}

/// # Safety
/// A live plugin or NULL, `id` and `value` writable; main thread.
#[no_mangle]
pub unsafe extern "C" fn clapjack_pop_param(plugin: *mut ClapjackPluginImpl, id: *mut u32, value: *mut f64) -> bool {
    guard(false, || {
        // SAFETY: the caller's.
        let (Some(p), Some(id), Some(value)) = (unsafe { plugin.as_ref() }, unsafe { id.as_mut() }, unsafe { value.as_mut() }) else { return false };
        while let Some(e) = p.instance.pop_output() {
            if let Some(change) = from_event(&e).filter(|c| c.kind == CLAPJACK_PARAM_VALUE) {
                *id = change.id;
                *value = change.value;
                return true;
            }
        }
        false
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    #[test]
    fn preset_uris_have_no_spaces() {
        assert_eq!(super::uri_without_spaces("clap-preset:0:/a b/c d.fxp#"), "clap-preset:0:/a%20b/c%20d.fxp#");
    }

    use super::*;

    #[test]
    fn midi_in_is_the_clap_midi_event_at_its_frame() {
        let e = to_event(&ClapjackEvent { frame: 7, kind: CLAPJACK_MIDI, size: 3, data: [0x91, 60, 100, 0], ..Default::default() }).unwrap();
        let m: clap_event_midi = e.get();
        assert_eq!((e.header().type_, e.header().time, m.data), (CLAP_EVENT_MIDI, 7, [0x91, 60, 100]));
        assert!(to_event(&ClapjackEvent { kind: CLAPJACK_MIDI, size: 0, ..Default::default() }).is_none(), "no bytes");
        assert!(to_event(&ClapjackEvent { kind: CLAPJACK_MIDI, size: 4, ..Default::default() }).is_none(), "longer than a short message");
    }

    #[test]
    fn parameter_values_and_offsets_are_clap_events_for_every_note() {
        let v = to_event(&ClapjackEvent { frame: 3, kind: CLAPJACK_PARAM_VALUE, id: 9, value: 0.25, ..Default::default() }).unwrap();
        let p: clap_event_param_value = v.get();
        assert_eq!((v.header().type_, v.header().time, p.param_id, p.value, p.note_id, p.key), (CLAP_EVENT_PARAM_VALUE, 3, 9, 0.25, -1, -1));
        let m = to_event(&ClapjackEvent { kind: CLAPJACK_PARAM_MOD, id: 2, value: -0.5, ..Default::default() }).unwrap();
        let p: clap_event_param_mod = m.get();
        assert_eq!((m.header().type_, p.amount), (CLAP_EVENT_PARAM_MOD, -0.5));
        assert!(to_event(&ClapjackEvent { kind: CLAPJACK_PARAM_VALUE, value: f64::NAN, ..Default::default() }).is_none());
        assert!(to_event(&ClapjackEvent { kind: 99, ..Default::default() }).is_none());
    }

    #[test]
    fn notes_out_are_midi_and_a_soft_note_on_stays_a_note_on() {
        let note = |kind, velocity| {
            Event::from(&clap_event_note {
                header: clap_event_header { size: size_of::<clap_event_note>() as u32, time: 5, space_id: CLAP_CORE_EVENT_SPACE_ID, type_: kind, flags: 0 },
                note_id: -1,
                port_index: 0,
                channel: 2,
                key: 64,
                velocity,
            })
        };
        assert_eq!(from_event(&note(CLAP_EVENT_NOTE_ON, 1.0)).unwrap().data, [0x92, 64, 127, 0]);
        assert_eq!(from_event(&note(CLAP_EVENT_NOTE_ON, 0.001)).unwrap().data[2], 1, "velocity 0 would be a note-off");
        assert_eq!(from_event(&note(CLAP_EVENT_NOTE_OFF, 0.0)).unwrap().data, [0x82, 64, 0, 0]);
        assert_eq!(from_event(&note(CLAP_EVENT_NOTE_ON, 1.0)).unwrap().frame, 5);
    }

    #[test]
    fn the_transport_is_clap_beat_time() {
        let t = to_transport(&ClapjackTransport { valid: true, playing: true, tempo: 120.0, beat: 2.5, bar_start: 0.0, bar: 0, numerator: 4, denominator: 4 });
        assert_eq!(t.song_pos_beats, (2.5 * CLAP_BEATTIME_FACTOR as f64) as i64);
        assert_eq!(t.flags & CLAP_TRANSPORT_IS_PLAYING, CLAP_TRANSPORT_IS_PLAYING);
        assert_eq!((t.tempo, t.tsig_num, t.tsig_denom), (120.0, 4, 4));
        let stopped = to_transport(&ClapjackTransport { valid: true, ..Default::default() });
        assert_eq!(stopped.flags & (CLAP_TRANSPORT_IS_PLAYING | CLAP_TRANSPORT_HAS_TEMPO | CLAP_TRANSPORT_HAS_TIME_SIGNATURE), 0);
    }

    #[test]
    fn a_missing_plugin_is_refused_with_a_reason() {
        let mut error = [0 as c_char; 256];
        // SAFETY: our strings and buffer.
        let p = unsafe { clapjack_load(c"/nonexistent/x.clap".as_ptr(), std::ptr::null(), 48000.0, 256, error.as_mut_ptr(), error.len()) };
        assert!(p.is_null());
        // SAFETY: NUL-terminated by clapjack_load.
        let why = unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy().into_owned();
        assert!(!why.is_empty(), "a reason");
    }
}
