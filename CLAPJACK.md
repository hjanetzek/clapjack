# clapjack: CLAP plugins with jalv's zynthian protocol

clapjack is our jalv (branch `ease-1.10`, see [ZYNTHIAN.md](ZYNTHIAN.md)) hosting CLAP plugins as well, so that
zynthian's CLAP engine can mirror its jalv engine. LV2 plugins run as in jalv; a `.clap` argument runs a CLAP plugin
through Oscairn's CLAP host (`third_party/oscairn`, imported by `tools/import-oscairn.sh`) and clapjack's C interface
to it (`rust/`, `src/clap_plugin.h`).

**Building:** `meson setup build -Dclap=enabled` builds the program `clapjack` (and installs `bin/clapjack`) beside
jalv; it needs cargo and nothing from crates.io (`third_party/oscairn` vendors what it uses), so it
builds offline. jalv, its JACK internal client and GUI programs are built without the CLAP host (`src/clap_none.c`)
and are what they were: zynthian keeps jalv for LV2. Without the option (the default) nothing of clapjack is built.
**License:** jalv stays ISC; `clapjack` contains Oscairn's code and is AGPL-3.0-or-later (a package shipping it
says both). `src/zynring.h` is zyncoder's, GPL-2.0-or-later, taken under its later-version clause.

## Running a CLAP plugin

    clapjack -n NAME PATH.clap[#ID]

`#ID` picks a plugin in a file with several (default: its first). Without `-n` the file's name names the JACK
client. The plugin is made for JACK's sample rate and block length.

**Notes and MPE** (`rust/src/mpe.rs`, after zynthian-omx's CLAP stage, `omx_clap_note_in_ids`): JACK MIDI goes to
the plugin's first note port in the dialect it prefers. A port that prefers MIDI or MPE (or takes no CLAP notes)
gets the bytes as they are and reads MPE itself. A port that prefers CLAP notes gets:
- note on and off as CLAP notes with note ids, from a pool of 256; an id is free again at the plugin's NOTE_END, or
  2 s after its note off for a plugin that never sends one. A note on with no free id is skipped, with its note off.
- MPE zones from MPE's configuration message (RPN 6 on channel 1 or 16; both zones), bend ranges from RPN 0 (members
  48 and master 2 semitones by default; a channel outside the zones 2). In a zone, a member channel's pitch bend,
  channel pressure and controller 74 are the tuning, pressure and brightness expressions of the note sounding on it;
  a master's go to every note of its zone, and a note that starts later starts with them.
- outside the zones, pitch bend and channel pressure as the channel's expressions, poly pressure as its key's;
  all notes off and all sound off as a note off and a choke of every key. If the port also takes MIDI, what has no
  CLAP form goes on as MIDI; else it is counted (not reported yet) and dropped.

**Note ends** (for a host's voice allocation, CLAP's NOTE_END): when the plugin ends a voice, clapjack prints
`#NOTE> end ID KEY CHAN plugin`. ID is clapjack's note id (the one it gave the note on; -1 for a plugin given MIDI),
KEY and CHAN (0 to 15) are the key and MIDI channel the host played it on, so a host that sent MPE maps it back by
its member channel and key. A voice whose NOTE_END didn't come within 2 s of its note off (a plugin that never sends
one) is `#NOTE> end ID KEY CHAN timeout`: its id is free again, but it may still sound. An end the plugin sends while
the key is still held is printed then, once. Ends there was no room for (1024 waiting, 512 a block) are counted:
`#NOTE> lost N`. Printed at the main loop's rate, not to the frame.

**The note ring** (`--notes-fd FD`, `--notes-shm NAME`, `notes attach NAME|detach|stats`; `src/clap_notes.c`,
`src/zynring.h`): zynthian's notes with their own ids, past JACK MIDI and MPE. The ring is zyncoder's zynring v2
(`zynring.h`, vendored byte for byte from zyncoder, now its `n3` f8159a4: 32-byte frame-stamped MIDI records with a
note id), made by the host in shared memory (a memfd given as an fd, or a POSIX shared memory object; `notes attach`
also takes a file's path, so another process's memfd as `/proc/PID/fd/N`: a name with a slash after its first
character is a path); clapjack claims
one of its 4 reader cursors and prints `#NOTE> ring attached CAPACITY` (before the prompt, for the options), or
`#NOTE> ring error WHY` (a bad header, all cursors taken, no such object). While attached:
- the plugin's notes come from the ring: its note ons and offs at their record's frame of the cycle (a record due in
  a later cycle waits for it, a late one plays at the cycle's start), under the record's id as CLAP's note id, so
  two notes of one key are two notes, a note off ends the note of its id, and `#NOTE> end ID KEY CHAN …` comes
  back with that id;
- JACK MIDI's note ons and offs are skipped (they are the ring's copies, from the producer's port: that JACK edge
  stays, for the graph's order). Everything else still comes from JACK MIDI: controllers, pitch bend, pressure, and
  MPE's member channel expressions, which address the ring's note sounding on that channel;
- a note's expression (flag ZYNRING_MIDI_UMP: one MIDI 2.0 per-note message, zynring.h's "Per-note expression")
  is CLAP's NOTE_EXPRESSION of that note's id, channel and key: per-note pitch bend as tuning (fixed +-48
  semitones), poly pressure as pressure, registered per-note controller 74 as brightness (`exprs`);
- a note's modulation (flag ZYNRING_MIDI_PARAM: a parameter id and an amount, "Per-note parameter modulation") is
  CLAP's PARAM_MOD with that note's id, channel and key (`mods`), for a parameter the plugin marks modulatable per
  note id (`"per_note":true`); others, and records for an id with no note here (none yet, or ended), are skipped
  (`unknown`), as are both for a port that takes MIDI. Such records follow their note's note on in the ring;
  records of one frame keep the ring's order;
- the producer's watchdog may evict a reader that stalls: clapjack takes its cursor back at the next cycle
  (`resumed` counts it; the records meanwhile are lost). A producer index behind clapjack's is never followed
  back (that would play its records again): nothing is read in that cycle (`behind`). Other records (MIDI 1.0
  that isn't a note on or off, a UMP message of another kind, no id) are skipped (`other`); a record due more than
  2^20 frames ahead is dropped (`far`).
`notes detach` gives the cursor back (the process thread done with the ring first): JACK MIDI's notes play again.
`notes stats`: `#NOTE> ring stats attached=0|1 notes=N exprs=N mods=N late=N resumed=N behind=N other=N far=N
full=N ignored=N unknown=N` (ignored: JACK note ons and offs skipped).

**Choke** (CLAP_EVENT_NOTE_CHOKE, host to plugin: end voices at once, without release, as one drum pad chokes another
or a stop button silences everything): to a port that takes CLAP notes alone, all sound off (controller 120) on a
channel becomes a choke of every key of that channel. On an MPE member channel that's the one voice sounding there.
A port that also takes MIDI gets controller 120 itself. clapjack chokes nothing on its own: a key played again while
it sounds first gets a note off. CLAP doesn't say a choked voice must answer with NOTE_END; free-audio's voices do
(the envelope chokes, the voice ends, NOTE_END follows).

**Latency:** the plugin's (CLAP's latency extension) is reported to JACK as an LV2 plugin's latency port is: on its
output ports' capture latency and its input ports' playback latency, once it runs and again when the plugin
changes it. (jalv's latency callback had set it on the ports it read from, the same direction, so no port
downstream saw it; fixed for LV2 as well, here and in jalv `ease-1.10`.)

**Threads** (`--threads N`, `rust/src/pool.rs`, `patches/0005`): with N helper threads, clapjack offers the plugin
CLAP's thread-pool. A plugin that splits its voices into tasks then gets them run on the helpers and on its audio
thread at once, within the same JACK cycle; without the option (the default) the extension isn't offered and the
plugin renders as before. The helpers are made before the plugin, wait parked between blocks and take the audio
thread's real-time scheduling at their first task; if they can't (no real-time rights), every task runs on the audio
thread from then on and clapjack logs it once. Few plugins use the extension: in omx-clap's qualification records
only Firefly Synth hands it tasks. Surge XT, OB-Xf, SpectMorph and KR-106 look it up and
don't use it. Firefly Synth with a 16-note chord in the test VM (4 cores, 256 frames, 5333 us): 7.0 to 7.9 ms a block
alone, 2.3 to 2.5 ms with 3 helpers. `threads` (a command) prints `#THR> helpers N requests R tasks T helped H serial
0|1 blocks B block_us MEAN max_us MAX idle I errors E`: the pool's counts, then the plugin's processed blocks, their
mean and longest time, the blocks it slept through, and its process errors.

**Windows** (`ui show|hide|toggle`, `--gui x11|gtk`; `patches/0008`, `src/clap_gtk.c`): the plugin's own editor, in a
window of clapjack's titled with the client name, answered `#GUI> shown|hidden` as jalv.gtk3's (`-H`) are. CLAP editors on
Linux embed in an X11 window (under XWayland in a Wayland session); of those here none floats its own but DPF's, none
speaks Wayland. Two kinds of host window, both of Oscairn's host's window interface:
- `--gui x11` (the default): Oscairn's own (its `window/x11.rs`: libxcb opened at run time, XEMBED, the desktop's
  scale), with ours on top (`patches/0008`): the window manager's atoms made on the X server before the plugin loads
  (JUCE 8 looks up all it uses only if they exist), a non-fatal Xlib error handler, the editor hidden and kept rather
  than destroyed. No X display: no window, `error: no plugin window: …`;
- `--gui gtk`: GTK 3's (a build with GTK: meson's `clap_gtk`), on GDK's X11 backend, set up at the first `ui show`:
  an instance whose window is never shown costs what `--gui x11` does (GTK set up: about 40 MB and 4 threads more).
  The window manager's atoms are made on the X server before the plugin loads, by a short Xlib connection.

Measured in the test VM (Xvfb), OB-Xf: 29 MB and 4 threads without a window either way; shown 54 MB and 5 threads (x11)
or 99 MB and 9 threads (gtk); hidden the same (the editor is kept), its CPU back near none.

`ui hide` hides the editor and keeps it (CLAP's hide: the plugin may stop painting); the person's close of the window does
the same and says `#GUI> hidden`; the editor goes with the plugin. While a window is shown clapjack's loop runs its
events at about 60 Hz (else 15). An X error is said (`X error …, ignored`), not fatal: some editors make late requests on
windows already gone. The window manager's atoms are made at the connection (JUCE looks some up only if they exist).

**Options:** `--notes-fd/-shm` (the note ring, above); `-n`, `-b`, `-p`, `--automation-fd/-shm`, `--automation-order` (the order port) and `--jack-metadata`
(each port's order and pretty name, from the plugin's port name) work as for LV2. `-B` (LV2 bundles) and `-D`
(LV2 preset defaults) don't apply to a CLAP plugin. `ui` shows the plugin's own window (Windows, above).

**Ports:** one JACK audio port per channel of its audio ports (`in_1`, `in_2`, …, `out_1`, `out_2`, …; the soft
bypass pairs them as for LV2), `midi_in` and `midi_out` where it has note ports. MIDI in and out are short messages
at their frames (no SysEx yet). The transport is JACK's (bars and beats where JACK has them).

## For a host: the plugin list and the parameters

Without a plugin or JACK, one JSON object per line on stdout; zynthian's CLAP engine writes its caches from them
(clapjack keeps none):

- **`clapjack --scan [PATH ...]`** lists every CLAP plugin under the paths (files or folders; default: `CLAP_PATH`'s,
  `~/.clap`, `/usr/lib/clap`, `/usr/local/lib/clap`, Oscairn's `/opt/kick/plugins/clap`). A bundle folder
  (`NAME.clap/Contents/<arch>-linux/NAME.clap`, as Firefly Synth ships its CLAP; `patches/0007`) is one library,
  its path the folder's; a plugin loads by that path too. Each library is inspected by a child process of its own (this
  program, as Oscairn's scan helper: `--worker`/`--presets FILE`, internal) with a 20 s timeout, so one that crashes
  or hangs is only its own error line. Exit status 0. A plugin's line:

      {"id":"studio.kx.distrho.Kars","name":"Kars","vendor":"…","version":"…","description":"…",
       "features":["instrument","synthesizer"],"type":"MIDI Synth","category":"Synth",
       "path":"/usr/lib/clap/Kars.clap","mtime":1775747825,"size":2021128,"presets":false}

  `type` and `category` are zynthian's (zynthian_lv2.py's EngineType and engine_categories) from the CLAP features:
  `instrument` → MIDI Synth (`sampler`, `drum`/`drum-machine`, `piano`, `organ`, `synthesizer` → Sampler,
  Percussion, Piano, Organ, Synth), `audio-effect` or `analyzer` → Audio Effect (Analyzer, Delay, Reverb,
  Distortion, Dynamics, Filter & EQ, Modulation, Pitch, Spatial by sub-feature), `note-effect`/`note-detector` →
  MIDI Tool; else Other. `mtime` (seconds) and `size` are the file's, for a cache stamp. `presets`: the library
  offers CLAP preset discovery. A library that fails: `{"error":"…","path":"…"}`.
- **`clapjack --describe PATH.clap#ID`** loads the plugin (48 kHz, no JACK) and prints a line about it, then a line
  per parameter, in the plugin's order. The plugin's line:

      {"plugin":"org.surge-synth-team.surge-xt","name":"Surge XT","params":775,
       "notes":{"inputs":1,"supported":["clap","midi"],"preferred":"clap","mpe":"host"},"per_note_params":…}

  `notes` describes the note input JACK MIDI goes to (null without one): its dialects (`clap`, `midi`, `midi-mpe`,
  `midi2`) and who reads MPE. `host` means the port prefers CLAP notes and clapjack turns MPE into note ids and
  expressions (see Notes and MPE). `plugin` means it takes MPE as MIDI itself. null means MIDI only, so MPE's
  channels are plain channels to it. CLAP has no declaration of which note expressions a plugin reads; with `host`
  it gets tuning, pressure and brightness. `per_note_params` counts its parameters modulatable per note id. These
  need the plugin loaded, so `--scan` (which only reads the library's descriptors) doesn't give them. `gui` is the
  plugin's editor: null without one, else which window APIs it supports, asked of the plugin whatever the display
  (`{"x11":true,"x11_floating":false,"wayland":false,"wayland_floating":false}` for OB-Xf); `ui show` shows it where
  `x11` or `x11_floating` is true and there is an X display.

  A parameter's line:

      {"index":0,"id":0,"name":"Sustain","module":"sustain","min":0,"max":1,"default":0,"stepped":true,
       "enum":false,"toggle":true,"readonly":false,"hidden":false,"automatable":true,"bypass":false,
       "periodic":false,"modulatable":false,"per_note":false,"labels":[{"value":0,"label":"0.000000"},…]}

  `index` is the protocol's control index, `id` its symbol (decimal). `module` is CLAP's module path (`/A Filters/`
  in Surge XT), for pages. `toggle`: stepped from 0 to 1. `labels`: the plugin's text for each value of a stepped
  parameter of at most 128 values (empty otherwise). `readonly` parameters are monitors; `hidden` ones are meant to
  be left out. A plugin's own prints to stdout go to stderr. A failure: an error line, exit status 1.
- **`params`** (a command of the running process): a `#PAR> {…}` line per parameter, the same JSON as `--describe`,
  then `#PAR> end N` (also for none).
- **Rescans:** when the plugin rescans its parameters, clapjack says what changed (nothing when nothing did: a state
  load reads them again):
  - `#PAR> changed all`: the list itself (ids, their order). `params` gives the new one.
  - `#PAR> changed info`, then the `#PAR> {…}` lines of the parameters whose description changed, then
    `#PAR> end N`. Surge XT renames its oscillators' parameters after a preset load (9 for its Bass 1).
  - `#PAR> changed text`, the same for parameters whose value labels changed (CLAP_PARAM_RESCAN_TEXT,
    `patches/0004`).
  - A rescan of values gives `#CTR>` lines, as before.

  The controls (`#CTR>`, `set`) stay those clapjack loaded until it runs again. CLAP has no declaration that a plugin
  may do this: any plugin can.

## The protocol, where it differs from LV2

Everything in ZYNTHIAN.md holds unless said here.

- **Controls** are the plugin's parameters, in its own order: the control index is the parameter's position, the
  symbol its CLAP id in decimal (`set 3 0.5` sets the fourth parameter, `17=0.5` the one with id 17). Values are
  the parameters' plain values; a stepped parameter takes whole numbers, every value is kept within its range.
  The initial `#CTR>` lines before the prompt are the parameters' values. Read-only parameters are monitors
  (`#MON>`, with `-p`).
- **`#CTR>` echoes:** a value the plugin changed itself (its own automation, a preset or state load) is printed; a
  value the host set isn't.
- **`save state DIR`** writes `DIR/plugin.id` and `DIR/state.clap` (the plugin's CLAP state), making DIR if missing
  and replacing those files if there. **`load state PATH`** takes the directory or its `state.clap`. The replies
  are ZYNTHIAN.md's `#STA>` lines.
- **`save preset [BANK,]LABEL`** saves a host-side preset: the plugin's state in `PWD/PLUGIN.presets.clap/LABEL/`
  (names made file-safe as for LV2) with `preset.txt` (`label=`, `bank=`, `plugin=` lines). The reply is
  `#PRS> file://DIR/ (LABEL)`. CLAP has no standard for a plugin to write presets, so these are clapjack's own,
  as a DAW's preset files wrap a plugin's state.
- **`presets`** lists the plugin's own presets (CLAP preset discovery, `clap-preset:` URIs), then the host-side
  presets of this plugin under PWD and each directory of `CLAPJACK_PRESET_PATH` (`:`-separated), then
  `#PRS> end N` (also for none; an LV2 plugin's list has no end line, as in jalv). Both kinds of
  URI are percent-encoded, without spaces (zynthian reads a `#PRS>` line's URI up to its first space): a factory
  preset in `/usr/share/Surge Synth Team/…` is `clap-preset:0:/usr/share/Surge%20Synth%20Team/…`.
- **`preset URI`** loads either kind; `presetd` and `presetn` do the same (a CLAP preset or state sets what it
  holds). A failure is `error: unknown preset <URI>: REASON` on stderr.

## Plugins

Checked (M5, 2026-12-22): the golden test with Arch's OB-Xf, OneTrick KEYS and CHONK, SpectMorph and Surge XT and
Oscairn's Basic Synth and Delay; the other tests with Kars, OneTrick KEYS, OB-Xf and free-audio's examples. Known:
- **SpectMorph 0.6.1** returns its plugin factory for any factory id. Oscairn's host took it for a preset discovery
  factory and crashed at the first `presets`; it doesn't any more (`patches/0003`), and SpectMorph lists no presets.
- **Oscairn's own plugins** (Basic Synth) list their factory presets but apply them through Oscairn's sound contexts
  extension, not CLAP's preset-load: `preset` answers `error: unknown preset <…>: Plugin cannot load presets`.
- **Surge XT 1.3.4** reports `default_value` 0 for every parameter (775) in its `clap_param_info`, asked directly
  without a host library in between (2026-12-25), so `--describe` says `"default":0` for all of them. Its real start
  values are the ones it has after loading: clapjack's `#CTR>` lines (Global Volume 0.96, Osc 1 Volume 1).
- **Per-note checks:** Surge XT applies CLAP tuning and per-note PARAM_MOD on its voices. Basic Synth takes pressure
  and volume expressions only, and free-audio's ADSR test plugin has one envelope, no voices: it flags its
  parameters per-note but ignores per-note modulation.

## Timed automation

The TPI area of ZYNTHIAN.md (`--automation-fd`, `--automation-shm`, the command line's `at`, `ramp`, `mod`,
`release`, `automation stats`; targets are control indices) drives a CLAP plugin's parameters as it drives an LV2 plugin's
properties, with their rules:

- A SET is a CLAP parameter event at its frame (an LV2 control port gets one value per block). A RAMP is a value
  every 32 frames of each block it runs in (a ramp starting within a block: from the next block on), a RELEASE
  keeps the value.
- Automated values print no #CTR> line; the host's own values (set, a preset or state) still do as above.
- A state or preset stores what the plugin has: the automated value, as an LV2 property's. `base` does nothing for
  a parameter the automation drives (as for a property).
- A MOD record (TPI_MOD, the command line's `mod N OFFSET [DUR]`) is CLAP's modulation: PARAM_MOD with the offset,
  in the parameter's units, around its value. The value itself stays: a set, a preset, the state and the plugin's
  window keep it, and an offset holds across sets of it (base 0.5, offset -0.25: the plugin plays 0.25; set to 1, it
  plays 0.75). With DUR (us) the offset ramps from the one it has, every 32 frames; RELEASE ends it (offset 0) and
  the value automation together. Only for parameters the plugin marks modulatable (`"modulatable":true` of `#PAR>`
  and `--describe`): other targets count it invalid (`automation stats`), the command line says
  `error: automation: control N takes no modulation`. Offsets lost while bypassed are sent again after it.

Not yet: CLAP's state-context for presets, the plugin's own window (`ui`), SysEx, block
lengths beyond the one the plugin was made for, a pool that grows with the plugin's load (helpers are fixed by
`--threads`).

## Tests

With a JACK server (PipeWire's: run them under `pw-jack`), JACK-Client and numpy:

- `test/test_clap_e2e.py build/clapjack [PLUGIN.clap ...]`: Kars, OneTrick KEYS and OB-Xf (Arch: dpf-plugins-clap,
  ot-keys-clap, ob-xf-clap) load, show their ports, sound a note, stop after its release, quit with 0.
- `test/test_clap_protocol.py build/clapjack`: the protocol above with Kars.
- `test/test_clap_automation.py build/clapjack`: timed automation of Kars's volume on a held note (`at`, `ramp`,
  `release`, no echoes, `automation stats`); levels compared as ratios, since Kars's note decays.
- `test/test_clap_mod.py build/clapjack`: modulation (`mod`) of Oscairn's Basic Synth's level on a held note: an
  offset sounds as a plain set of the sum while the parameter keeps its value, holds across a set, ramps, ends at a
  release; refused on a parameter that takes none.
- `test/test_clap_notes.py build/clapjack`: the note ring, with the test as zynthian (a ring in shared memory,
  records from its JACK cycle): ring notes sound under their ids and come back in `#NOTE> end`, two notes of one key,
  a note on and off in one frame, a note at its record's frame of the cycle, JACK notes skipped while attached and
  playing after `notes detach`, `notes attach` at run time, a bad ring refused; with Surge XT, a pitch record
  doubling a held note's frequency and a per-note modulation of its Osc 1 volume making it quieter, the next note
  untouched. `meson test test_clap_notes` (unit): the reader against zynring.h's own producer and encoders, value
  by value, a producer index going back.
- `test/run_vm_tests.sh [PATH/clap-plugins.clap]`: all of them (the CLAP and the LV2 end-to-end tests) in a test VM,
  not on a desktop's audio server: zynthian-ui's `tools/vm_new.sh --owner WHO --purpose WHY NAME` (Arch), there
  `sudo pacman -S --needed meson rust dpf-plugins-clap ot-keys-clap ob-xf-clap mimid-lv2`, the tree (or a build
  from a current Arch desktop) rsynced in. The script stops the kiosk session and starts jack2's dummy backend
  (/opt/jack). The LV2 automation test's xrun check fails there also on unchanged jalv-ease (9 xruns, 2026-12-22).
- `test/test_protocol_golden.py --jalv build/clapjack`: also the CLAP plugins above (`clap-*` cases; Oscairn's with
  `OSCAIRN_PLUGINS=BUILD/plugins`), the LV2 cases' commands on parameters, presets and states.
- `test/test_clap_gui.py build/clapjack` (an X display; run_vm_tests.sh starts Xvfb): OB-Xf (JUCE) and Nekobi (DPF), with
  both kinds of window: shown, its editor a child of it, hidden and shown again (the same window), closed by a window
  manager's WM_DELETE_WINDOW (hidden, kept), shown again, no X error. Without the atoms made at the connection it fails.
- `test/test_clap_threads.py build/clapjack`: Firefly Synth (CLAPJACK_POOL_PLUGIN, else `/usr/lib/clap`'s or `~/.clap`'s; skipped
  without it) with a chord: no pool without `--threads`; with 3 helpers its tasks run on them, none refused, no
  error, and a block takes less than 0.7 of the serial one. It loads at all only with `patches/0006` (null buffer
  lists for a plugin without audio inputs).
- `test/test_clap_tool.py build/clapjack`: `--scan` with Kars, a text file and a library that crashes in its entry
  (built with cc: each an error line, the rest listed), `--describe` of Kars and OB-Xf (which logs to stdout), a
  missing plugin, `params` against `--describe` and the end lines, the notes of Kars and Surge XT, Surge XT's rescan
  after a preset load (`#PAR> changed info` with its 9 renamed parameters).
- `test/test_clap_mpe.py build/clapjack PATH/clap-plugins.clap`: free-audio's Synth (CLAP notes alone) plays a channel's
  bend, an MPE member's bend (48 semitones' range) and a master's bend sent before the note at the right pitch, and
  still sounds after 400 notes in under a second (NOTE_END frees the ids); each NOTE_END comes back as
  `#NOTE> end`, with the key and channel of a note on channel 11. `cargo test` covers the rules one by one.
- `test/test_clap_plugins.py build/clapjack PATH/clap-plugins.clap`: with free-audio's example plugins (built from
  https://github.com/free-audio/clap-plugins): DC Offset's output is its parameter, so a SET stamped for a frame in
  the middle of a block must show first at exactly that frame; a ramp, a release; Latency's 0.2 s as its output's
  capture latency in JACK; the order port and the ports' JACK metadata; Gain's built-in presets listed as
  clap-preset: URIs and loaded.
- `cargo test` in `rust/`: the C interface, presets and states on disk, and real plugins played on an audio thread
  (`rust/tests/play.rs`; `CLAPJACK_TEST_PLUGINS` to name others). `rust/tests/allocation.rs` counts the audio
  thread's allocations (a counting global allocator) and asserts none: clapjack_process and clapjack_output_events
  around a stand-in plugin (Oscairn's, nothing loaded), the MPE translation, and the real plugins after 32 warm-up
  blocks (a plugin's own allocations count there too).

The LV2 tests of ZYNTHIAN.md still apply. `LV2_PATH` must not name `build/test` itself (lilv crashes on meson's
`*.p` directories there): use a directory of links to `build/test/*.lv2`.
