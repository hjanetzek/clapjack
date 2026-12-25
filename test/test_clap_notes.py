#!/usr/bin/env python3
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: AGPL-3.0-or-later

"""The note ring (zynring.h v2, notes with zynthian's ids) as a CLAP plugin's note input (needs a JACK server,
JACK-Client, numpy; Oscairn's Basic Synth test plugin).

  python3 test/test_clap_notes.py build/clapjack [oscairn-basic-synth.clap]

This client plays zynthian's part: it makes a ring in a POSIX shared memory object and writes note records into it
from its JACK cycle, stamped with JACK frame times, as the expander will; its MIDI port goes to clapjack too (the
edge that orders the graph, and JACK MIDI notes that must be skipped while the ring gives them). clapjack is started
with --notes-shm, so "#NOTE> ring attached 1024" comes before the prompt. Checked: a ring note sounds and its
NOTE_END comes back under the ring's id (#NOTE> end ID KEY CHAN plugin); two notes of one key are two notes, each
ended by its own note off; a note starts at its record's frame of the cycle; JACK MIDI's note ons are skipped
while attached (notes stats: ignored) and play again after "notes detach"; "notes attach NAME" attaches at run
time; a ring with a bad header is refused. Per-note data (zynring.h's "Per-note expression" and "Per-note parameter
modulation"), with Surge XT (polyphonic, it takes both; Basic Synth takes no tuning, free-audio's ADSR test plugin
has no voices for per-note modulation): a pitch record of +12 semitones on a held note doubles its frequency; a
PARAM record of its per-note Osc 1 volume makes that note quieter and leaves the next note alone; records for an id
with no note are counted."""
import ctypes, jack, mmap, numpy as np, os, queue, struct, subprocess, sys, threading, time

jalv = os.path.abspath(sys.argv[1])
plugin = sys.argv[2] if len(sys.argv) > 2 else os.path.join(
    os.environ.get("OSCAIRN_PLUGINS", os.path.expanduser("~/oscairn-clap")), "oscairn-basic-synth.clap")
if not os.path.exists(plugin):
    sys.exit(f"FAIL: no {plugin} (OSCAIRN_PLUGINS: Oscairn's CLAP test plugins)")

NAME = "cjnotes-synth"
CAPACITY = 1024
HEADER, RECORD = 128, 32  # sizeof(zynring), sizeof(zynring_midi)
# zynring's fields (offsets in its header)
W_WRITE, W_STALL, W_LIVE = 16, 32, 68
SHM = f"/cjnotes-{os.getpid()}"


def make_ring(name, magic=0x474E525A):
    fd = os.open(f"/dev/shm{name}", os.O_CREAT | os.O_RDWR | os.O_EXCL, 0o600)
    os.ftruncate(fd, HEADER + CAPACITY * RECORD)
    m = mmap.mmap(fd, HEADER + CAPACITY * RECORD)
    os.close(fd)
    struct.pack_into("<IIII", m, 0, magic, 2, RECORD, CAPACITY)
    struct.pack_into("<I", m, W_STALL, 0)  # no watchdog here
    return m


ring = make_ring(SHM)
u32 = lambda off: struct.unpack_from("<I", ring, off)[0]  # noqa: E731
# The write index as the producer's one 32-bit store (struct.pack_into clears its bytes first: a reader could see 0)
write_index = ctypes.c_uint32.from_buffer(ring, W_WRITE)

c = jack.Client("cjnotes", no_start_server=True)
midi = c.midi_outports.register("midi")
rec = c.inports.register("rec")
lock = threading.Lock()
jack_notes, ring_notes, buf = [], [], []
blocks = {"n": 0}


@c.set_process_callback
def process(_frames):
    midi.clear_buffer()
    f0 = c.last_frame_time
    with lock:
        for m in jack_notes:
            midi.write_midi_event(0, m)
        jack_notes.clear()
        # The producer: records only while a reader is live, each at f0 + its offset (or the next cycle's)
        if u32(W_LIVE):
            w = u32(W_WRITE)
            for record in ring_notes:
                data, nid, offset = record[:3]
                flags, key = (record[3], record[4]) if len(record) > 3 else (0, data[1])
                chan = 0 if flags else data[0] & 0x0F
                at = HEADER + (w % CAPACITY) * RECORD
                struct.pack_into("<IIIBBBBBB2x8sI", ring, at, (f0 + offset) & 0xFFFFFFFF, nid, 0, 0xFF, 0xFF, flags,
                                 len(data), chan, key, bytes(data).ljust(8, b"\0"), 0)
                w += 1
            if ring_notes:
                write_index.value = w & 0xFFFFFFFF  # the commit, after the records (x86: stores in order)
            ring_notes.clear()
        buf.append(rec.get_array().copy())
        blocks["n"] += 1


c.activate()
p = subprocess.Popen([jalv, "-n", NAME, "--notes-shm", SHM, plugin], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                     stderr=subprocess.PIPE, text=True, bufsize=1)
out = queue.Queue()
threading.Thread(target=lambda: [out.put(l.rstrip("\n")) for l in p.stdout], daemon=True).start()
threading.Thread(target=lambda: [None for _ in p.stderr], daemon=True).start()


def drain(seconds=0.0):
    got, end = [], time.time() + seconds
    while True:
        try:
            got.append(out.get(timeout=max(0.0, end - time.time())))
        except queue.Empty:
            return got


def cmd(line):
    p.stdin.write(line + "\n")
    p.stdin.flush()


def audio(seconds=0.3):
    with lock:
        buf.clear()
    time.sleep(seconds)
    with lock:
        return np.concatenate(buf) if buf else np.zeros(1)


def rms(seconds=0.3):
    return float(np.sqrt(np.mean(audio(seconds) ** 2)))


def play(data, nid, offset=0):
    with lock:
        ring_notes.append((bytes(data), nid, offset))


UMP, PARAM = 0x10, 0x40  # ZYNRING_MIDI_UMP, ZYNRING_MIDI_PARAM


def expr_pitch(key, semitones):
    """zynring_ump_expr_encode(ZYNRING_EXPR_PITCH, ...): per-note pitch bend, +-48 semitones (word 0, word 1)"""
    v = min(max(semitones / 48.0, -1.0), 1.0)
    return struct.pack("<II", 0x4 << 28 | 0x6 << 20 | key << 8, min(int(2 ** 31 + v * 2 ** 31 + 0.5), 0xFFFFFFFF))


def per_note(nid, flags, data, key=60):
    """A record of a note's expression (UMP) or modulation (PARAM): its id, flags and 8 data bytes"""
    with lock:
        ring_notes.append((data, nid, 0, flags, key))


def peak_hz(a):
    spectrum = np.abs(np.fft.rfft(a * np.hanning(len(a))))
    return float(np.argmax(spectrum[1:]) + 1) * c.samplerate / len(a)


failures = []


def check(what, ok, detail: object = ""):
    print(("ok   " if ok else "FAIL ") + what + ("" if ok else f": {detail}"))
    if not ok:
        failures.append(what)


def ends(lines):
    return [l.split()[2:] for l in lines if l.startswith("#NOTE> end ")]


A, B, C = 1 << 28 | 11, 2 << 28 | 12, 3 << 28 | 13  # zynthian's ids: origin in bits 28 to 30
start = drain(3.0)
check("--notes-shm: #NOTE> ring attached 1024, before the prompt",
      "#NOTE> ring attached 1024" in start, start)
check("the reader's cursor is live", u32(W_LIVE) != 0, u32(W_LIVE))
for _ in range(40):
    if f"{NAME}:midi_in" in [x.name for x in c.get_ports(f"{NAME}:")]:
        break
    time.sleep(0.05)
c.connect("cjnotes:midi", f"{NAME}:midi_in")
outs = [x.name for x in c.get_ports(f"{NAME}:", is_audio=True, is_output=True)]
c.connect(outs[0], "cjnotes:rec")
cmd("set 12 1")  # Sustain 1: a held note holds its level
time.sleep(0.3)
silence = rms(0.2)

# JACK MIDI's notes are skipped while the ring gives them
with lock:
    jack_notes.append(bytes([0x90, 57, 100]))
skipped = rms(0.4)
with lock:
    jack_notes.append(bytes([0x80, 57, 0]))
check("a JACK MIDI note on plays nothing while attached", skipped <= silence + 1e-6, f"{skipped:.6f}")
time.sleep(0.1)  # the note off's cycle
drain()
cmd("notes stats")
stats = [l for l in drain(0.5) if l.startswith("#NOTE> ring stats")]
check("notes stats counts the skipped JACK notes", stats and "ignored=2" in stats[0], stats)

# A ring note sounds, ends by its note off, and its NOTE_END comes back under its id
play([0x90, 57, 100], A)
one = rms(0.4)
check("a ring note sounds", one > 10 * (silence + 1e-6), f"{one:.6f}")
play([0x80, 57, 0], A)
time.sleep(0.6)
gone = rms(0.2)
check("its note off ends it", gone < one * 0.05, f"held {one:.6f}, after {gone:.6f}")
got = ends(drain(0.5))
check("#NOTE> end with the ring's id, key and channel", [str(A), "57", "0", "plugin"] in got, got)

# Two notes of one key: two notes, each ended by its own note off
play([0x90, 60, 100], A + 1)
play([0x90, 60, 100], B)
both = rms(0.4)
play([0x80, 60, 0], A + 1)
time.sleep(0.6)
still = rms(0.3)
check("two notes of one key: the second sounds after the first's note off", still > both * 0.3,
      f"both {both:.6f}, after the first's off {still:.6f}")
play([0x80, 60, 0], B)
time.sleep(0.6)
check("its own note off ends the second", rms(0.2) < both * 0.05)
got = ends(drain(0.5))
check("each ended under its own id", [str(A + 1), "60", "0", "plugin"] in got and [str(B), "60", "0", "plugin"] in got,
      got)

# An expression record reaches the plugin (Basic Synth takes no tuning: counted here, heard with Surge XT below)
play([0x90, 57, 100], A + 3)
time.sleep(0.1)
per_note(A + 3, UMP, expr_pitch(57, 12.0), 57)
time.sleep(0.1)
play([0x80, 57, 0], A + 3)
time.sleep(0.6)
drain()
cmd("notes stats")
stats = [l for l in drain(0.5) if l.startswith("#NOTE> ring stats")]
check("notes stats counts the expression", stats and "exprs=1 " in stats[0], stats)

# A note on and its note off in one frame: in the ring's order (no note left hanging)
with lock:
    ring_notes.append((bytes([0x90, 62, 100]), C + 1, 0))
    ring_notes.append((bytes([0x80, 62, 0]), C + 1, 0))
time.sleep(0.6)
check("a note on and off in one frame keep the ring's order: nothing left sounding", rms(0.2) < one * 0.05)
got = ends(drain(0.5))
check("... and its end comes back", [str(C + 1), "62", "0", "plugin"] in got, got)

# A note starts at its record's frame of the cycle (written for the next cycle: frame f0 + nframes + 100)
nframes = c.blocksize
with lock:
    buf.clear()
    ring_notes.append((bytes([0x90, 64, 100]), C, nframes + 100))
time.sleep(0.4)
with lock:
    a = np.concatenate(buf)
onset = int(np.argmax(np.abs(a) > 1e-7)) if np.any(np.abs(a) > 1e-7) else -1
check("a note starts at its record's frame of the cycle", onset >= 0 and onset % nframes in (100, 101),
      f"onset at {onset} ({onset % nframes if onset >= 0 else '-'} into its block of {nframes})")
play([0x80, 64, 0], C)
time.sleep(0.6)

# Detached: JACK MIDI's notes play again; attached again at run time
drain()
cmd("notes detach")
check("notes detach: #NOTE> ring detached", "#NOTE> ring detached" in drain(0.5))
check("its cursor given back", u32(W_LIVE) == 0, u32(W_LIVE))
with lock:
    jack_notes.append(bytes([0x90, 57, 100]))
played = rms(0.4)
with lock:
    jack_notes.append(bytes([0x80, 57, 0]))
check("detached: JACK MIDI's notes play again", played > 10 * (silence + 1e-6), f"{played:.6f}")
time.sleep(0.6)
cmd(f"notes attach {SHM}")
check("notes attach NAME at run time", "#NOTE> ring attached 1024" in drain(0.5))
play([0x90, 57, 100], A + 2)
again = rms(0.4)
play([0x80, 57, 0], A + 2)
check("attached again: ring notes sound", again > 10 * (silence + 1e-6), f"{again:.6f}")
time.sleep(0.6)

# A ring with a bad header is refused (and the attached one detached first)
bad = SHM + "-bad"
bad_ring = make_ring(bad, magic=0x12345678)
cmd(f"notes attach {bad}")
said = drain(0.5)
check("a bad ring: #NOTE> ring error", any(l.startswith("#NOTE> ring error not a zynring") for l in said), said)
cmd("notes attach /cjnotes-none")
check("no such ring: #NOTE> ring error", any(l.startswith("#NOTE> ring error") for l in drain(0.5)))

def quit_clapjack():
    cmd("quit")
    try:
        rc = p.wait(timeout=5)
    except subprocess.TimeoutExpired:
        p.kill()
        rc = "hung"
    check("quit: status 0", rc == 0, rc)


quit_clapjack()

# Per-note data heard: Surge XT (its voices take tuning and per-note modulation), on the same ring
SURGE = os.environ.get("SURGE_CLAP", "/usr/lib/clap/Surge XT.clap")
OSC1_VOLUME = 371918427  # "A Osc 1 Volume", modulatable per note
if not os.path.exists(SURGE):
    print(f"skip per-note data heard: no {SURGE} (surge-xt-clap)")
else:
    NAME = "cjnotes-surge"
    p = subprocess.Popen([jalv, "-n", NAME, "--notes-shm", SHM, SURGE], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                         stderr=subprocess.PIPE, text=True, bufsize=1)
    out = queue.Queue()
    threading.Thread(target=lambda: [out.put(l.rstrip("\n")) for l in p.stdout], daemon=True).start()
    threading.Thread(target=lambda: [None for _ in p.stderr], daemon=True).start()
    check("Surge XT: attached", "#NOTE> ring attached 1024" in drain(15.0))
    for _ in range(100):
        if [x for x in c.get_ports(f"{NAME}:", is_audio=True, is_output=True)]:
            break
        time.sleep(0.05)
    c.connect("cjnotes:midi", f"{NAME}:midi_in")
    c.connect([x.name for x in c.get_ports(f"{NAME}:", is_audio=True, is_output=True)][0], "cjnotes:rec")
    time.sleep(0.5)

    play([0x90, 57, 100], B + 1)
    time.sleep(0.5)
    a = audio(0.5)
    before, held = peak_hz(a), float(np.sqrt(np.mean(a ** 2)))
    per_note(B + 1, UMP, expr_pitch(57, 12.0), 57)
    time.sleep(0.3)
    after = peak_hz(audio(0.5))
    check("Surge XT: a pitch record of +12 semitones doubles the note's frequency", abs(after / before - 2.0) < 0.05,
          f"{before:.1f} Hz, then {after:.1f} Hz")
    per_note(B + 1, UMP, expr_pitch(57, 0.0), 57)
    per_note(B + 1, PARAM, struct.pack("<If", OSC1_VOLUME, -0.6), 57)
    time.sleep(0.3)
    modulated = rms(0.4)
    check("Surge XT: a PARAM record of the note's Osc 1 volume makes it quieter", modulated < held * 0.7,
          f"held {held:.5f}, modulated {modulated:.5f}")
    play([0x80, 57, 0], B + 1)
    time.sleep(1.5)
    play([0x90, 57, 100], B + 2)
    time.sleep(0.5)
    fresh = rms(0.4)
    check("Surge XT: the next note is neither modulated nor bent", fresh > held * 0.8 and abs(peak_hz(audio(0.5)) / before - 1.0) < 0.05,
          f"held {held:.5f}, next note {fresh:.5f}")
    play([0x80, 57, 0], B + 2)
    per_note(B + 99, PARAM, struct.pack("<If", OSC1_VOLUME, -0.6), 57)  # an id that never played
    time.sleep(0.3)
    drain()
    cmd("notes stats")
    stats = [l for l in drain(0.5) if l.startswith("#NOTE> ring stats")]
    check("Surge XT: expressions and modulations counted; the one for an unknown id skipped",
          stats and "exprs=2 " in stats[0] and "mods=2 " in stats[0] and "unknown=1" in stats[0], stats)
    quit_clapjack()

c.deactivate()
for name in (SHM, bad):
    os.unlink(f"/dev/shm{name}")
print("PASS" if not failures else f"FAIL ({len(failures)})")
sys.exit(1 if failures else 0)
