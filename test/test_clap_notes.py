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
time; a ring with a bad header is refused."""
import jack, mmap, numpy as np, os, queue, struct, subprocess, sys, threading, time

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
            for data, nid, offset in ring_notes:
                at = HEADER + (w % CAPACITY) * RECORD
                struct.pack_into("<IIIBBBBBB2x8sI", ring, at, (f0 + offset) & 0xFFFFFFFF, nid, 0, 0xFF, 0xFF, 0,
                                 len(data), data[0] & 0x0F, data[1], bytes(data).ljust(8, b"\0"), 0)
                w += 1
            struct.pack_into("<I", ring, W_WRITE, w & 0xFFFFFFFF)  # x86: stores in order (the commit)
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


failures = []


def check(what, ok, detail: object = ""):
    print(("ok   " if ok else "FAIL ") + what + ("" if ok else f": {detail}"))
    if not ok:
        failures.append(what)


def ends(lines):
    return [l.split()[2:] for l in lines if l.startswith("#NOTE> end ")]


A, B, C = 1 << 28 | 11, 2 << 28 | 12, 3 << 28 | 13  # zynthian's ids: origin in bits 28 to 30
start = drain(3.0)
check("--notes-shm: #NOTE> ring attached 1024 before the prompt",
      "#NOTE> ring attached 1024" in start and start.index("#NOTE> ring attached 1024") < len(start), start)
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

cmd("quit")
try:
    rc = p.wait(timeout=5)
except subprocess.TimeoutExpired:
    p.kill()
    rc = "hung"
check("quit: status 0", rc == 0, rc)
c.deactivate()
for name in (SHM, bad):
    os.unlink(f"/dev/shm{name}")
print("PASS" if not failures else f"FAIL ({len(failures)})")
sys.exit(1 if failures else 0)
