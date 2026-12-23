// SPDX-License-Identifier: AGPL-3.0-or-later
//! A CLAP plugin loaded in this process, for Rust callers (the plugin worker, core/engine/rust/src/worker): what
//! plugin_host.cpp's ClapHost does over clap_host.h's rust_clap_* calls, as direct calls into the host, its C++
//! exceptions as Failures of the same kind and message.
use crate::bindings::oscairn_clap_assets;
use crate::discovery;
use crate::event::Event;
use crate::host::{self, *};
use crate::more;
use crate::state::{self, Bundle};
use clap_sys::events::clap_event_transport;
use clap_sys::ext::note_ports::CLAP_NOTE_DIALECT_CLAP;
use clap_sys::ext::params::{CLAP_PARAM_IS_READONLY, CLAP_PARAM_IS_STEPPED};
use oscairn_clap_sys::*;
use std::ffi::CString;
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};

// plugin_host.cpp:606-611: a cumulative count of loadPlugin calls, before any refusal.
static INSTANCES_LOADED: AtomicU64 = AtomicU64::new(0);
pub fn plugin_instances_loaded() -> u64 {
    INSTANCES_LOADED.load(Relaxed)
}
pub fn note_plugin_load() {
    INSTANCES_LOADED.fetch_add(1, Relaxed);
}

/// One plugin instance and its host, freed when dropped (rust_clap_free); or a stand-in for one that is not here.
pub struct Instance(H, Option<Box<StandIn>>);

// SAFETY: the host's threads are its own to keep (clap_host.h): its main thread is the first to make a control call, the
// audio thread the one calling process; an Instance moves to the thread that keeps it, as ClapHost's pointer does.
unsafe impl Send for Instance {}
// SAFETY: as above; each method is the rust_clap_* call it names, on the thread clap_host.h names for it.
unsafe impl Sync for Instance {}

/// A plugin that is not here (unavailable_plugin.h, RFC 0006): not installed, another version, or one that refused its
/// saved state. It stands in its place with the saved identity, ports and parameters, so the Performance's wires and
/// parts keep it; it plays silence and says why (failure); its saved state is kept byte for byte and written back.
pub struct StandInPlugin {
    pub descriptor: Descriptor,
    pub inputs: Vec<Port>,
    pub outputs: Vec<Port>,
    pub note_inputs: u32,
    pub note_outputs: u32,
    pub parameters: Vec<Parameter>,
    pub reason: String,
}
/// A stand-in's own: why it stands in, and the saved snapshot's files by relative path (control thread only).
pub struct StandIn {
    reason: String,
    files: std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>,
}
const STAND_IN_FILES: usize = 4096;
const STAND_IN_BYTES: u64 = 512 << 20; // the saved state kept in memory, at most

/// kick::clap::Statistics, the fields a worker hands on.
#[derive(Clone, Copy, Default)]
pub struct Statistics {
    pub blocks: u64,
    pub dropped_events: u64,
    pub process_errors: u64,
    pub last_microseconds: f64,
    pub maximum_microseconds: f64,
    pub deadline_misses: u64,
    pub control_silences: u64,
    pub idle_blocks: u64,
    pub restarts: u64,
    pub cpu_microseconds: f64,
}

impl Drop for Instance {
    fn drop(&mut self) {
        crate::free(self.0);
    }
}

impl StandIn {
    /// The saved snapshot, kept as it was, every file; a parameter snapshot's values shown as they were saved.
    fn load(&self, h: &Host, directory: &str) -> Result<(), Failure> {
        let root = Path::new(directory);
        let mut files = std::collections::BTreeMap::new();
        let (mut bytes, mut folders) = (0u64, vec![root.to_path_buf()]);
        while let Some(folder) = folders.pop() {
            let entries = std::fs::read_dir(&folder).map_err(|e| state::fs_error("directory_iterator::directory_iterator", &e, &[&folder]))?;
            for e in entries {
                let path = e.map_err(|e| state::fs_error("directory_iterator::operator++", &e, &[&folder]))?.path();
                let kind = std::fs::symlink_metadata(&path).map_err(|e| state::fs_error("symlink_status", &e, &[&path]))?.file_type();
                if kind.is_dir() {
                    folders.push(path);
                    continue;
                }
                if !kind.is_file() {
                    return Err(Failure::runtime("Unsupported file in a plugin's saved state"));
                }
                if files.len() >= STAND_IN_FILES {
                    return Err(Failure::runtime("Too many files in a plugin's saved state"));
                }
                let data = state::read(&path, STAND_IN_BYTES - bytes)?;
                bytes += data.len() as u64;
                let relative = path.strip_prefix(root).unwrap_or(&path).iter().map(|c| c.to_string_lossy()).collect::<Vec<_>>().join("/");
                files.insert(relative, data);
            }
        }
        if let Some(snapshot) = files.get("snapshot") {
            let text = String::from_utf8_lossy(snapshot);
            let mut words = text.split_ascii_whitespace();
            if words.next() == Some("parameters") && words.next().is_some_and(|v| v.parse::<u32>().is_ok()) {
                // As an istream reads them: pairs until one does not read.
                while let (Some(Ok(id)), Some(Ok(value))) = (words.next().map(str::parse::<u32>), words.next().map(str::parse::<f64>)) {
                    if !value.is_finite() {
                        break; // an istream reads no inf or nan
                    }
                    let i = param_index(h, id);
                    if i < h.param_info.with(|v| v.len()) {
                        h.param_values.with(|v| v[i].store(value.to_bits(), Relaxed));
                    }
                }
            }
        }
        *self.files.lock().unwrap_or_else(|e| e.into_inner()) = files;
        Ok(())
    }
    /// The files kept, written back unchanged, in a bundle published at `directory`.
    fn save(&self, directory: &str) -> Result<(), Failure> {
        let bundle = Bundle::new(directory)?;
        for (path, data) in self.files.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            let to = bundle.temporary.join(path);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent).map_err(|e| state::fs_error("create_directories", &e, &[parent]))?;
            }
            state::write(&to, data)?;
        }
        bundle.publish()
    }
}

impl Instance {
    /// oscairn::loadPlugin for a CLAP plugin in this process (rust_clap_new).
    pub fn load(path: &str, id: &str, rate: f64, frames: u32, offline: bool, memory_room: u64) -> Result<Instance, Failure> {
        Self::load_with_assets(path, id, rate, frames, offline, memory_room, None)
    }
    /// As load, with the asset table wired into the host before create_plugin() and plugin->init().
    pub fn load_with_assets(path: &str, id: &str, rate: f64, frames: u32, offline: bool, memory_room: u64, assets: Option<oscairn_clap_assets>) -> Result<Instance, Failure> {
        note_plugin_load();
        if path.contains('\0') || id.contains('\0') {
            return Err(Failure::invalid("Plugin path and ID must not contain NUL bytes"));
        }
        let id = CString::new(id).unwrap_or_default();
        crate::load_plugin(path.to_owned(), &id, rate, frames, offline, memory_room, assets).map(|h| Instance(h, None))
    }
    /// A native effect context made from this instance (rust_clap_effect_context).
    pub fn effect_context(&self) -> Result<Instance, Failure> {
        more::effect_context(self.0).map(|h| Instance(h, None))
    }
    /// unavailablePlugin: a host with no plugin, holding the saved description.
    pub fn stand_in(p: StandInPlugin) -> Instance {
        let h = Host::create();
        let mut parameters = p.parameters;
        parameters.sort_by_key(|q| q.id); // param_index looks them up by ID
        parameters.dedup_by_key(|q| q.id);
        h.param_values.set(parameters.iter().map(|q| AtomicU64::new(q.default_value.to_bits())).collect());
        h.param_info.set(parameters);
        h.info.set(p.descriptor);
        h.inputs.set(p.inputs);
        h.outputs.set(p.outputs);
        // SAFETY: plain old data, all zeros valid.
        let port = |id| clap_sys::ext::note_ports::clap_note_port_info { id, ..unsafe { std::mem::zeroed() } };
        h.note_inputs.set((0..p.note_inputs).map(port).collect());
        h.note_outputs.set((0..p.note_outputs).map(port).collect());
        h.sleeping.store(true, SeqCst);
        Instance(h, Some(Box::new(StandIn { reason: p.reason, files: Default::default() })))
    }
    /// Why it plays nothing (PluginHost::failure): a stand-in's reason; empty for a plugin that loaded.
    pub fn failure(&self) -> &str {
        self.1.as_ref().map_or("", |s| &s.reason)
    }
    fn h(&self) -> H {
        self.0
    }

    // ---- The description: read where it is kept, always the current one (ClapHost's copy is refreshed after each call) ----
    pub fn descriptor<R>(&self, f: impl FnOnce(&Descriptor) -> R) -> R {
        self.0.info.with(|d| f(d))
    }
    pub fn parameters<R>(&self, f: impl FnOnce(&[Parameter]) -> R) -> R {
        self.0.param_info.with(|p| f(p))
    }
    pub fn ports<R>(&self, input: bool, f: impl FnOnce(&[Port]) -> R) -> R {
        if input {
            self.0.inputs.with(|p| f(p))
        } else {
            self.0.outputs.with(|p| f(p))
        }
    }
    pub fn note_input_ports(&self) -> u32 {
        self.0.note_inputs.with(|v| v.len()) as u32
    }
    pub fn note_output_ports(&self) -> u32 {
        self.0.note_outputs.with(|v| v.len()) as u32
    }
    pub fn uses_clap_notes(&self, port: u32) -> bool {
        self.0.note_inputs.with(|v| v.get(port as usize).is_some_and(|p| p.supported_dialects & CLAP_NOTE_DIALECT_CLAP != 0))
    }
    /// A note input port's dialects (CLAP's note-ports extension): (supported, preferred); None past the ports.
    pub fn note_dialects(&self, port: u32) -> Option<(u32, u32)> {
        self.0.note_inputs.with(|v| v.get(port as usize).map(|p| (p.supported_dialects, p.preferred_dialect)))
    }
    pub fn takes_sysex(&self) -> bool {
        self.0.note_inputs.with(|v| midi_port(v))
    }
    pub fn emits_sysex(&self) -> bool {
        self.0.note_outputs.with(|v| midi_port(v))
    }
    pub fn supports_state(&self) -> bool {
        supports_state(&self.0)
    }
    pub fn sound_context_capacity(&self) -> u32 {
        let h = self.h();
        h.sounds.get().map_or(0, |x| h.live().call(x.capacity, ()))
    }
    /// Which window APIs the plugin's editor supports (embedded X11, floating X11, embedded Wayland, floating Wayland),
    /// asked of the plugin; None without an editor. Main thread.
    pub fn gui_support(&self) -> Option<[bool; 4]> {
        if !main(&self.0) {
            return None;
        }
        host::gui_support(self.h())
    }
    pub fn has_window(&self) -> bool {
        !self.0.gui_api.get().is_null()
    }
    pub fn prepares_snapshots(&self) -> bool {
        !self.0.sound_snapshots.is_null()
    }
    pub fn rings_out(&self) -> bool {
        self.0.ring_out_channels.get() != 0
    }
    pub fn saves_sounds(&self) -> bool {
        more::saves_sounds(&self.0)
    }
    pub fn voice_budget(&self) -> bool {
        !self.0.voice_budget.is_null()
    }
    pub fn honors_volume(&self) -> bool {
        self.0.honors_volume.get()
    }
    pub fn has_item_choice(&self) -> bool {
        self.0.item_choice().is_some()
    }
    pub fn wants_events(&self) -> u32 {
        wants_events(&self.0)
    }
    /// The description's version: moves when a rescan or a restart changed it (PluginHost::parameterRevision).
    pub fn revision(&self) -> u64 {
        self.0.metadata_version.get()
    }
    /// Values read again with no output events (PluginHost::valueRevision).
    /// The plugin's requests to read its values' text again (CLAP_PARAM_RESCAN_TEXT), counted.
    pub fn text_rescans(&self) -> u64 {
        self.0.text_rescans.load(Acquire)
    }
    pub fn value_rescans(&self) -> u64 {
        self.0.value_rescans.load(Acquire)
    }

    // ---- Control calls: the main thread's ----
    pub fn service(&self) {
        service(self.0)
    }
    pub fn reset(&self) -> bool {
        if self.1.is_some() {
            return false; // PluginHost's: nothing reset
        }
        host::reset(self.0);
        true
    }
    pub fn reconfigure(&self, rate: f64, frames: u32) -> Result<(), Failure> {
        if self.1.is_some() {
            return Ok(()); // nothing here plays
        }
        let h = self.h();
        if reconfigure(h, rate, frames) {
            Ok(())
        } else {
            Err(Failure::runtime(h.message.with(|m| m.clone())))
        }
    }
    pub fn set_memory_room(&self, bytes: u64) {
        self.0.memory_room.set(bytes)
    }
    pub fn set_active_outputs(&self, ports: u64) {
        set_active_outputs(&self.0, ports)
    }
    /// Where the plugin resolves sound assets, copied; None: nowhere.
    pub fn set_assets(&self, assets: Option<oscairn_clap_assets>) {
        self.0.assets.set(assets)
    }
    pub fn show_window(&self, show: bool, title: &str) -> Result<(), Failure> {
        let h = self.h();
        let failed = || Failure::runtime(h.message.with(|m| m.clone()));
        if !main(&h) {
            return Err(failed());
        }
        if !show {
            // Hidden, kept (CLAP's hide frees nothing): an editor made again for each show is slow, and JUCE's,
            // closing late, made requests on the window already gone. Destroyed when the person closes the window,
            // or with the plugin.
            if !h.plugin.get().is_null() {
                hide_gui(h)
            }
            return Ok(());
        }
        if h.plugin.get().is_null() || h.gui_api.get().is_null() {
            return Err(Failure::runtime("Plugin has no window here"));
        }
        let title = CString::new(title.split('\0').next().unwrap_or_default()).unwrap_or_default();
        show_gui(h, &title).inspect_err(|_| destroy_gui(h)).map_err(Failure::runtime)
    }
    /// Whether the plugin's window is shown (not hidden, not closed by the person: their close hides it at the next
    /// service()).
    pub fn window_open(&self) -> bool {
        self.0.gui_visible.load(SeqCst)
    }
    pub fn declared_memory(&self) -> Option<oscairn_memory_t> {
        let h = self.h();
        (!h.plugin.get().is_null() && h.has_declared.get()).then(|| h.declared.get())
    }
    pub fn effect_resources(&self) -> Option<oscairn_effect_resources_t> {
        let p = self.0.instance()?;
        let e = p.ext::<oscairn_plugin_effect_contexts_t>(ids::OSCAIRN_EXT_EFFECT_CONTEXTS);
        // SAFETY: plain old data, all zeros valid.
        let mut r: oscairn_effect_resources_t = unsafe { std::mem::zeroed() };
        e.and_then(|e| e.resources).is_some_and(|f| p.call(f, (&mut r as *mut _,))).then_some(r)
    }
    pub fn parameter_text(&self, id: u32, value: f64) -> Vec<u8> {
        if self.1.is_some() {
            return general(value, 6).into_bytes(); // an ostream's default
        }
        parameter_text(&self.0, id, value)
    }
    pub fn set_parameter(&self, id: u32, value: f64) -> bool {
        if self.1.is_some() {
            // Values a scene or control sets are kept, so they save as set.
            let h = self.h();
            let i = param_index(&h, id);
            if i >= h.param_info.with(|v| v.len()) {
                return false;
            }
            h.param_values.with(|v| v[i].store(value.to_bits(), Relaxed));
            return true;
        }
        set_parameter(&self.0, id, value)
    }
    pub fn parameter_gesture(&self, id: u32, begin: bool) -> bool {
        if self.1.is_some() {
            return true;
        }
        parameter_gesture(&self.0, id, begin)
    }
    pub fn send_event(&self, e: &Event) -> bool {
        if self.1.is_some() {
            return false;
        }
        enqueue(&self.0, e)
    }
    pub fn pop_output(&self) -> Option<Event> {
        pop_output(&self.0)
    }
    pub fn save_state(&self, directory: &str) -> Result<(), Failure> {
        more::save_state_files(self.0, directory)
    }
    pub fn load_state(&self, directory: &str) -> Result<(), Failure> {
        more::load_state_files(self.0, directory)
    }
    /// The plugin's CLAP presets as `(uri, name)` pairs, as ClapHost::presets (plugin_host.cpp).
    pub fn presets(&self) -> Vec<(String, String)> {
        if self.1.is_some() {
            return Vec::new();
        }
        let h = self.h();
        let Some(library) = h.library.with(|l| l.clone()) else { return Vec::new() };
        if !main(&h) || library.entry.is_null() {
            return Vec::new();
        }
        let id = h.info.with(|i| i.id.to_string_lossy().into_owned());
        // SAFETY: the library's initialized entry, alive as long as it.
        let index = discovery::index_presets(unsafe { &*library.entry }, std::slice::from_ref(&id), std::time::Duration::from_secs(10), h.assets.get().as_ref());
        index
            .presets
            .get(&id)
            .into_iter()
            .flatten()
            .map(|p| (preset_uri(p.kind, &p.location, &p.load_key), p.name.clone()))
            .collect()
    }
    /// A CLAP preset by its URI (clap-preset:KIND:LOCATION#LOAD_KEY), as ClapHost::loadPreset.
    pub fn load_preset(&self, uri: &str) -> Result<(), Failure> {
        let (kind, location, key) = preset_from(uri)?;
        let h = self.h();
        let (location, key) = (CString::new(location).unwrap_or_default(), CString::new(key).unwrap_or_default());
        if more::load_preset(h, kind, &location, &key) {
            Ok(())
        } else {
            Err(Failure::runtime(h.message.with(|m| m.clone())))
        }
    }
    /// The plugin's asset references: library, path, sha256, optional.
    pub fn asset_dependencies(&self) -> Result<Vec<(String, String, String, bool)>, Failure> {
        let mut all = Vec::new();
        let s = |c: &std::ffi::CStr| c.to_string_lossy().into_owned();
        more::asset_dependencies(&self.0, |l, p, h, o| all.push((s(l), s(p), s(h), o)))?;
        Ok(all)
    }
    pub fn set_item(&self, picker: &str, type_: &str, item: Option<&oscairn_item_t>) -> Result<(), Failure> {
        if self.1.is_some() {
            return Err(Failure::invalid("Plugin is unavailable"));
        }
        more::set_item(&self.0, picker, type_, item)
    }
    pub fn get_item(&self, picker: &str) -> Result<Option<(String, String)>, Failure> {
        if self.1.is_some() {
            return Ok(None);
        }
        more::get_item(&self.0, picker)
    }
    pub fn sound_contexts(&self) -> Vec<oscairn_sound_context_info_t> {
        more::sound_contexts(&self.0)
    }
    /// ClapHost::prepareSound: from a preset URI alone, or from parameters, an SFZ patch and its library and directory.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_sound(
        &self,
        name: &str,
        values: &[oscairn_sound_parameter_t],
        state: &str,
        preset: &str,
        sfz: &str,
        library: &str,
        directory: &str,
    ) -> Result<u32, Failure> {
        if !preset.is_empty() {
            if !state.is_empty() || !values.is_empty() || !sfz.is_empty() || !library.is_empty() || !directory.is_empty() {
                return Err(Failure::invalid("A native sound from a preset takes nothing else"));
            }
            let (kind, location, key) = preset_from(preset)?;
            return more::prepare_preset(&self.0, cstr_text(name), kind, cstr_text(&location), cstr_text(&key));
        }
        if !state.is_empty() {
            return Err(Failure::invalid("Native contexts accept parameter, SFZ or preset patches only"));
        }
        more::prepare_sound(&self.0, cstr_text(name), values, cstr_text(sfz), cstr_text(library), cstr_text(directory))
    }
    pub fn select_sound(&self, id: u32, channel: i16) -> Result<bool, Failure> {
        more::select_sound(&self.0, id, channel)
    }
    pub fn discard_sound(&self, id: u32) -> Result<bool, Failure> {
        more::discard_sound(&self.0, id)
    }
    pub fn choke_retiring(&self) -> bool {
        more::choke_retiring(&self.0)
    }
    pub fn prepare_snapshot(&self, directory: &str) -> Result<[u32; 16], Failure> {
        more::prepare_snapshot_files(&self.0, cstr_text(directory))
    }
    pub fn save_sound(&self, id: u32, directory: &str) -> Result<(), Failure> {
        more::save_sound_files(self.0, id, cstr_text(directory))
    }
    pub fn sound_values(&self, id: u32) -> Vec<oscairn_sound_parameter_t> {
        more::sound_values(&self.0, id)
    }

    /// ClapHost::saveSnapshot over PluginHost::saveSnapshot: the whole state where the plugin saves one, else its writable
    /// parameters as text, in a bundle published at `directory`.
    pub fn save_snapshot(&self, directory: &str) -> Result<(), Failure> {
        if let Some(s) = &self.1 {
            return s.save(directory);
        }
        let capacity = self.sound_context_capacity();
        if capacity != 0 && !(exclusive_state(&self.0) && self.supports_state()) {
            return Err(Failure::runtime("Native engine has no complete sound-context snapshot interface"));
        }
        if capacity != 0 && !self.supports_state() {
            return Err(Failure::runtime("Plugin cannot snapshot all native sounds"));
        }
        let bundle = Bundle::new(directory)?;
        let mut out = String::new();
        if self.supports_state() {
            self.save_state(&bundle.temporary.join("state").to_string_lossy())?;
            out += "state 1\n";
        } else {
            let writable = self.parameters(|p| p.iter().filter(|p| p.flags & CLAP_PARAM_IS_READONLY == 0).map(|p| p.id).collect::<Vec<_>>());
            if writable.len() > MAX_EVENTS {
                return Err(Failure::runtime("Parameter-only snapshots support at most 2048 writable parameters"));
            }
            out += "parameters 1\n";
            for id in writable {
                let value = self.parameter_value(id);
                if !value.is_finite() {
                    return Err(Failure::runtime("Nonfinite plugin parameter"));
                }
                out += &format!("{id} {}\n", precise(value));
            }
        }
        state::write(&bundle.temporary.join("snapshot"), out.as_bytes())?;
        bundle.publish()
    }
    /// PluginHost::loadSnapshot.
    pub fn load_snapshot(&self, directory: &str) -> Result<(), Failure> {
        if let Some(s) = &self.1 {
            return s.load(&self.0, directory);
        }
        let data = state::read(&Path::new(directory).join("snapshot"), 2 * 1024 * 1024)?;
        let text = String::from_utf8_lossy(&data);
        let mut words = text.split_ascii_whitespace();
        let kind = words.next().unwrap_or_default();
        if words.next().and_then(|v| v.parse::<u32>().ok()) != Some(1) {
            return Err(Failure::runtime("Invalid plugin snapshot version"));
        }
        if kind == "state" {
            if words.next().is_some() {
                return Err(Failure::runtime("Trailing snapshot data"));
            }
            return self.load_state(&Path::new(directory).join("state").to_string_lossy());
        }
        if kind != "parameters" || self.sound_context_capacity() != 0 {
            return Err(Failure::runtime("Unsupported parameter-only snapshot"));
        }
        let mut values: Vec<(u32, f64)> = Vec::new();
        let invalid = || Failure::runtime("Invalid parameter snapshot");
        while let Some(id) = words.next() {
            let id = id.parse::<u32>().map_err(|_| invalid())?;
            let value = words.next().and_then(|v| v.parse::<f64>().ok()).ok_or_else(invalid)?;
            if values.len() >= MAX_EVENTS || !value.is_finite() {
                return Err(invalid());
            }
            let fits = self.parameters(|all| {
                all.iter().find(|p| p.id == id).is_some_and(|p| {
                    p.flags & CLAP_PARAM_IS_READONLY == 0
                        && value >= p.minimum
                        && value <= p.maximum
                        && (p.flags & CLAP_PARAM_IS_STEPPED == 0 || value == value.trunc())
                })
            });
            if !fits || values.iter().any(|v| v.0 == id) {
                return Err(Failure::runtime("Snapshot parameter does not match plugin"));
            }
            values.push((id, value));
        }
        if values.len() != self.parameters(|p| p.iter().filter(|p| p.flags & CLAP_PARAM_IS_READONLY == 0).count()) {
            return Err(Failure::runtime("Incomplete parameter snapshot"));
        }
        for (id, value) in values {
            if !self.set_parameter(id, value) {
                return Err(Failure::runtime("Snapshot parameter queue full"));
            }
        }
        Ok(())
    }

    // ---- The audio thread's, and any thread's reads ----
    /// # Safety
    /// Its one audio thread; buffers and events as Host.h says.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn process(
        &self,
        inputs: *const *const f32,
        ni: u32,
        outputs: *const *mut f32,
        no: u32,
        frames: u32,
        events: *const Event,
        count: u32,
        transport: *const clap_event_transport,
    ) -> bool {
        if self.1.is_some() {
            // Silence, as unavailable_plugin.cpp plays.
            for c in 0..no as usize {
                // SAFETY: the caller's: no output channels, each null or of frames samples.
                unsafe {
                    let o = *outputs.add(c);
                    if !o.is_null() {
                        std::ptr::write_bytes(o, 0, frames as usize);
                    }
                }
            }
            return true;
        }
        // SAFETY: the caller's.
        unsafe { host::process(self.0, inputs, ni, outputs, no, frames, events, count, transport) }
    }
    pub fn panic(&self) {
        panic(&self.0)
    }
    pub fn parameter_value(&self, id: u32) -> f64 {
        let h = self.h();
        let i = param_index(&h, id);
        if i < h.param_info.with(|v| v.len()) {
            h.param_values.with(|v| f64::from_bits(v[i].load(Relaxed)))
        } else {
            0.0
        }
    }
    pub fn parameter_reports(&self) -> u64 {
        self.0.parameter_reports.load(Acquire)
    }
    /// The last block's output events.
    pub fn output_events(&self) -> &[Event] {
        let n = (self.0.published_output_count.get() as usize).min(MAX_BLOCK_EVENTS);
        let events = self.0.block_output.with(|o| o.as_ptr());
        // SAFETY: the audio thread's block output, n of them, read on it between blocks, as rust_clap_output_events lends it.
        unsafe { std::slice::from_raw_parts(events, n) }
    }
    /// The plugin's latency in frames (CLAP's latency extension), as it reported it at its last activation; a
    /// plugin whose latency changes asks for a restart, and reports the new one then.
    pub fn latency(&self) -> u32 {
        self.0.latency_frames.load(std::sync::atomic::Ordering::SeqCst)
    }
    pub fn output_event_drops(&self) -> u64 {
        self.0.output_drops.load(SeqCst)
    }
    pub fn statistics(&self) -> Statistics {
        let h = self.h();
        let f = |a: &std::sync::atomic::AtomicU64| f64::from_bits(a.load(SeqCst));
        Statistics {
            blocks: h.blocks.load(SeqCst),
            dropped_events: h.dropped.load(SeqCst),
            process_errors: h.errors.load(SeqCst),
            last_microseconds: f(&h.last_us),
            maximum_microseconds: f(&h.max_us),
            deadline_misses: h.deadline_misses.load(SeqCst),
            control_silences: h.control_silences.load(SeqCst),
            idle_blocks: h.idle_blocks.load(SeqCst),
            restarts: 0,
            cpu_microseconds: f(&h.total_us),
        }
    }
    pub fn asleep(&self) -> bool {
        self.1.is_some() || self.0.sleeping.load(SeqCst) // a stand-in: silent, a change never waits on it
    }
    pub fn restful(&self) -> bool {
        restful(&self.0)
    }
    pub fn rested(&self, frames: u32, blocks: u32) {
        rested(&self.0, frames, blocks)
    }
    /// # Safety
    /// mirror outlives its setting, or is null.
    pub unsafe fn mirror_wake(&self, mirror: *const AtomicU32) {
        // SAFETY: the caller's.
        unsafe { mirror_wake(&self.0, mirror) }
    }
    pub fn was_reset(&self) -> bool {
        self.0.reset_in_process.get()
    }
    pub fn set_voice_limits(&self, limit: u32, contexts: &[oscairn_voice_budget_context_t]) {
        // SAFETY: contexts holds its length.
        unsafe { set_voice_limits(&self.0, limit, contexts.as_ptr(), contexts.len() as u32) }
    }
    /// The active voices, their cost and the notes sounding (null and 0: none).
    pub fn voice_report(&self) -> (u32, f64, *const oscairn_voice_budget_note_t, u32) {
        let (mut cost, mut notes, mut count) = (0.0, std::ptr::null(), 0);
        let voices = voice_report(&self.0, &mut cost, &mut notes, &mut count);
        (voices, cost, notes, count)
    }
    pub fn importance_report(&self) -> (*const oscairn_voice_budget_importance_t, u32) {
        let mut lists = std::ptr::null();
        let n = importance_report(&self.0, &mut lists);
        (lists, n)
    }
}

/// A string as the C call takes it: up to its first NUL.
fn cstr_text(s: &str) -> &str {
    s.split('\0').next().unwrap_or_default()
}

/// A preset URI's parts (plugin_host.cpp's presetFrom): clap-preset:KIND:LOCATION#LOAD_KEY, percent-decoded.
fn encode_part(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = Vec::with_capacity(s.len());
    for c in s.bytes() {
        if c < 0x20 || matches!(c, b'%' | b':' | b'#' | 0x7f) {
            out.extend_from_slice(&[b'%', HEX[(c >> 4) as usize], HEX[(c & 15) as usize]]);
        } else {
            out.push(c);
        }
    }
    String::from_utf8(out).unwrap_or_default()
}
pub fn preset_uri(kind: u32, location: &str, load_key: &str) -> String {
    format!("clap-preset:{kind}:{}#{}", encode_part(location), encode_part(load_key))
}
fn preset_from(uri: &str) -> Result<(u32, String, String), Failure> {
    const SCHEME: &str = "clap-preset:";
    let not_one = || Failure::invalid("Not a CLAP preset URI");
    let colon = uri.get(SCHEME.len()..).and_then(|r| r.find(':')).map(|i| i + SCHEME.len());
    let (Some(colon), Some(hash)) = (colon, uri.find('#')) else { return Err(not_one()) };
    if !uri.starts_with(SCHEME) || hash < colon {
        return Err(not_one());
    }
    let kind = match &uri[SCHEME.len()..colon] {
        "0" => 0,
        "1" => 1,
        _ => return Err(Failure::invalid("Invalid preset location kind")),
    };
    Ok((kind, decode_part(&uri[colon + 1..hash])?, decode_part(&uri[hash + 1..])?))
}
fn decode_part(s: &str) -> Result<String, Failure> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'%' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let hex = |c: u8| (c as char).to_digit(16);
        match (b.get(i + 1).and_then(|&c| hex(c)), b.get(i + 2).and_then(|&c| hex(c))) {
            (Some(h), Some(l)) if i + 2 < b.len() => out.push((h * 16 + l) as u8),
            _ => return Err(Failure::invalid("Invalid preset URI")),
        }
        i += 3;
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// A double as an ostream at setprecision(17) writes it (printf's %.17g).
pub fn precise(v: f64) -> String {
    general(v, 17)
}
/// A double as printf's %.Pg writes it, P significant digits (an ostream at setprecision(P)).
pub fn general(v: f64, p: usize) -> String {
    if !v.is_finite() {
        return cpp_to_string(v);
    }
    if v == 0.0 {
        return if v.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let e = format!("{v:.*e}", p - 1); // p significant digits, correctly rounded, as printf rounds
    let (mantissa, exponent) = e.split_once('e').unwrap_or((&e, "0"));
    let x: i32 = exponent.parse().unwrap_or(0);
    let trim = |s: String| if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_owned() } else { s };
    if (-4..p as i32).contains(&x) {
        trim(format!("{v:.*}", (p as i32 - 1 - x) as usize))
    } else {
        format!("{}e{}{:02}", trim(mantissa.to_owned()), if x < 0 { '-' } else { '+' }, x.abs())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn precise_is_printf_17g() {
        for (v, s) in [
            (0.5, "0.5"),
            (0.1, "0.10000000000000001"),
            (1e-5, "1.0000000000000001e-05"),
            (123456.0, "123456"),
            (1e17, "1e+17"),
            (-2.5, "-2.5"),
            (0.0001, "0.0001"),
        ] {
            assert_eq!(super::precise(v), s);
        }
    }
    #[test]
    fn preset_uris_decode() {
        assert_eq!(super::preset_from("clap-preset:1:a%3Ab#k%25").ok().map(|p| (p.0, p.1, p.2)), Some((1, "a:b".into(), "k%".into())));
        assert!(super::preset_from("clap-preset:2:a#b").is_err());
        assert!(super::preset_from("clap-preset:1:a%3#b").is_err());
    }
}
