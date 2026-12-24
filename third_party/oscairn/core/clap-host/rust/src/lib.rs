// SPDX-License-Identifier: AGPL-3.0-or-later
//! The CLAP host in Rust: core/plugin-host/src/clap_host.h's rust_clap_* functions, with the behavior of the C++ host
//! it replaced (kick::clap::Host, deleted), which core/engine/tests/clap_host_rust.cpp replays from recorded vectors.

#[rustfmt::skip] // generated (core/engine/rust/bindgen), checked by clap_host_h_unchanged
mod bindings;
pub mod discovery;
pub mod event;
mod host;
mod instance;
pub mod isolated;
mod library;
pub mod plugin_discovery;
pub mod services;
mod more;
mod queue;
/// StateFiles.h's bundle, published whole, and std::filesystem's error text, for the control layer's saves too.
pub mod state;
mod window;

use bindings::*;
pub use host::{resolve_store_asset, resolve_store_asset_hashed, set_task_runner, Descriptor, Editor, Failure, TaskRunner, Host, Parameter, Port, TransportWatch, MAX_AUDIO_CHANNELS};
pub use more::FeedValues;
pub use instance::{general, note_plugin_load, plugin_instances_loaded, precise, preset_uri, Instance, StandInPlugin, Statistics};
/// For Rust callers of Instance: the asset table a plugin resolves through, and the failure kind that is a bad argument.
pub use bindings::{oscairn_clap_assets, oscairn_clap_statistics, OSCAIRN_CLAP_INVALID_ARGUMENT as INVALID_ARGUMENT};
/// The window events of a process with no event loop of its own, on its main thread (kick::clap::runWindowEvents).
pub use window::run_events as run_window_events;
pub use window::{set_provider as set_window_provider, Provider as WindowProvider};
use host::*;
use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr::null_mut;
use std::sync::atomic::Ordering::*;

thread_local!(static FAILURE: RefCell<(c_int, CString)> = RefCell::new((0, CString::default())));
fn failed<T>(message: String, result: T) -> T {
    fail_with(host::Failure::runtime(message), result)
}
fn fail_with<T>(f: host::Failure, result: T) -> T {
    let message = CString::new(f.message).unwrap_or_default();
    FAILURE.with(|slot| *slot.borrow_mut() = (f.kind as c_int, message));
    result
}
/// A feed of oscairn.widget-data as the C interfaces give it (rust_clap_widget_feed): 0 none, 1 its revision alone, 2 its
/// numbers too.
///
/// # Safety
/// revision and count are writable, values holds OSCAIRN_WIDGET_DATA_MAX_LENGTH floats.
pub unsafe fn feed_out(feed: Option<FeedValues>, revision: *mut u32, values: *mut f32, count: *mut u32) -> c_int {
    let Some((r, v)) = feed else { return 0 };
    // SAFETY: the caller's.
    unsafe { *revision = r };
    let Some(v) = v else { return 1 };
    let n = v.len().min(oscairn_clap_sys::OSCAIRN_WIDGET_DATA_MAX_LENGTH as usize);
    // SAFETY: the caller's; n is at most what values holds.
    unsafe {
        std::ptr::copy_nonoverlapping(v.as_ptr(), values, n);
        *count = n as u32;
    }
    2
}
/// A C string argument as Rust's (NUL-free by C's own terms).
unsafe fn arg<'a>(p: *const c_char) -> &'a str {
    // SAFETY: the caller's NUL-terminated string.
    unsafe { CStr::from_ptr(p) }.to_str().unwrap_or_default()
}

/// What loading a CLAP plugin in this process did (clap_host_cpp.cpp's cpp_clap_new): its host, else why not.
fn load_plugin(path: String, id: &CStr, rate: f64, frames: u32, offline: bool, memory_room: u64, assets: Option<oscairn_clap_assets>) -> Result<H, host::Failure> {
    let scan = discovery::inspect(std::path::Path::new(&path), false, None);
    let wanted = id.to_string_lossy();
    let Some(found) = scan.plugins.into_iter().find(|p| wanted.is_empty() || p.id == wanted) else {
        let why = scan.failures.into_iter().next().map_or_else(|| format!("No matching CLAP plugin in {path}"), |f| f.message);
        return Err(host::Failure::runtime(why));
    };
    let found = CString::new(found.id).unwrap_or_default();
    // A new host on this thread, its main one.
    let host = Host::create();
    host.memory_room.set(memory_room);
    host.offline.set(offline);
    host.assets.set(assets);
    if !load(host, &path, &found, rate, frames) {
        let message = format!("Cannot load {}: {}", found.to_string_lossy(), host.message.with(|m| m.clone()));
        // SAFETY: Host::create's, closed, reached by nothing now.
        drop(unsafe { Box::from_raw(host.ptr()) });
        return Err(host::Failure::runtime(message));
    }
    host.memory_room.set(0);
    lock_audio_layout(&host);
    // The first service (the plugin's init callback, its parameter flush) holds the gate; run it before any audio
    // thread can see the plugin, or its first block is refused as a control silence.
    service(host);
    Ok(host)
}
/// rust_clap_free: the plugin closed and its host freed, on its main thread.
fn free(s: H) {
    let gate = host::Gate::new(&s.gate);
    close(s);
    drop(gate);
    // SAFETY: Host::create's, its last use.
    drop(unsafe { Box::from_raw(s.ptr()) });
}
/// Host::load.
fn load(s: H, path: &str, id: &CStr, rate: f64, frames: u32) -> bool {
    if !main(&s) {
        return false;
    }
    let gate = host::Gate::new(&s.gate);
    close(s);
    s.message.with(String::clear);
    match host::load(s, path, id, rate, frames) {
        Ok(()) => return true,
        Err(e) => s.message.set(e),
    }
    close(s);
    drop(gate);
    s.failed.store(true, SeqCst);
    false
}
/// clap_host.h's functions, one table: `fn` takes a live host first (made an H here), `raw fn` its arguments as given.
macro_rules! exports {
    () => {};
    (fn $name:ident($h:ident $(, $a:ident: $t:ty)*) -> $r:ty $body:block $($rest:tt)*) => {
        /// # Safety
        /// host is a live rust_clap_new host, on the thread clap_host.h names for this call; pointers as it says.
        #[no_mangle]
        pub unsafe extern "C" fn $name($h: *mut Host $(, $a: $t)*) -> $r {
            // SAFETY: the caller's.
            let $h = unsafe { H::new($h) };
            $body
        }
        exports!($($rest)*);
    };
    (raw fn $name:ident($($a:ident: $t:ty),*) -> $r:ty $body:block $($rest:tt)*) => {
        /// # Safety
        /// The arguments as clap_host.h says.
        #[no_mangle]
        pub unsafe extern "C" fn $name($($a: $t),*) -> $r $body
        exports!($($rest)*);
    };
}
exports! {
    raw fn rust_clap_error(kind: *mut c_int) -> *const c_char {
        FAILURE.with(|f| {
            let f = f.borrow();
            if !kind.is_null() {
                // SAFETY: the caller's.
                unsafe { *kind = f.0 };
            }
            f.1.as_ptr() // lives in this thread's slot until its next failure, as clap_host.h says
        })
    }
    raw fn rust_clap_new(path: *const c_char, id: *const c_char, rate: f64, frames: u32, offline: bool, memory_room: u64) -> *mut Host {
        // SAFETY: the caller's NUL-terminated strings.
        let (path, id) = unsafe { (CStr::from_ptr(path).to_string_lossy().into_owned(), CStr::from_ptr(id)) };
        load_plugin(path, id, rate, frames, offline, memory_room, None).map_or_else(|e| fail_with(e, null_mut()), H::ptr)
    }
    raw fn rust_clap_new_with_assets(path: *const c_char, id: *const c_char, rate: f64, frames: u32, offline: bool, memory_room: u64, assets: *const oscairn_clap_assets) -> *mut Host {
        // SAFETY: the caller's NUL-terminated strings and optional asset table (copied).
        let (path, id, assets) = unsafe { (CStr::from_ptr(path).to_string_lossy().into_owned(), CStr::from_ptr(id), assets.as_ref().copied()) };
        load_plugin(path, id, rate, frames, offline, memory_room, assets).map_or_else(|e| fail_with(e, null_mut()), H::ptr)
    }
    raw fn rust_clap_free(host: *mut Host) -> () {
        if host.is_null() {
            return;
        }
        // SAFETY: the caller's: rust_clap_new's, freed once, on its main thread.
        free(unsafe { H::new(host) });
    }
    // The rest, one by one: each the C++ reference's call (clap_host_cpp.cpp) on this host.
    fn rust_clap_revision(h) -> u64 { h.metadata_version.get() }
    fn rust_clap_note_input_ports(h) -> u32 { h.note_inputs.with(|v| v.len()) as u32 }
    fn rust_clap_note_output_ports(h) -> u32 { h.note_outputs.with(|v| v.len()) as u32 }
    fn rust_clap_uses_clap_notes(h, port: u32) -> bool {
        h.note_inputs.with(|v| v.get(port as usize).is_some_and(|p| p.supported_dialects & clap_sys::ext::note_ports::CLAP_NOTE_DIALECT_CLAP != 0))
    }
    fn rust_clap_takes_sysex(h) -> bool { h.note_inputs.with(|v| midi_port(v)) }
    fn rust_clap_emits_sysex(h) -> bool { h.note_outputs.with(|v| midi_port(v)) }
    fn rust_clap_supports_state(h) -> bool { supports_state(&h) }
    fn rust_clap_supports_sound_snapshot(h) -> bool { exclusive_state(&h) && supports_state(&h) }
    fn rust_clap_has_window(h) -> bool { !h.gui_api.get().is_null() }
    fn rust_clap_voice_budget(h) -> bool { !h.voice_budget.is_null() }
    fn rust_clap_honors_volume(h) -> bool { h.honors_volume.get() }
    fn rust_clap_service(h) -> bool { service(h); true }
    fn rust_clap_reset(h) -> bool { reset(h); true }
    fn rust_clap_reconfigure(h, rate: f64, frames: u32) -> bool {
        if reconfigure(h, rate, frames) { true } else { failed(h.message.with(|m| m.clone()), false) }
    }
    fn rust_clap_set_memory_room(h, bytes: u64) -> () { h.memory_room.set(bytes) }
    fn rust_clap_set_active_outputs(h, ports: u64) -> () { set_active_outputs(&h, ports) }
    fn rust_clap_set_assets(h, assets: *const oscairn_clap_assets) -> () {
        // SAFETY: the caller's: null or a table, copied.
        h.assets.set(unsafe { assets.as_ref() }.copied())
    }
    fn rust_clap_show_window(h, show: bool, title: *const c_char) -> bool {
        if !main(&h) { return failed(h.message.with(|m| m.clone()), false) }
        if !show { if !h.plugin.get().is_null() { destroy_gui(h) } return true }
        if h.plugin.get().is_null() || h.gui_api.get().is_null() { return failed("Plugin has no window here".into(), false) }
        // SAFETY: the caller's NUL-terminated title.
        match show_gui(h, unsafe { CStr::from_ptr(title) }) { Ok(()) => true, Err(e) => { destroy_gui(h); failed(e, false) } }
    }
    fn rust_clap_presets(h, each: Option<unsafe extern "C" fn(*mut c_void, *const oscairn_clap_preset)>, context: *mut c_void) -> bool {
        let Some(library) = h.library.with(|l| l.clone()) else { return true };
        if !main(&h) || library.entry.is_null() { return true }
        let id = h.info.with(|i| i.id.to_string_lossy().into_owned());
        // SAFETY: the library's initialized entry, alive as long as it.
        let index = discovery::index_presets(unsafe { &*library.entry }, std::slice::from_ref(&id), std::time::Duration::from_secs(10), h.assets.get().as_ref());
        let c = |s: &str| CString::new(s).unwrap_or_default();
        for p in index.presets.get(&id).into_iter().flatten() {
            let (name, location, key) = (c(&p.name), c(&p.location), c(&p.load_key));
            // SAFETY: the caller's callback, given values alive for the call.
            unsafe { each.unwrap()(context, &oscairn_clap_preset { name: name.as_ptr(), kind: p.kind, location: location.as_ptr(), load_key: key.as_ptr() }) }
        }
        true
    }
    fn rust_clap_declared_memory(h, memory: *mut oscairn_clap_sys::oscairn_memory_t) -> c_int {
        if h.plugin.get().is_null() || !h.has_declared.get() { return 0 }
        // SAFETY: the caller's.
        unsafe { *memory = h.declared.get() };
        1
    }
    fn rust_clap_effect_resources(h, resources: *mut oscairn_clap_sys::oscairn_effect_resources_t) -> c_int {
        let Some(p) = h.instance() else { return 0 };
        let e = p.ext::<oscairn_clap_sys::oscairn_plugin_effect_contexts_t>(oscairn_clap_sys::ids::OSCAIRN_EXT_EFFECT_CONTEXTS);
        c_int::from(e.and_then(|e| e.resources).is_some_and(|f| p.call(f, (resources,)))) // the caller's resources
    }
    fn rust_clap_parameter_value(h, id: u32) -> f64 {
        let i = param_index(&h, id);
        if i < h.param_info.with(|v| v.len()) { h.param_values.with(|v| f64::from_bits(v[i].load(Relaxed))) } else { 0.0 }
    }
    fn rust_clap_parameter_text(h, id: u32, value: f64, text: oscairn_clap_text, context: *mut c_void) -> bool {
        let t = parameter_text(&h, id, value);
        // SAFETY: the caller's callback, given bytes alive for the call.
        unsafe { text.unwrap()(context, t.as_ptr().cast(), t.len()) };
        true
    }
    fn rust_clap_set_parameter(h, id: u32, value: f64) -> bool { set_parameter(&h, id, value) }
    fn rust_clap_parameter_gesture(h, id: u32, begin: bool) -> bool { parameter_gesture(&h, id, begin) }
    fn rust_clap_parameter_reports(h) -> u64 { h.parameter_reports.load(Acquire) }
    fn rust_clap_value_rescans(h) -> u64 { h.value_rescans.load(Acquire) }
    fn rust_clap_send_event(h, e: *const event::Event) -> bool {
        // SAFETY: the caller's event.
        enqueue(&h, unsafe { &*e })
    }
    fn rust_clap_pop_output(h, e: *mut event::Event) -> bool {
        // SAFETY: the caller's.
        match pop_output(&h) { Some(x) => { unsafe { *e = x }; true } None => false }
    }
    fn rust_clap_output_event_drops(h) -> u64 { h.output_drops.load(SeqCst) }
    fn rust_clap_statistics(h, out: *mut oscairn_clap_statistics) -> () {
        let f = |a: &std::sync::atomic::AtomicU64| f64::from_bits(a.load(SeqCst));
        // SAFETY: plain old data, all zeros valid.
        let mut o: oscairn_clap_statistics = unsafe { std::mem::zeroed() };
        o.blocks = h.blocks.load(SeqCst);
        o.droppedEvents = h.dropped.load(SeqCst);
        o.processErrors = h.errors.load(SeqCst);
        o.lastMicroseconds = f(&h.last_us);
        o.maximumMicroseconds = f(&h.max_us);
        o.deadlineMisses = h.deadline_misses.load(SeqCst);
        o.controlSilences = h.control_silences.load(SeqCst);
        o.idleBlocks = h.idle_blocks.load(SeqCst);
        o.cpuMicroseconds = f(&h.total_us);
        // SAFETY: the caller's.
        unsafe { *out = o };
    }
    fn rust_clap_sound_context_capacity(h) -> u32 {
        h.sounds.get().map_or(0, |x| h.live().call(x.capacity, ()))
    }
    fn rust_clap_prepares_snapshots(h) -> bool { !h.sound_snapshots.is_null() }
    fn rust_clap_saves_sounds(h) -> bool { more::saves_sounds(&h) }
    fn rust_clap_rings_out(h) -> bool { h.ring_out_channels.get() != 0 }
    fn rust_clap_wants_events(h) -> u32 { wants_events(&h) }
    fn rust_clap_process(h, inputs: *const *const f32, ni: u32, outputs: *const *mut f32, no: u32, frames: u32,
                         events: *const event::Event, count: u32, transport: *const clap_sys::events::clap_event_transport) -> bool {
        // SAFETY: the caller's: its audio thread, buffers and events as clap_host.h says.
        unsafe { process(h, inputs, ni, outputs, no, frames, events, count, transport) }
    }
    fn rust_clap_output_events(h, count: *mut u32) -> *const event::Event {
        // SAFETY: the caller's.
        unsafe { *count = h.published_output_count.get() };
        h.block_output.with(|o| o.as_ptr())
    }
    fn rust_clap_panic(h) -> () { panic(&h) }
    fn rust_clap_asleep(h) -> bool { h.sleeping.load(SeqCst) }
    fn rust_clap_restful(h) -> bool { restful(&h) }
    fn rust_clap_rested(h, frames: u32, blocks: u32) -> () { rested(&h, frames, blocks) }
    fn rust_clap_mirror_wake(h, mirror: *mut std::sync::atomic::AtomicU32) -> () {
        // SAFETY: the caller's: the mirror outlives its setting.
        unsafe { mirror_wake(&h, mirror) }
    }
    fn rust_clap_was_reset(h) -> bool { h.reset_in_process.get() }
    fn rust_clap_set_voice_limits(h, limit: u32, contexts: *const oscairn_clap_sys::oscairn_voice_budget_context_t, count: u32) -> () {
        // SAFETY: the caller's: contexts holds count.
        unsafe { set_voice_limits(&h, limit, contexts, count) }
    }
    fn rust_clap_voice_report(h, cost: *mut f64, notes: *mut *const oscairn_clap_sys::oscairn_voice_budget_note_t, count: *mut u32) -> u32 {
        // SAFETY: the caller's.
        unsafe { voice_report(&h, &mut *cost, &mut *notes, &mut *count) }
    }
    fn rust_clap_importance_report(h, lists: *mut *const oscairn_clap_sys::oscairn_voice_budget_importance_t) -> u32 {
        // SAFETY: the caller's.
        unsafe { importance_report(&h, &mut *lists) }
    }
    // The descriptor, its lists, the ports and the parameters, one by one.
    fn rust_clap_describe(h, to: *const oscairn_clap_description) -> () {
        // SAFETY: the caller's description, its callbacks callable.
        let to = unsafe { &*to };
        let c = to.context;
        // The caller's callbacks copy what they are given and do not reach the host, so the fields are lent to them.
        // SAFETY: (each callback): the caller's, given values alive for the call.
        h.info.with(|d| unsafe {
            let descriptor = oscairn_clap_descriptor {
                path: d.path.as_ptr(),
                id: d.id.as_ptr(),
                name: d.name.as_ptr(),
                vendor: d.vendor.as_ptr(),
                version: d.version.as_ptr(),
                description: d.description.as_ptr(),
                preset_discovery: false, // as Host::load's describe leaves it
            };
            to.descriptor.unwrap()(c, &descriptor);
            for f in &d.features {
                to.feature.unwrap()(c, f.as_ptr());
            }
            for (number, name) in &d.lanes {
                to.lane.unwrap()(c, *number, name.as_ptr());
            }
        });
        for (input, ports) in [(true, &h.inputs), (false, &h.outputs)] {
            // SAFETY: as above.
            ports.with(|ports| unsafe {
                for p in ports {
                    let port = oscairn_clap_port { id: p.id, name: p.name.as_ptr(), channels: p.channels, flags: p.flags };
                    to.port.unwrap()(c, input, &port);
                }
            });
        }
        // SAFETY: as above.
        h.param_info.with(|params| unsafe {
            for p in params {
                let q = oscairn_clap_parameter {
                    id: p.id,
                    name: p.name.as_ptr(),
                    module: p.module.as_ptr(),
                    minimum: p.minimum,
                    maximum: p.maximum,
                    default_value: p.default_value,
                    flags: p.flags,
                    widget: p.widget,
                    priority: p.priority,
                    range_high: p.range_high,
                    group: p.group,
                    role: p.role,
                    view: p.view,
                    field: p.field,
                    index: p.index,
                    algorithms: p.algorithms.as_ptr(),
                    algorithm_count: p.algorithms.len() as u32,
                    seconds: p.seconds.as_ptr(),
                    second_count: p.seconds.len() as u32,
                };
                to.parameter.unwrap()(c, &q);
            }
        });
        // SAFETY: as above.
        h.info.with(|d| unsafe {
            for (id, parent, name) in &d.editor.tabs {
                to.tab.unwrap()(c, *id, *parent, name.as_ptr());
            }
            for (id, on, icons) in &d.editor.params {
                to.editor.unwrap()(c, *id, *on, icons.as_ptr(), icons.len() as u32);
            }
        });
    }
    // The control calls of the rest of the host (more.rs), each as clap_host_cpp.cpp's.
    fn rust_clap_save_state(h, directory: *const c_char) -> bool {
        // SAFETY: the caller's NUL-terminated path.
        more::save_state_files(h, unsafe { arg(directory) }).map_or_else(|e| fail_with(e, false), |()| true)
    }
    fn rust_clap_load_state(h, directory: *const c_char) -> bool {
        // SAFETY: as above.
        more::load_state_files(h, unsafe { arg(directory) }).map_or_else(|e| fail_with(e, false), |()| true)
    }
    fn rust_clap_load_preset(h, preset: *const oscairn_clap_preset) -> bool {
        // SAFETY: the caller's preset, its strings NUL-terminated.
        let (location, key, kind) = unsafe { let p = &*preset; (CStr::from_ptr(p.location), CStr::from_ptr(p.load_key), p.kind) };
        if more::load_preset(h, kind, location, key) { true } else { failed(h.message.with(|m| m.clone()), false) }
    }
    fn rust_clap_asset_dependencies(h, each: Option<unsafe extern "C" fn(*mut c_void, *const oscairn_clap_asset)>, context: *mut c_void) -> bool {
        let mut all = Vec::new();
        if let Err(e) = more::asset_dependencies(&h, |l, p, s, o| all.push((l.to_owned(), p.to_owned(), s.to_owned(), o))) { return fail_with(e, false) }
        // SAFETY: the caller's callback, given values alive for the call.
        for (l, p, s, o) in &all { unsafe { each.unwrap()(context, &oscairn_clap_asset { library: l.as_ptr(), path: p.as_ptr(), sha256: s.as_ptr(), optional: *o }) } }
        true
    }
    fn rust_clap_has_item_choice(h) -> bool { h.item_choice().is_some() }
    fn rust_clap_set_item(h, picker: *const c_char, type_: *const c_char, item: *const oscairn_clap_sys::oscairn_item_t) -> bool {
        // SAFETY: the caller's NUL-terminated strings and optional item.
        let (picker, type_, item) = unsafe { (arg(picker), arg(type_), item.as_ref()) };
        more::set_item(&h, picker, type_, item).map_or_else(|e| fail_with(e, false), |()| true)
    }
    fn rust_clap_get_item(h, picker: *const c_char, id: *mut c_char, sha256: *mut c_char) -> c_int {
        if id.is_null() || sha256.is_null() { return fail_with(crate::host::Failure::invalid("Null output buffer"), -1) }
        // SAFETY: the caller's NUL-terminated picker, and 65-byte writable id and sha256 buffers.
        let picker = unsafe { arg(picker) };
        match more::get_item(&h, picker) {
            Ok(Some((i, s))) => {
                let copy = |dst: *mut c_char, src: &str| {
                    let n = src.len().min(64);
                    // SAFETY: dst is a 65-byte writable buffer checked non-null above.
                    unsafe {
                        std::ptr::copy_nonoverlapping(src.as_ptr().cast::<c_char>(), dst, n);
                        *dst.add(n) = 0;
                    }
                };
                copy(id, &i);
                copy(sha256, &s);
                1
            }
            Ok(None) => 0,
            Err(e) => fail_with(e, -1),
        }
    }
    fn rust_clap_widget_feed(h, name: *const c_char, known: *const u32, revision: *mut u32, values: *mut f32, count: *mut u32) -> c_int {
        // SAFETY: the caller's NUL-terminated name, and its revision or null.
        let (name, known) = unsafe { (arg(name), known.as_ref().copied()) };
        let feed = more::widget_feed(&h, name, known);
        // SAFETY: the caller's revision, count and OSCAIRN_WIDGET_DATA_MAX_LENGTH floats.
        unsafe { feed_out(feed, revision, values, count) }
    }
    fn rust_clap_sound_contexts(h, each: Option<unsafe extern "C" fn(*mut c_void, *const oscairn_clap_sys::oscairn_sound_context_info_t)>, context: *mut c_void) -> bool {
        // SAFETY: as above.
        for c in more::sound_contexts(&h) { unsafe { each.unwrap()(context, &c) } }
        true
    }
    fn rust_clap_prepare_sound(h, name: *const c_char, parameters: *const oscairn_clap_sys::oscairn_sound_parameter_t, count: u32,
                               patch: *const c_char, library: *const c_char, directory: *const c_char, id: *mut u32) -> bool {
        // SAFETY: the caller's: count parameters, NUL-terminated strings, id writable.
        unsafe {
            let values = if count == 0 { &[][..] } else { std::slice::from_raw_parts(parameters, count as usize) };
            match more::prepare_sound(&h, arg(name), values, arg(patch), arg(library), arg(directory)) { Ok(x) => { *id = x; true } Err(e) => fail_with(e, false) }
        }
    }
    fn rust_clap_prepare_preset(h, name: *const c_char, preset: *const oscairn_clap_preset, id: *mut u32) -> bool {
        // SAFETY: the caller's: the preset and its strings, id writable.
        unsafe {
            let p = &*preset;
            match more::prepare_preset(&h, arg(name), p.kind, arg(p.location), arg(p.load_key)) { Ok(x) => { *id = x; true } Err(e) => fail_with(e, false) }
        }
    }
    fn rust_clap_select_sound(h, id: u32, channel: i16) -> c_int {
        more::select_sound(&h, id, channel).map_or_else(|e| fail_with(e, -1), c_int::from)
    }
    fn rust_clap_discard_sound(h, id: u32) -> c_int {
        more::discard_sound(&h, id).map_or_else(|e| fail_with(e, -1), c_int::from)
    }
    fn rust_clap_choke_retiring(h) -> c_int { c_int::from(more::choke_retiring(&h)) }
    fn rust_clap_prepare_snapshot(h, directory: *const c_char, ids: *mut u32) -> bool {
        // SAFETY: the caller's: the path, ids holds 16.
        unsafe { match more::prepare_snapshot_files(&h, arg(directory)) { Ok(x) => { std::ptr::copy_nonoverlapping(x.as_ptr(), ids, 16); true } Err(e) => fail_with(e, false) } }
    }
    fn rust_clap_save_sound(h, id: u32, directory: *const c_char) -> bool {
        // SAFETY: the caller's path.
        more::save_sound_files(h, id, unsafe { arg(directory) }).map_or_else(|e| fail_with(e, false), |()| true)
    }
    fn rust_clap_sound_values(h, id: u32, each: Option<unsafe extern "C" fn(*mut c_void, *const oscairn_clap_sys::oscairn_sound_parameter_t)>, context: *mut c_void) -> bool {
        // SAFETY: the caller's callback, given values alive for the call.
        for v in more::sound_values(&h, id) { unsafe { each.unwrap()(context, &v) } }
        true
    }
    // An effect context made from a loaded instance (cpp_clap_effect_context).
    fn rust_clap_effect_context(h) -> *mut Host {
        match more::effect_context(h) { Ok(context) => context.ptr(), Err(e) => fail_with(e, null_mut()) }
    }
}

/// kick::clap::runWindowEvents: the window events of a plugin worker or the engine, on its main thread.
#[no_mangle]
pub extern "C" fn rust_clap_run_window_events(descriptor: c_int, milliseconds: c_int) -> bool {
    window::run_events(descriptor, milliseconds)
}

#[cfg(test)]
mod tests {
    #[test]
    fn clap_host_h_unchanged() {
        // Carriage returns left out: a Windows checkout may end the header's lines with them.
        let fnv = |b: &[u8]| b.iter().filter(|&&b| b != b'\r').fold(0xcbf29ce484222325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3));
        let now = [fnv(include_bytes!("../../../plugin-host/src/clap_host.h"))];
        assert_eq!(now, crate::bindings::MADE_FROM, "clap_host.h changed: regenerate src/bindings.rs with core/engine/rust/bindgen");
    }
    /// The vendored oscairn-clap-sys was generated from oscairn-clap's headers as core/clap-ext holds them.
    #[test]
    fn extension_headers_unchanged() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../clap-ext/include/oscairn-clap");
        let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|x| x == "h")).collect();
        names.sort();
        let fnv = names.iter().flat_map(|p| std::fs::read(p).unwrap()).filter(|&b| b != b'\r').fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3));
        assert_eq!(
            fnv, 0x29c2_58a5_e6bd_ae0a,
            "core/clap-ext/include/oscairn-clap changed: re-vendor oscairn-clap-sys (vendor/README.md) and update this hash"
        );
    }
    /// The host's limits and event spaces are this crate's; Host.h, where the engine and the worker read them in C++,
    /// must say the same.
    #[test]
    fn host_h_limits_are_the_hosts() {
        let h = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../plugin-host/include/kick_clap/Host.h")).unwrap();
        let value = |name: &str| {
            let line = h.lines().find(|l| l.contains(&format!(" {name} = "))).unwrap_or_else(|| panic!("Host.h has no {name}"));
            line.split(" = ").nth(1).unwrap().split(';').next().unwrap().trim().to_owned()
        };
        use crate::{event::*, host::*};
        let ours = [
            ("maxEvents", MAX_EVENTS.to_string()),
            ("maxAudioChannels", MAX_AUDIO_CHANNELS.to_string()),
            ("maxBlockEvents", MAX_BLOCK_EVENTS.to_string()),
            ("maxProcessEvents", "2 * maxBlockEvents + 1 + 32".to_owned()),
            ("paramTargetSpace", PARAM_TARGET_SPACE.to_string()),
            ("beatSpace", BEAT_SPACE.to_string()),
            ("harmonySpace", HARMONY_SPACE.to_string()),
            ("maxStateBytes", "64 * 1024 * 1024".to_owned()),
            ("maxPatchBytes", "1024 * 1024".to_owned()),
            ("maxMessage", "64 * 1024".to_owned()),
            ("maxBlock", "256 * 1024".to_owned()),
        ];
        for (name, expected) in ours {
            assert_eq!(value(name), expected, "Host.h's {name}");
        }
        assert_eq!(MAX_PROCESS_EVENTS, 2 * MAX_BLOCK_EVENTS + 1 + 32);
        assert_eq!((crate::more::MAX_STATE_BYTES, crate::more::MAX_PATCH_BYTES, MAX_SYSEX, SYSEX_BLOCK), (64 << 20, 1 << 20, 64 << 10, 256 << 10));
    }
    /// The CLAP version the host announces is the vendored headers' (clap-sys 0.5.0's own is older).
    #[test]
    fn clap_version_is_the_headers() {
        let h = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../third_party/clap/include/clap/version.h")).unwrap();
        let v = |name: &str| h.lines().find_map(|l| l.strip_prefix(&format!("#define {name} "))).unwrap().trim().parse::<u32>().unwrap();
        let c = crate::host::CLAP_VERSION;
        assert_eq!((c.major, c.minor, c.revision), (v("CLAP_VERSION_MAJOR"), v("CLAP_VERSION_MINOR"), v("CLAP_VERSION_REVISION")));
    }
}
