clapjack
========

clapjack is jalv (zynthian-ease's fork, branch `ease-1.10`, see [ZYNTHIAN.md](ZYNTHIAN.md)) that also hosts **CLAP**
plugins, through the CLAP host of [Oscairn](https://github.com/oscairn/oscairn) (`third_party/oscairn`, a Rust crate
imported by `tools/import-oscairn.sh`, with clapjack's patches in `patches/`). It speaks the same line protocol as
zynthian-ease's jalv, so zynthian-ease's CLAP engine works like its jalv engine. LV2 plugins run as in jalv.

    meson setup build -Dclap=enabled     # needs cargo; nothing from crates.io (builds offline)
    ninja -C build
    build/clapjack -n NAME PATH.clap[#ID]          # a CLAP plugin as a JACK client
    build/clapjack --scan [PATH ...]               # the CLAP plugins there, as JSON lines
    build/clapjack --describe PATH.clap#ID         # a plugin and its parameters, as JSON lines

With `-Dclap=enabled` meson builds `clapjack` beside `jalv`; jalv, its JACK internal client and GUI programs are built
without the CLAP host and stay as they are. A CLAP plugin gets:

- jalv's zynthian-ease protocol: controls (the CLAP parameters), `#CTR>` echoes, presets (the plugin's own through CLAP
  preset discovery, and host-side ones), `save`/`load state`, bypass, the order port, JACK metadata;
- timed automation from zynthian-ease's shared-memory rings, frame-accurate, ramps every 32 frames;
- JACK MIDI as CLAP notes with note ids and MPE as note expressions (both zones, bend ranges, master values), and
  the plugin's voice ends back as `#NOTE> end` lines;
- its latency reported to JACK; parameter rescans reported by kind (`#PAR> changed all|info|text`);
- CLAP's thread-pool (`--threads N`) for a plugin that renders its voices as tasks;
- its own window (`ui show|hide|toggle`, `--gui x11|gtk`): X11 (Oscairn's, through libxcb), or GTK 3.

[CLAPJACK.md](CLAPJACK.md) says how each works, where the protocol differs from LV2's, and what is tested (Python
end-to-end tests in a test VM, `test/run_vm_tests.sh`; cargo tests in `rust/`). jalv itself gained `--x11-ui` (an LV2
plugin's X11 UI in a plain window, without GTK) along the way; see ZYNTHIAN.md.

License: jalv is ISC; `clapjack` contains Oscairn's code and is AGPL-3.0-or-later (`third_party/oscairn/LICENSE`).


Jalv (upstream)
---------------

Jalv (JAck LV2) is a simple host for LV2 plugins.  It runs a plugin, and
exposes the plugin ports to the system, essentially making the plugin an
application.  For more information, see <http://drobilla.net/software/jalv>.

Jalv can be built to run on JACK, where plugin ports are exposed directly as
JACK ports, or via PortAudio, where the plugin is connected to the system
inputs and outputs.

Jalv is useful as a simple way to run a single plugin, or as a test host for
plugin development.  It runs plugins from the command line with no user
interaction, is light enough to run with tools like sanitizers or valgrind, and
is capable of dumping all communication between the plugin and its UI in a
human readable format.  Plugin UIs can be tested in different host toolkits by
using different executables: jalv, jalv.gtk3, jalv.qt5, and jalv.qt6.

 -- David Robillard <d@drobilla.net>
