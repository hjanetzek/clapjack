// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The audio thread allocates nothing: clapjack_process and clapjack_output_events, with their events (MIDI, MPE,
//! parameter values) and the transport, counted by a counting allocator on this thread only (as Oscairn's LFO test).
//! - clapjack's own layer, around a stand-in plugin (Oscairn's Instance::stand_in, nothing loaded): runs anywhere;
//! - the MPE translation of a port that prefers CLAP notes (mpe.rs), on its own;
//! - the thread pool's requests (pool.rs: the job lives on the requesting thread's stack);
//! - the whole path with real plugins (play.rs's: CLAPJACK_TEST_PLUGINS, else Kars, OneTrick KEYS and OB-Xf where
//!   installed; none: skipped, said so). A plugin's own allocations in its process() count too: a failure names it.
//!
//! Each starts counting after a few blocks: a plugin (or the host) may allocate on its first ones.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ffi::{CStr, CString};

use clapjack_host::mpe::{Mode, NoteIn};
use clapjack_host::*;
use oscairn_clap_host::event::Event;
use oscairn_clap_host::{Descriptor, Instance, Parameter, Port, StandInPlugin};

struct Counting;
thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<u32> = const { Cell::new(0) };
}
// SAFETY: System's allocator with a thread-local count beside it.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.with(Cell::get) {
            ALLOCATIONS.with(|n| n.set(n.get() + 1));
        }
        // SAFETY: the caller's layout.
        unsafe { System.alloc(layout) }
    }
    unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if COUNTING.with(Cell::get) {
            ALLOCATIONS.with(|n| n.set(n.get() + 1));
        }
        // SAFETY: the caller's pointer and layout.
        unsafe { System.realloc(p, layout, size) }
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        // SAFETY: the caller's pointer, from alloc.
        unsafe { System.dealloc(p, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The allocations `f` makes on this thread
fn counted(f: impl FnOnce()) -> u32 {
    ALLOCATIONS.with(|n| n.set(0));
    COUNTING.with(|c| c.set(true));
    f();
    COUNTING.with(|c| c.set(false));
    ALLOCATIONS.with(Cell::get)
}

const RATE: f64 = 48000.0;
const FRAMES: u32 = 256;

fn midi(frame: u32, bytes: [u8; 3], size: u32) -> ClapjackEvent {
    ClapjackEvent { frame, kind: 1, size, data: [bytes[0], bytes[1], bytes[2], 0], ..Default::default() }
}

/// A block's events: MPE's configuration, notes on member channels, their bends and pressure, note ring notes, a
/// master bend, a controller, parameter values, all notes off; the same each block
fn block_events() -> Vec<ClapjackEvent> {
    let mut e = vec![midi(0, [0xb0, 101, 0], 3), midi(0, [0xb0, 100, 6], 3), midi(0, [0xb0, 6, 15], 3)];
    for (i, ch) in (1u8..9).enumerate() {
        let f = 8 + i as u32 * 16;
        e.push(midi(f, [0x90 | ch, 60 + ch, 100], 3));
        e.push(midi(f + 1, [0xe0 | ch, 0, 0x50], 3));
        e.push(midi(f + 2, [0xd0 | ch, 90, 0], 2));
    }
    // Two notes of the note ring on one key, under zynthian's ids (kind 4), and their note offs
    for (f, status, id) in [(100, 0x90, 1 << 28 | 7), (101, 0x90, 2 << 28 | 8), (140, 0x80, 1 << 28 | 7), (141, 0x80, 2 << 28 | 8)] {
        e.push(ClapjackEvent { frame: f, kind: 4, id, size: 3, data: [status, 40, 100, 0], ..Default::default() });
        if status == 0x90 {
            // Its expressions (kind 5: tuning, pressure, brightness) and a per-note modulation (kind 6)
            for x in 0..3u8 {
                e.push(ClapjackEvent { frame: f, kind: 5, id, data: [x, 0, 0, 0], value: 0.5, ..Default::default() });
            }
            e.push(ClapjackEvent { frame: f, kind: 6, id, data: 1026u32.to_ne_bytes(), value: -0.25, ..Default::default() });
        }
    }
    e.push(midi(150, [0xe0, 0x7f, 0x7f], 3));
    e.push(midi(160, [0xb0, 1, 64], 3));
    for p in 0..3u32 {
        e.push(ClapjackEvent { frame: 170 + p, kind: 2, id: p, value: 0.25, ..Default::default() });
    }
    for (i, ch) in (1u8..9).enumerate() {
        e.push(midi(200 + i as u32, [0x80 | ch, 60 + ch, 0], 3));
    }
    e.push(midi(250, [0xb0, 123, 0], 3));
    e
}

/// Blocks of block_events() through clapjack_process and clapjack_output_events, `warm` of them first, uncounted;
/// the allocations of the rest
fn run(p: *mut ClapjackPluginImpl, ins: u32, outs: u32, warm: u32, blocks: u32) -> u32 {
    let events = block_events();
    let mut inputs = vec![vec![0.0f32; FRAMES as usize]; ins as usize];
    let mut outputs = vec![vec![0.0f32; FRAMES as usize]; outs as usize];
    let in_ptrs: Vec<*const f32> = inputs.iter_mut().map(|b| b.as_ptr()).collect();
    let out_ptrs: Vec<*mut f32> = outputs.iter_mut().map(|b| b.as_mut_ptr()).collect();
    let mut out = [ClapjackEvent::default(); 256];
    let transport = ClapjackTransport { valid: true, playing: true, tempo: 120.0, numerator: 4, denominator: 4, ..Default::default() };
    let mut block = || {
        // SAFETY: our buffers of FRAMES samples, our events and transport, this one audio thread.
        let ok = unsafe { clapjack_process(p, in_ptrs.as_ptr(), ins, out_ptrs.as_ptr(), outs, FRAMES, events.as_ptr(), events.len() as u32, &transport) };
        assert!(ok, "a block processed");
        // SAFETY: after the block, on its thread.
        unsafe { clapjack_output_events(p, out.as_mut_ptr(), out.len() as u32) };
    };
    for _ in 0..warm {
        block();
    }
    counted(|| {
        for _ in 0..blocks {
            block();
        }
    })
}

fn stand_in() -> *mut ClapjackPluginImpl {
    let port = |id| Port { id, name: CString::new("main").unwrap(), channels: 2, flags: 0 };
    let param = |id: u32| Parameter {
        id,
        name: CString::new(format!("p{id}")).unwrap(),
        module: CString::default(),
        minimum: 0.0,
        maximum: 1.0,
        default_value: 0.5,
        flags: 0,
        widget: 0,
        priority: 0,
        range_high: 0,
        group: 0,
        role: 0,
        view: 0,
        field: 0,
        index: 0,
        algorithms: Vec::new(),
        seconds: Vec::new(),
    };
    let instance = Instance::stand_in(StandInPlugin {
        descriptor: Descriptor { id: CString::new("test.stand-in").unwrap(), ..Default::default() },
        inputs: vec![port(0)],
        outputs: vec![port(1)],
        note_inputs: 1,
        note_outputs: 0,
        parameters: (0..3).map(param).collect(),
        reason: "a test".into(),
    });
    Box::into_raw(Box::new(ClapjackPluginImpl::from_instance(instance, RATE, FRAMES)))
}

#[test]
fn clapjacks_layer_allocates_nothing() {
    let p = stand_in();
    let n = run(p, 2, 2, 4, 100);
    // SAFETY: made above, freed once.
    unsafe { clapjack_free(p) };
    assert_eq!(n, 0, "allocations in 100 blocks of clapjack_process and clapjack_output_events");
}

#[test]
fn the_mpe_translation_allocates_nothing() {
    let mut notes = NoteIn::new(Mode::Clap { also_midi: false }, RATE);
    let mut sink = vec![Event::default(); 1024];
    let messages: Vec<[u8; 3]> = block_events().iter().filter(|e| e.kind == 1).map(|e| [e.data[0], e.data[1], e.data[2]]).collect();
    let sizes: Vec<usize> = block_events().iter().filter(|e| e.kind == 1).map(|e| e.size as usize).collect();
    let n = counted(|| {
        for _ in 0..100 {
            notes.begin_block();
            let mut used = 0;
            for (m, &size) in messages.iter().zip(&sizes) {
                notes.midi(0, &m[..size], 0, &mut |e| {
                    if used == sink.len() {
                        return false;
                    }
                    sink[used] = e;
                    used += 1;
                    true
                });
            }
            notes.end_block(FRAMES, &sink[..0]);
        }
    });
    assert_eq!(n, 0, "allocations in 100 blocks of MPE translation");
}

#[test]
fn the_thread_pool_allocates_nothing() {
    use clapjack_host::pool::Pool;
    use oscairn_clap_host::TaskRunner;
    let pool = Pool::new(3);
    let sum = std::sync::atomic::AtomicU64::new(0);
    let task = |i: u32| {
        sum.fetch_add(u64::from(i), std::sync::atomic::Ordering::Relaxed);
    };
    pool.run(16, &task); // the helpers take their scheduling at their first task
    let n = counted(|| {
        for _ in 0..200 {
            assert!(pool.run(16, &task));
        }
    });
    assert_eq!(n, 0, "allocations in 200 requests of 16 tasks");
}

#[test]
fn real_plugins_allocate_nothing_in_steady_blocks() {
    let list: Vec<String> = match std::env::var("CLAPJACK_TEST_PLUGINS") {
        Ok(l) => l.split(':').filter(|p| !p.is_empty()).map(str::to_owned).collect(),
        Err(_) => ["/usr/lib/clap/Kars.clap", "/usr/lib/clap/OneTrick KEYS.clap", "/usr/lib/clap/OB-Xf.clap"]
            .iter()
            .filter(|p| std::path::Path::new(p).exists())
            .map(|p| (*p).to_owned())
            .collect(),
    };
    if list.is_empty() {
        eprintln!("skip: no test plugin (install dpf-plugins-clap, ot-keys-clap or ob-xf-clap, or set CLAPJACK_TEST_PLUGINS)");
        return;
    }
    let mut failed = Vec::new();
    for path in list {
        let c_path = CString::new(path.clone()).unwrap();
        let mut error = [0 as std::ffi::c_char; 512];
        // SAFETY: our strings and buffer.
        let p = unsafe { clapjack_load(c_path.as_ptr(), std::ptr::null(), RATE, FRAMES, error.as_mut_ptr(), error.len()) };
        // SAFETY: NUL-terminated by clapjack_load.
        assert!(!p.is_null(), "{path}: {}", unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy());
        // SAFETY: a live plugin.
        let (ins, outs) = unsafe { (count(p, true), count(p, false)) };
        let n = run(p, ins, outs, 32, 200);
        // SAFETY: made above, freed once.
        unsafe { clapjack_free(p) };
        eprintln!("{path}: {n} allocations in 200 blocks");
        if n != 0 {
            failed.push(format!("{path}: {n}"));
        }
    }
    assert!(failed.is_empty(), "allocations on the audio thread (the host's or the plugin's own): {failed:?}");
}

/// A plugin's audio channels of a direction
unsafe fn count(p: *mut ClapjackPluginImpl, input: bool) -> u32 {
    // SAFETY: the caller's live plugin.
    unsafe { (0..clapjack_audio_ports(p, input)).map(|i| clapjack_audio_port_channels(p, input, i)).sum() }
}
