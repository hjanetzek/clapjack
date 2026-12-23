# zynthian's jalv

zynthian's fork of jalv (branch `ease-1.10`, based on jalv 1.10.0): the LV2 host that zynthian's
jalv engine (zynthian-ui `zyngine/zynthian_engine_jalv.py`) runs, one process per plugin. The
zynthian parts sit in their own files with small hooks in upstream's:

| File | What |
|---|---|
| src/zynthian.c, .h | the line protocol on stdin/stdout, presets and states by command, quick exit, the C numeric locale |
| src/automation.c, .h, src/tpi.h | timed automation from a shared memory area (rings per writer) |
| src/jack.c | hooks: automation in the process callback, soft bypass, the order port, `--jack-metadata` |
| src/console/jalv_console.c, src/gtk/jalv_gtk.c | options, the command reading, `-H` (GTK) |
| src/clap.c, .h, src/clap_none.c, rust/, third_party/oscairn/ | clapjack (`-Dclap=enabled`): the same program hosting CLAP plugins too, see [CLAPJACK.md](CLAPJACK.md); jalv itself is built without it |

## The protocol

Commands (one per line): `set INDEX|SYMBOL VALUE`, `SYMBOL=VALUE`, `base INDEX|SYMBOL VALUE`, `controls`, `monitors`,
`presets`, `preset`/`presetd`/`presetn URI`, `save preset [BANK_URI,]LABEL`, `save state DIR`,
`load state PATH`, `bypass 0|1`, `ui show|hide|toggle` (GTK), `at`/`ramp`/`release`/`automation
stats` (timed automation), `help`, `quit`. INDEX is the control's index (ports, then properties),
not the port index.

`base` is for controls the timed automation drives: jalv keeps a base for each automated port
(the host's value from before the automation, or set while it runs), and `save preset`/`save
state` store the base, not the automated value. `base` sets it without touching the plugin's value
(a `set` would reach the plugin for one block, until the automation's next value, and become the
base then). A port the automation doesn't drive is set, as with `set`; for a property it drives,
`base` does nothing (the plugin's own state stores its properties). zynthian sends it when the user
moves a modulated controller. Older jalvs answer `base` with `error: invalid command` on stderr
and change nothing.

Output: `#CTR> IDX#SYM=VAL` (control changes), `#MON> IDX#SYM=VAL` (outputs, with `-p`), `#PRS> URI
(LABEL)`, `#STA> saved|loaded ...`, `#STA> error CMD: REASON`, `#GUI> shown|hidden`, `#AUT> ...`, `bypass=N` after
`controls`, one prompt line `> ` after the initial values. Numbers always with a dot (the main
thread uses the C numeric locale; JUCE plugins switch the process locale).

State commands answer on stdout, one line each, in the order of the commands: `save state DIR`
with `#STA> saved DIR`, `load state PATH` with `#STA> loaded FILE` (PATH's `state.ttl`), `save
preset` with `#PRS> URI (LABEL)`. A failure is `#STA> error CMD: REASON`, CMD the command's name
(`save state`, `load state`, `save preset`), REASON free text for the log (e.g. `#STA> error load
state: can't load /tmp/x/state.ttl`). Every other error is an `error: ...` line on stderr; it
never answers a state command. stderr isn't buffered, stdout is flushed after each batch of
commands read, so with both on one pipe an `error:` line of a later command can come before a
state command's `#STA>` line. A jalv without these replies (older than this protocol) answers a
failing state command with nothing a host can tie to it (`error: can't save preset ...` on
stderr), and `save state`/`load state` with `error: invalid command` if it lacks them.

Options beyond upstream's: `-B DIRS`, `-D`, `--automation-fd FD`, `--automation-shm NAME`,
`--automation-order`, `--jack-metadata`, GTK `-H`. Upstream's `-l` is the block length (the old
fork's `-l DIR` load state is gone: the positional PLUGIN_STATE takes a state or preset).

## Threads: commands run in the main thread

The main thread reads the commands (console: a poll loop; GTK: a stdin watch in the GTK main
loop), runs them, prints the protocol, and drains the plugin => UI ring (`jalv_update()`, at the
update rate: 15 Hz console, 30 Hz GTK). The process thread (JACK) only writes rings; the plugin's
worker runs in its own thread.

So a command that takes long (the first `preset` of a plugin with one big preset file: Dexed,
Helm; a state restore that loads files in the plugin's restore()) keeps the main thread busy:
the following commands wait, the ring isn't drained, the GTK window doesn't repaint, and a
SIGTERM waits too (the exit ends after 2 s anyway, status 3). Nothing is lost while the ring has
room: what the process thread writes meanwhile are the control output ports at the update rate
(16 bytes each) and the events the plugin sends (patch:Set; MIDI only while a plugin UI exists).

Measured (test/measure_command_block.py, x86-64 VM, jackd2 256 frames; ring 512 KiB = the JACK
MIDI buffer x 16, per direction):

| Scenario | Main thread busy | Ring full after |
|---|---|---|
| Dexed, first preset (4 MB preset file) | 0.16 s | no output ports |
| Helm, first preset | 0.14–0.15 s | 36 min (1 output) |
| Ratatouille state with two NAM models | 0.006 s (models load in the worker) | 12 min (3 outputs) |
| NAM state | < 0.001 s | no output ports |
| Surge XT, Vaporizer2 (~770 parameters) | – | 36 min (1 output port; parameters as properties only on change) |

Later presets of the same plugin take ~1 ms. On an aarch64 board expect several times the busy
time; the ring holds minutes in every case, so the default size stays (a bigger ring costs locked
memory per jalv: two rings of the JACK MIDI buffer size x 16 each). If a plugin ever needs more,
zynthian can pass `-b BYTES`.

## Tests

`meson test` (with `-Dtests=enabled`): symap, the tpi ring and time mapping. By hand, with a JACK
server (`LV2_PATH=build/test` for the test plugins): test_protocol_golden.py (`--gtk` for
jalv.gtk3), test_automation_e2e.py, test_concurrent_close_e2e.py, test_bypass_e2e.py,
test_bypass_events_e2e.py, test_locale_e2e.py (de_DE.UTF-8), test_latency_e2e.py (x42-plugins' dpl:
the plugin's latency on its outputs' capture and its inputs' playback latency), measure_command_block.py.
