#!/usr/bin/env python3
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: AGPL-3.0-or-later

"""End-to-end test: JACK MIDI to a plugin whose note port takes CLAP notes alone, as CLAP notes with ids and MPE as
note expressions (rust/src/mpe.rs), with free-audio's Synth (https://github.com/free-audio/clap-plugins: its voices
read the tuning expression, and it reports each voice's end). The pitch it plays, against a plain note's:

- a pitch bend on a channel outside the zones: the channel's notes, MIDI's 2 semitones at full scale;
- after MPE's configuration message (the lower zone, 15 member channels): a member channel's bend, its note, of 48
  semitones (a quarter up: an octave);
- the zone master's bend, sent before a note on a member channel: the note starts with it (2 semitones);
- the plugin's NOTE_END comes back as `#NOTE> end ID KEY CHAN plugin` (CHAN 0 to 15), for each of those notes and for
  one on channel 11 (10), key 77;
- 400 short notes in under a second (0.8 s), more than the 256 note ids: a note after them still sounds, as the plugin's
  NOTE_END frees each id (the hold for plugins without one is 2 s).

Needs a JACK server.

  python3 test/test_clap_mpe.py build/clapjack PATH/clap-plugins.clap
"""

import jack, numpy as np, subprocess, sys, threading, time

jalv, bundle = sys.argv[1], sys.argv[2]
failures = 0


def check(what, ok, detail=""):
    global failures
    print(f"{'ok  ' if ok else 'FAIL'} {what}" + ("" if ok else f": {detail}"))
    failures += not ok


c = jack.Client("cjmpe-test", no_start_server=True)
midi = c.midi_outports.register("midi")
rec = c.inports.register("rec")
lock = threading.Lock()
pending = []  # (frame offset in the next block, bytes), sent in the next block
blocks = []


@c.set_process_callback
def process(n):
    midi.clear_buffer()
    with lock:
        for frame, data in pending:
            midi.write_midi_event(min(frame, n - 1), data)
        pending.clear()
        blocks.append(rec.get_array().copy())


def send(*messages, spread=0):
    """The messages in the next block, `spread` frames apart."""
    with lock:
        pending.extend((i * spread, bytes(m)) for i, m in enumerate(messages))
    time.sleep(3 * c.blocksize / c.samplerate)


def record(seconds, skip=0.08):
    """`seconds` of the output from now, the first `skip` of it dropped (the attack)."""
    with lock:
        blocks.clear()
    time.sleep(seconds)
    with lock:
        a = np.concatenate(blocks) if blocks else np.zeros(1)
    return a[int(skip * c.samplerate):]


def pitch(a):
    """The strongest component's frequency (Hann window, zero-padded, parabolic peak)."""
    w = np.hanning(len(a))
    spectrum = np.abs(np.fft.rfft(a * w, 8 * len(a)))
    i = int(np.argmax(spectrum[1:-1])) + 1
    l, m, r = np.log(spectrum[i - 1:i + 2] + 1e-30)
    offset = 0.5 * (l - r) / (l - 2 * m + r) if (l - 2 * m + r) != 0 else 0.0
    return (i + offset) * c.samplerate / (8 * len(a))


def rms(a):
    return float(np.sqrt(np.mean(a * a))) if a.size else 0.0


def ratio_ok(what, got, base, semitones):
    want = 2 ** (semitones / 12)
    check(f"{what}: {semitones:+.2f} semitones", abs(got / base / want - 1) < 0.01, f"ratio {got / base:.4f}, want {want:.4f}")


c.activate()
p = subprocess.Popen([jalv, "-n", "cjmpe", f"{bundle}#com.github.free-audio.clap.synth"], stdin=subprocess.PIPE,
                     stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
out_lines = []  # read all along: the #NOTE> end lines
threading.Thread(target=lambda: [out_lines.append(l.rstrip("\n")) for l in p.stdout], daemon=True).start()
for _ in range(100):
    if {"cjmpe:midi_in", "cjmpe:out_1"} <= {x.name for x in c.get_ports("cjmpe:")}:
        break
    time.sleep(0.05)
c.connect("cjmpe-test:midi", "cjmpe:midi_in")
c.connect("cjmpe:out_1", "cjmpe-test:rec")
time.sleep(0.3)

A = 69
# A plain note: the reference
send([0x90, A, 100])
a = record(0.35)
base, level = pitch(a), rms(a)
send([0x80, A, 0])
time.sleep(0.4)
check(f"a plain note sounds ({base:.1f} Hz)", level > 1e-3 and 300 < base < 3000, f"rms {level}, {base} Hz")

# A channel's bend outside the zones: its notes, 2 semitones at full scale
send([0x90, A, 100])
send([0xe0, 0x7f, 0x7f])
ratio_ok("channel bend, no zone", pitch(record(0.35)), base, 2 * 8191 / 8192)
send([0x80, A, 0], [0xe0, 0, 0x40])
time.sleep(0.4)

# MPE: the lower zone with 15 member channels; a member's bend is its note's, of 48 semitones
send([0xb0, 101, 0], [0xb0, 100, 6], [0xb0, 6, 15])
send([0x91, A, 100])
send([0xe1, 0, 0x50])
ratio_ok("MPE member bend (48 semitones' range)", pitch(record(0.35)), base, 12)
send([0x81, A, 0], [0xe1, 0, 0x40])
time.sleep(0.4)

# The master's bend before a note: the member's note starts with it (the master's 2 semitones)
send([0xe0, 0x7f, 0x7f])
send([0x92, A, 100])
ratio_ok("MPE master bend replayed on a later note", pitch(record(0.35)), base, 2 * 8191 / 8192)
send([0x82, A, 0], [0xe0, 0, 0x40])
time.sleep(0.4)

# More notes than ids, in under a second: NOTE_END frees them
start = time.monotonic()
for i in range(50):
    send(*[[0x93 + (i + j) % 4, 40 + (i * 8 + j) % 40, 100] if k == 0 else [0x83 + (i + j) % 4, 40 + (i * 8 + j) % 40, 0]
           for j in range(8) for k in range(2)], spread=7)
took = time.monotonic() - start
time.sleep(0.2)
send([0x97, A, 100])
a = record(0.3)
send([0x87, A, 0])
check(f"after 400 notes in {took:.2f} s, a note still sounds", took < 1.2 and rms(a) > 0.3 * level, f"rms {rms(a)} (a plain note's {level})")

# The plugin's NOTE_ENDs come back: #NOTE> end ID KEY CHAN plugin, for the 400 notes and for one on a channel and key
time.sleep(0.5)
ends_before = len([l for l in out_lines if l.startswith("#NOTE> end ")])
send([0x9a, 77, 100])
time.sleep(0.2)
send([0x8a, 77, 0])
time.sleep(1.5)  # its release
ends = [l.split() for l in out_lines if l.startswith("#NOTE> end ")]
check(f"#NOTE> end for the plugin's voices ({ends_before} before the last note)", ends_before >= 400 and all(e[5] == "plugin" for e in ends), ends[-3:])
last = ends[-1] if ends else []
check("#NOTE> end of a note on channel 11, key 77: its id, key and channel", len(ends) > ends_before and last[3:6] == ["77", "10", "plugin"] and int(last[2]) >= 0, last)

p.stdin.write("quit\n")
p.stdin.flush()
try:
    p.wait(10)
except subprocess.TimeoutExpired:
    p.kill()
c.deactivate()
c.close()
print("PASS" if not failures else f"FAIL ({failures})")
sys.exit(1 if failures else 0)
