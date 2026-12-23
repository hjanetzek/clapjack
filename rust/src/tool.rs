// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: AGPL-3.0-or-later

//! clapjack's command-line modes besides running a plugin, for a host such as zynthian's CLAP engine to build its
//! plugin list and caches from (it writes them; clapjack only prints), and the parameter description the running
//! process gives too (`params`). One JSON object per line.
//!
//! - `clapjack --scan [PATH ...]`: every CLAP plugin under the paths (default: CLAP_PATH, ~/.clap, /usr/lib/clap,
//!   /usr/local/lib/clap), each library inspected by a child process of its own (this program again, `--worker`),
//!   with a timeout, so a plugin that crashes or hangs costs its own line only: `{"error": …, "path": …}`.
//! - `clapjack --describe PATH.clap#ID`: the plugin's parameters, one line each, after a line about the plugin.
//! - `--worker FILE`, `--presets FILE`: the scan's helper (Oscairn's scan wire format on stdout). Internal.

use crate::json;
use oscairn_clap_host::discovery::{self, Plugin};
use oscairn_clap_host::{Instance, Parameter};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use clap_sys::ext::params::*;

/// How long one library may take to list its plugins, and to index its presets
const SCAN_TIMEOUT: Duration = Duration::from_secs(20);
/// Values of a stepped parameter labelled one by one, at most
const MAX_LABELS: f64 = 128.0;

/// The mode `args` asks for, run: its exit status; None when they ask for none (run a plugin)
pub fn main(args: &[String]) -> Option<i32> {
    let mode = args.get(1)?.as_str();
    match mode {
        "--scan" => Some(scan(&args[2..])),
        "--describe" if args.len() == 3 => Some(describe(&args[2])),
        "--worker" | "--presets" if args.len() == 3 => Some(helper(Path::new(&args[2]), mode == "--presets")),
        _ => None,
    }
}

fn helper(binary: &Path, presets: bool) -> i32 {
    let scan = discovery::inspect(binary, presets, None);
    let Ok(bytes) = discovery::encode(&scan) else { return 1 };
    let mut out = std::io::stdout().lock();
    if out.write_all(&bytes).and_then(|_| out.flush()).is_ok() {
        0
    } else {
        1
    }
}

fn scan(paths: &[String]) -> i32 {
    let roots: Vec<PathBuf> = if paths.is_empty() { discovery::default_search_paths() } else { paths.iter().map(PathBuf::from).collect() };
    let Ok(helper) = std::env::current_exe() else {
        println!("{}", json::object(&[("error", json::string("can't find this program to run the scan with")), ("path", json::string(""))]));
        return 1;
    };
    let result = discovery::scan(&roots, &helper, SCAN_TIMEOUT, None, ".clap", SCAN_TIMEOUT);
    let mut out = std::io::stdout().lock();
    for p in &result.plugins {
        let _ = writeln!(out, "{}", plugin_line(p));
    }
    for f in &result.failures {
        let _ = writeln!(out, "{}", json::object(&[("error", json::string(&f.message)), ("path", json::string(&f.path))]));
    }
    0
}

/// A scanned plugin: CLAP's description, zynthian's type and category from its features, the file's stamp
fn plugin_line(p: &Plugin) -> String {
    let (kind, category) = zynthian_type(&p.features);
    let meta = std::fs::metadata(&p.path).ok();
    let mtime = meta.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    json::object(&[
        ("id", json::string(&p.id)),
        ("name", json::string(&p.name)),
        ("vendor", json::string(&p.vendor)),
        ("version", json::string(&p.version)),
        ("description", json::string(&p.description)),
        ("features", json::array(p.features.iter().map(|f| json::string(f)))),
        ("type", json::string(kind)),
        ("category", json::string(category)),
        ("path", json::string(&p.path)),
        ("mtime", mtime.to_string()),
        ("size", meta.map_or(0, |m| m.len()).to_string()),
        ("presets", json::boolean(p.preset_discovery)),
    ])
}

/// zynthian's engine type and category (zynthian_lv2.py's EngineType and engine_categories) of CLAP features: the
/// main feature (instrument, audio-effect, note-effect, analyzer, note-detector) gives the type, the first sub-feature
/// that names a category the category ("Other" without one)
pub fn zynthian_type(features: &[String]) -> (&'static str, &'static str) {
    let has = |f: &str| features.iter().any(|x| x == f);
    let first = |table: &[(&[&str], &'static str)]| {
        table.iter().find(|(names, _)| names.iter().any(|n| has(n))).map_or("Other", |(_, c)| *c)
    };
    if has("instrument") {
        let cat = first(&[(&["sampler"], "Sampler"), (&["drum", "drum-machine"], "Percussion"), (&["piano"], "Piano"), (&["organ"], "Organ"), (&["synthesizer"], "Synth")]);
        ("MIDI Synth", cat)
    } else if has("audio-effect") || has("analyzer") {
        let cat = first(&[
            (&["analyzer"], "Analyzer"),
            (&["delay"], "Delay"),
            (&["reverb"], "Reverb"),
            (&["distortion"], "Distortion"),
            (&["compressor", "expander", "gate", "limiter", "transient-shaper"], "Dynamics"),
            (&["filter", "equalizer"], "Filter & EQ"),
            (&["chorus", "flanger", "phaser", "tremolo", "frequency-shifter", "glitch"], "Modulation"),
            (&["pitch-shifter", "pitch-correction"], "Pitch"),
            (&["surround", "ambisonic"], "Spatial"),
            (&["mixing", "mastering"], "Other"),
        ]);
        ("Audio Effect", cat)
    } else if has("note-effect") || has("note-detector") {
        ("MIDI Tool", "Other")
    } else {
        ("Audio Effect", "Other")
    }
}

extern "C" {
    fn dup(fd: i32) -> i32;
    fn dup2(from: i32, to: i32) -> i32;
}

/// This process's stdout for clapjack's own lines, and the plugin's prints to stdout on stderr (OB-Xf logs its
/// start there): None when the descriptors can't be moved
fn own_stdout() -> Option<std::fs::File> {
    use std::os::fd::FromRawFd;
    std::io::stdout().flush().ok()?;
    // SAFETY: plain descriptor calls; the duplicate is ours alone, owned by the File.
    unsafe {
        let ours = dup(1);
        if ours < 0 || dup2(2, 1) < 0 {
            return None;
        }
        Some(std::fs::File::from_raw_fd(ours))
    }
}

fn describe(spec: &str) -> i32 {
    let Some(mut out) = own_stdout() else { return 1 };
    let (path, id) = spec.split_once('#').unwrap_or((spec, ""));
    let instance = match Instance::load(path, id, 48000.0, 1024, false, 0) {
        Ok(i) => i,
        Err(f) => {
            let _ = writeln!(out, "{}", json::object(&[("error", json::string(&f.message)), ("path", json::string(path))]));
            return 1;
        }
    };
    let (id, name) = instance.descriptor(|d| (d.id.to_string_lossy().into_owned(), d.name.to_string_lossy().into_owned()));
    let count = instance.parameters(|p| p.len());
    let per_note = instance.parameters(|ps| ps.iter().filter(|p| p.flags & CLAP_PARAM_IS_MODULATABLE_PER_NOTE_ID != 0).count());
    let _ = writeln!(
        out,
        "{}",
        json::object(&[
            ("plugin", json::string(&id)),
            ("name", json::string(&name)),
            ("params", count.to_string()),
            ("notes", notes(instance.note_input_ports(), instance.note_dialects(0))),
            ("per_note_params", per_note.to_string()),
            ("gui", gui(instance.gui_support())),
        ])
    );
    for index in 0..count {
        let _ = writeln!(out, "{}", param_line(&instance, index));
    }
    0
}

/// The note input the plugin's JACK MIDI goes to (its first): its dialects, and who reads MPE: "host" (clapjack: the port
/// prefers CLAP notes, MPE becomes note ids and expressions, mpe.rs), "plugin" (it takes MIDI as MPE itself) or null
/// (MIDI alone: MPE's channels are plain channels to it). null without note inputs. CLAP has no declaration of which
/// note expressions a plugin reads.
pub fn notes(inputs: u32, dialects: Option<(u32, u32)>) -> String {
    use clap_sys::ext::note_ports::*;
    let Some((supported, preferred)) = dialects.filter(|_| inputs > 0) else { return "null".into() };
    let names = |bits: u32| {
        [(CLAP_NOTE_DIALECT_CLAP, "clap"), (CLAP_NOTE_DIALECT_MIDI, "midi"), (CLAP_NOTE_DIALECT_MIDI_MPE, "midi-mpe"), (CLAP_NOTE_DIALECT_MIDI2, "midi2")]
            .into_iter()
            .filter(move |(b, _)| bits & b != 0)
            .map(|(_, n)| json::string(n))
    };
    let mpe = match crate::mpe::Mode::of(Some((supported, preferred))) {
        crate::mpe::Mode::Clap { .. } => json::string("host"),
        crate::mpe::Mode::Raw if supported & CLAP_NOTE_DIALECT_MIDI_MPE != 0 => json::string("plugin"),
        crate::mpe::Mode::Raw => "null".into(),
    };
    json::object(&[
        ("inputs", inputs.to_string()),
        ("supported", json::array(names(supported))),
        ("preferred", names(preferred).next().unwrap_or_else(|| "null".into())),
        ("mpe", mpe),
    ])
}

/// The plugin's editor (CLAP gui): which window APIs it supports, asked of the plugin (embedded or floating, X11 or
/// Wayland); null without one. clapjack shows it (`ui show`) where `x11` or `x11_floating` is true.
pub fn gui(support: Option<[bool; 4]>) -> String {
    let Some([x11, x11_floating, wayland, wayland_floating]) = support else { return "null".into() };
    json::object(&[
        ("x11", json::boolean(x11)),
        ("x11_floating", json::boolean(x11_floating)),
        ("wayland", json::boolean(wayland)),
        ("wayland_floating", json::boolean(wayland_floating)),
    ])
}

/// One parameter, as `--describe` and the `params` command give it
pub fn param_line(instance: &Instance, index: usize) -> String {
    let Some(p) = instance.parameters(|ps| ps.get(index).cloned()) else { return "{}".into() };
    let flag = |f: u32| json::boolean(p.flags & f != 0);
    let stepped = p.flags & CLAP_PARAM_IS_STEPPED != 0;
    json::object(&[
        ("index", index.to_string()),
        ("id", p.id.to_string()),
        ("name", json::string(&p.name.to_string_lossy())),
        ("module", json::string(&p.module.to_string_lossy())),
        ("min", json::number(p.minimum)),
        ("max", json::number(p.maximum)),
        ("default", json::number(p.default_value)),
        ("stepped", json::boolean(stepped)),
        ("enum", flag(CLAP_PARAM_IS_ENUM)),
        ("toggle", json::boolean(stepped && p.minimum == 0.0 && p.maximum == 1.0)),
        ("readonly", flag(CLAP_PARAM_IS_READONLY)),
        ("hidden", flag(CLAP_PARAM_IS_HIDDEN)),
        ("automatable", flag(CLAP_PARAM_IS_AUTOMATABLE)),
        ("bypass", flag(CLAP_PARAM_IS_BYPASS)),
        ("periodic", flag(CLAP_PARAM_IS_PERIODIC)),
        ("modulatable", flag(CLAP_PARAM_IS_MODULATABLE)),
        ("per_note", flag(CLAP_PARAM_IS_MODULATABLE_PER_NOTE_ID)),
        ("labels", labels(instance, &p)),
    ])
}

/// A stepped parameter's values with the plugin's text for each, when it has at most MAX_LABELS of them
fn labels(instance: &Instance, p: &Parameter) -> String {
    let (min, max) = (p.minimum.ceil(), p.maximum.floor());
    if p.flags & CLAP_PARAM_IS_STEPPED == 0 || !min.is_finite() || !max.is_finite() || max < min || max - min >= MAX_LABELS {
        return "[]".into();
    }
    let mut v = min;
    let mut items = Vec::new();
    while v <= max {
        let text = instance.parameter_text(p.id, v);
        let text = String::from_utf8_lossy(text.split(|&b| b == 0).next().unwrap_or_default()).into_owned();
        items.push(json::object(&[("value", json::number(v)), ("label", json::string(&text))]));
        v += 1.0;
    }
    json::array(items.into_iter())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn note_dialects_and_who_reads_mpe() {
        use clap_sys::ext::note_ports::*;
        let (clap, midi, mpe) = (CLAP_NOTE_DIALECT_CLAP, CLAP_NOTE_DIALECT_MIDI, CLAP_NOTE_DIALECT_MIDI_MPE);
        assert_eq!(notes(1, Some((clap | midi, clap))), r#"{"inputs":1,"supported":["clap","midi"],"preferred":"clap","mpe":"host"}"#);
        assert_eq!(notes(1, Some((midi | mpe, mpe))), r#"{"inputs":1,"supported":["midi","midi-mpe"],"preferred":"midi-mpe","mpe":"plugin"}"#);
        assert_eq!(notes(1, Some((midi, midi))), r#"{"inputs":1,"supported":["midi"],"preferred":"midi","mpe":null}"#);
        assert_eq!(notes(0, None), "null");
    }

    #[test]
    fn gui_support_as_json() {
        assert_eq!(gui(None), "null");
        assert_eq!(gui(Some([true, false, false, false])), r#"{"x11":true,"x11_floating":false,"wayland":false,"wayland_floating":false}"#);
    }

    #[test]
    fn features_give_zynthians_type_and_category() {
        assert_eq!(zynthian_type(&f(&["instrument", "synthesizer", "stereo"])), ("MIDI Synth", "Synth"));
        assert_eq!(zynthian_type(&f(&["instrument", "sampler"])), ("MIDI Synth", "Sampler"));
        assert_eq!(zynthian_type(&f(&["instrument", "drum-machine"])), ("MIDI Synth", "Percussion"));
        assert_eq!(zynthian_type(&f(&["instrument"])), ("MIDI Synth", "Other"));
        assert_eq!(zynthian_type(&f(&["audio-effect", "reverb"])), ("Audio Effect", "Reverb"));
        assert_eq!(zynthian_type(&f(&["audio-effect", "equalizer"])), ("Audio Effect", "Filter & EQ"));
        assert_eq!(zynthian_type(&f(&["audio-effect", "limiter"])), ("Audio Effect", "Dynamics"));
        assert_eq!(zynthian_type(&f(&["analyzer"])), ("Audio Effect", "Analyzer"));
        assert_eq!(zynthian_type(&f(&["note-effect"])), ("MIDI Tool", "Other"));
        assert_eq!(zynthian_type(&f(&["utility"])), ("Audio Effect", "Other"));
    }
}
