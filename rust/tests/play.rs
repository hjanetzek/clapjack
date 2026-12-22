// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Real plugins through the C interface: loaded on this (the main) thread, played on an audio thread of their own.
//! The plugins: CLAPJACK_TEST_PLUGINS (paths, `:`-separated), else the system's Kars (DPF), OneTrick KEYS and OB-Xf
//! where installed (Arch: dpf-plugins-clap, ot-keys-clap, ob-xf-clap). None at all fails the test.

use std::ffi::{CStr, CString};

use clapjack_host::*;

const RATE: f64 = 48000.0;
const FRAMES: u32 = 256;

fn plugins() -> Vec<String> {
    if let Ok(list) = std::env::var("CLAPJACK_TEST_PLUGINS") {
        return list.split(':').filter(|p| !p.is_empty()).map(str::to_owned).collect();
    }
    ["/usr/lib/clap/Kars.clap", "/usr/lib/clap/OneTrick KEYS.clap", "/usr/lib/clap/OB-Xf.clap"]
        .iter()
        .filter(|p| std::path::Path::new(p).exists())
        .map(|p| (*p).to_owned())
        .collect()
}

/// The plugin, for the audio thread.
struct Shared(*mut ClapjackPluginImpl);
// SAFETY: the audio thread calls only clapjack_process and clapjack_output_events, as the interface allows.
unsafe impl Send for Shared {}

/// Play a note for `blocks` blocks on an audio thread; the loudest sample, and the output MIDI events seen.
fn play(plugin: *mut ClapjackPluginImpl, channels: u32, blocks: u32) -> (f32, usize) {
    let shared = Shared(plugin);
    std::thread::spawn(move || {
        let shared = shared;
        let p = shared.0;
        let mut buffers = vec![vec![0.0f32; FRAMES as usize]; channels as usize];
        let mut peak = 0.0f32;
        let mut midi_out = 0;
        let mut out = [ClapjackEvent::default(); 64];
        for block in 0..blocks {
            let events: Vec<ClapjackEvent> = match block {
                0 => vec![ClapjackEvent { frame: 0, kind: 1, size: 3, data: [0x90, 60, 100, 0], ..Default::default() }],
                b if b == blocks / 2 => vec![ClapjackEvent { frame: 10, kind: 1, size: 3, data: [0x80, 60, 0, 0], ..Default::default() }],
                _ => Vec::new(),
            };
            let outputs: Vec<*mut f32> = buffers.iter_mut().map(|b| b.as_mut_ptr()).collect();
            let transport = ClapjackTransport { valid: true, playing: true, tempo: 120.0, numerator: 4, denominator: 4, ..Default::default() };
            // SAFETY: our buffers of FRAMES samples, our events and transport, this one audio thread.
            let ok = unsafe { clapjack_process(p, std::ptr::null(), 0, outputs.as_ptr(), channels, FRAMES, events.as_ptr(), events.len() as u32, &transport) };
            assert!(ok, "block {block} processed");
            // SAFETY: after the block, on its thread.
            midi_out += unsafe { clapjack_output_events(p, out.as_mut_ptr(), out.len() as u32) } as usize;
            for b in &buffers {
                peak = b.iter().fold(peak, |m, s| m.max(s.abs()));
                assert!(b.iter().all(|s| s.is_finite()), "finite samples");
            }
        }
        (peak, midi_out)
    })
    .join()
    .expect("the audio thread")
}

#[test]
fn real_plugins_load_describe_themselves_and_sound_a_note() {
    let list = plugins();
    assert!(!list.is_empty(), "no test plugin: install dpf-plugins-clap, ot-keys-clap or ob-xf-clap, or set CLAPJACK_TEST_PLUGINS");
    for path in list {
        let c_path = CString::new(path.clone()).unwrap();
        let mut error = [0 as std::ffi::c_char; 512];
        // SAFETY: our strings and buffer.
        let p = unsafe { clapjack_load(c_path.as_ptr(), std::ptr::null(), RATE, FRAMES, error.as_mut_ptr(), error.len()) };
        // SAFETY: NUL-terminated by clapjack_load.
        assert!(!p.is_null(), "{path}: {}", unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy());
        // SAFETY: a live plugin; the strings live until the free.
        let (name, outputs, notes, params) =
            unsafe { (CStr::from_ptr(clapjack_name(p)).to_string_lossy().into_owned(), clapjack_audio_ports(p, false), clapjack_note_ports(p, true), clapjack_param_count(p)) };
        assert!(!name.is_empty(), "{path}: a name");
        assert!(outputs >= 1 && notes >= 1, "{path}: an instrument ({outputs} audio outputs, {notes} note inputs)");
        // SAFETY: a live plugin.
        let channels: u32 = (0..outputs).map(|i| unsafe { clapjack_audio_port_channels(p, false, i) }).sum();
        let mut info: ClapjackParam = unsafe { std::mem::zeroed() };
        for i in 0..params {
            // SAFETY: a live plugin, our struct.
            assert!(unsafe { clapjack_param_info(p, i, &mut info) }, "{path}: parameter {i}");
            assert!(info.minimum <= info.default_value && info.default_value <= info.maximum, "{path}: parameter {i}'s default in its range");
        }
        // SAFETY: a live plugin, the main thread.
        unsafe { clapjack_service(p) };
        let (peak, _) = play(p, channels, 64);
        eprintln!("{path}: {name}, {outputs} audio outputs ({channels} channels), {params} parameters, peak {peak:.3}");
        assert!(peak > 1e-4, "{path}: the note sounds (peak {peak})");
        // SAFETY: made above, no process call running.
        unsafe { clapjack_free(p) };
    }
}
