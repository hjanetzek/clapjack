# clapjack: CLAP plugins with jalv's zynthian protocol

clapjack is our jalv (branch `ease-1.10`, see [ZYNTHIAN.md](ZYNTHIAN.md)) hosting CLAP plugins as well, so that
zynthian's CLAP engine can mirror its jalv engine. LV2 plugins run as before; a `.clap` argument runs a CLAP plugin
through Oscairn's CLAP host (`third_party/oscairn`, imported by `tools/import-oscairn.sh`) and clapjack's C interface
to it (`rust/`, `src/clap_plugin.h`). The program is AGPL-3.0-or-later once built with it.

## Running a CLAP plugin

    jalv -n NAME PATH.clap[#ID]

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

**Latency:** the plugin's (CLAP's latency extension) is reported to JACK as an LV2 plugin's latency port is: on its
output ports' capture latency and its input ports' playback latency, once it runs and again when the plugin
changes it. (jalv's latency callback had set it on the ports it read from, the same direction, so no port
downstream saw it; fixed here for LV2 as well.)

**Options:** `-n`, `-b`, `-p`, `--automation-fd/-shm`, `--automation-order` (the order port) and `--jack-metadata`
(each port's order and pretty name, from the plugin's port name) work as for LV2. `-B` (LV2 bundles) and `-D`
(LV2 preset defaults) don't apply to a CLAP plugin. Without a GUI frontend `ui` answers `error: invalid command`,
as jalv's console does.

**Ports:** one JACK audio port per channel of its audio ports (`in_1`, `in_2`, …, `out_1`, `out_2`, …; the soft
bypass pairs them as for LV2), `midi_in` and `midi_out` where it has note ports. MIDI in and out are short messages
at their frames (no SysEx yet). The transport is JACK's (bars and beats where JACK has them).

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
  presets of this plugin under PWD and each directory of `CLAPJACK_PRESET_PATH` (`:`-separated). Both kinds of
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

## Timed automation

The TPI area of ZYNTHIAN.md (`--automation-fd`, `--automation-shm`, the command line's `at`, `ramp`, `release`,
`automation stats`; targets are control indices) drives a CLAP plugin's parameters as it drives an LV2 plugin's
properties, with their rules:

- A SET is a CLAP parameter event at its frame (an LV2 control port gets one value per block). A RAMP is a value
  every 32 frames of each block it runs in (a ramp starting within a block: from the next block on), a RELEASE
  keeps the value.
- Automated values print no #CTR> line; the host's own values (set, a preset or state) still do as above.
- A state or preset stores what the plugin has: the automated value, as an LV2 property's. `base` does nothing for
  a parameter the automation drives (as for a property).

Not yet (see the plan's milestones): TPI_MOD as CLAP modulation, CLAP's state-context for presets, MPE, the
plugin's own window (`ui`), SysEx, block lengths beyond the one the plugin was made for.

## Tests

With a JACK server (PipeWire's: run them under `pw-jack`), JACK-Client and numpy:

- `test/test_clap_e2e.py build/jalv [PLUGIN.clap ...]`: Kars, OneTrick KEYS and OB-Xf (Arch: dpf-plugins-clap,
  ot-keys-clap, ob-xf-clap) load, show their ports, sound a note, stop after its release, quit with 0.
- `test/test_clap_protocol.py build/jalv`: the protocol above with Kars.
- `test/test_clap_automation.py build/jalv`: timed automation of Kars's volume on a held note (`at`, `ramp`,
  `release`, no echoes, `automation stats`); levels compared as ratios, since Kars's note decays.
- `test/run_vm_tests.sh [PATH/clap-plugins.clap]`: all of them (the CLAP and the LV2 end-to-end tests) in a test VM,
  not on a desktop's audio server: zynthian-ui's `tools/vm_new.sh --owner WHO --purpose WHY NAME` (Arch), there
  `sudo pacman -S --needed meson rust dpf-plugins-clap ot-keys-clap ob-xf-clap mimid-lv2`, the tree (or a build
  from a current Arch desktop) rsynced in. The script stops the kiosk session and starts jack2's dummy backend
  (/opt/jack). The LV2 automation test's xrun check fails there also on unchanged jalv-ease (9 xruns, 2026-12-22).
- `test/test_protocol_golden.py --jalv build/jalv`: also the CLAP plugins above (`clap-*` cases; Oscairn's with
  `OSCAIRN_PLUGINS=BUILD/plugins`), the LV2 cases' commands on parameters, presets and states.
- `test/test_clap_mpe.py build/jalv PATH/clap-plugins.clap`: free-audio's Synth (CLAP notes alone) plays a channel's
  bend, an MPE member's bend (48 semitones' range) and a master's bend sent before the note at the right pitch, and
  still sounds after 400 notes in under a second (NOTE_END frees the ids). `cargo test` covers the rules one by one.
- `test/test_clap_plugins.py build/jalv PATH/clap-plugins.clap`: with free-audio's example plugins (built from
  https://github.com/free-audio/clap-plugins): DC Offset's output is its parameter, so a SET stamped for a frame in
  the middle of a block must show first at exactly that frame; a ramp, a release; Latency's 0.2 s as its output's
  capture latency in JACK; the order port and the ports' JACK metadata; Gain's built-in presets listed as
  clap-preset: URIs and loaded.
- `cargo test` in `rust/`: the C interface, presets and states on disk, and real plugins played on an audio thread
  (`rust/tests/play.rs`; `CLAPJACK_TEST_PLUGINS` to name others).

The LV2 tests of ZYNTHIAN.md still apply. `LV2_PATH` must not name `build/test` itself (lilv crashes on meson's
`*.p` directories there): use a directory of links to `build/test/*.lv2`.
