#!/usr/bin/env python3
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: AGPL-3.0-or-later

"""CLAP modulation from the timed automation: TPI_MOD records as CLAP's PARAM_MOD (needs a JACK server,
JACK-Client, numpy; Oscairn's Basic Synth test plugin).

  python3 test/test_clap_mod.py build/clapjack [oscairn-basic-synth.clap]

Control 1 is the synth's Level (0 to 1, modulatable); control 3, its Oscillator, takes no modulation. A held
note plays while the command line's `mod N OFFSET [DUR]` (the CLI ring's TPI_MOD) moves the level around its
base: base 0.5 with offset -0.25 must sound as a plain level 0.25 does, while the parameter itself stays 0.5
(`controls`). A set of the base under an offset moves both; a ramped offset goes from where it is; `release`
ends the offset. The synth's own curve doesn't matter: levels are compared with plain sets of the same sum."""
import jack, numpy as np, os, queue, subprocess, sys, threading, time

jalv = os.path.abspath(sys.argv[1])
plugin = sys.argv[2] if len(sys.argv) > 2 else os.path.join(
    os.environ.get("OSCAIRN_PLUGINS", os.path.expanduser("~/oscairn-clap")), "oscairn-basic-synth.clap")
if not os.path.exists(plugin):
    sys.exit(f"FAIL: no {plugin} (OSCAIRN_PLUGINS: Oscairn's CLAP test plugins)")

NAME = "cjmod-synth"
LEVEL, OSCILLATOR = 1, 3

c = jack.Client("cjmod", no_start_server=True)
midi = c.midi_outports.register("midi")
rec = c.inports.register("rec")
lock = threading.Lock()
pending, buf = [], []


@c.set_process_callback
def process(n):
    midi.clear_buffer()
    with lock:
        for m in pending:
            midi.write_midi_event(0, m)
        pending.clear()
        buf.append(rec.get_array().copy())


c.activate()
p = subprocess.Popen([jalv, "-n", NAME, plugin], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                     stderr=subprocess.PIPE, text=True, bufsize=1)
out, err = queue.Queue(), queue.Queue()
threading.Thread(target=lambda: [out.put(l.rstrip("\n")) for l in p.stdout], daemon=True).start()
threading.Thread(target=lambda: [err.put(l.rstrip("\n")) for l in p.stderr], daemon=True).start()


def drain(q, seconds=0.0):
    got, end = [], time.time() + seconds
    while True:
        try:
            got.append(q.get(timeout=max(0.0, end - time.time())))
        except queue.Empty:
            return got


def cmd(line):
    p.stdin.write(line + "\n")
    p.stdin.flush()


def rms(seconds=0.3):
    with lock:
        buf.clear()
    time.sleep(seconds)
    with lock:
        a = np.concatenate(buf) if buf else np.zeros(1)
    return float(np.sqrt(np.mean(a ** 2)))


def level(settle=0.3):
    time.sleep(settle)
    return rms()


def value(index):
    """The control's value as the host knows it (`controls`)"""
    drain(out)
    cmd("controls")
    for line in drain(out, 0.5):
        if line.startswith(f"#CTR> {index}#"):
            return float(line.split("=")[1])
    return None


failures = []


def check(what, ok, detail: object = ""):
    print(("ok   " if ok else "FAIL ") + what + ("" if ok else f": {detail}"))
    if not ok:
        failures.append(what)


def near(a, b, rel=0.15):
    return abs(a - b) <= rel * max(abs(b), 1e-9)


start = drain(out, 3.0)
check("the prompt", "> " in start, start)
for _ in range(40):
    if f"{NAME}:midi_in" in [x.name for x in c.get_ports(f"{NAME}:")]:
        break
    time.sleep(0.05)
c.connect("cjmod:midi", f"{NAME}:midi_in")
outs = [x.name for x in c.get_ports(f"{NAME}:", is_audio=True, is_output=True)]
c.connect(outs[0], "cjmod:rec")

cmd("set 12 1")  # Sustain 1: the held note's level is the Level's alone
cmd(f"set {LEVEL} 0.25")
time.sleep(0.2)
with lock:
    pending.append(bytes([0x90, 57, 100]))
quarter = level(0.5)
cmd(f"set {LEVEL} 0.5")
half = level()
cmd(f"set {LEVEL} 0.75")
three_quarters = level()
check("the synth's level follows its Level", 0 < quarter < half < three_quarters, (quarter, half, three_quarters))

cmd(f"set {LEVEL} 0.5")
time.sleep(0.2)
cmd(f"mod {LEVEL} -0.25")
modulated = level()
check("mod -0.25 on 0.5 sounds as 0.25", near(modulated, quarter), f"0.25: {quarter:.4f}, modulated: {modulated:.4f}")
check("the parameter keeps its base 0.5", value(LEVEL) == 0.5, value(LEVEL))

cmd(f"set {LEVEL} 1")
moved = level()
check("a set of the base keeps the offset: 1 - 0.25 sounds as 0.75", near(moved, three_quarters),
      f"0.75: {three_quarters:.4f}, base 1 modulated: {moved:.4f}")
cmd(f"set {LEVEL} 0.5")

cmd(f"mod {LEVEL} 0.25 400000")  # from -0.25 to +0.25 over 0.4 s
time.sleep(0.2)
middle = rms(0.05)
ramped = level(0.4)
check("a ramped offset: on its way, then there (0.5 + 0.25 as 0.75)",
      quarter * 1.1 < middle < three_quarters * 0.95 and near(ramped, three_quarters),
      f"middle {middle:.4f}, end {ramped:.4f} (0.25: {quarter:.4f}, 0.75: {three_quarters:.4f})")

cmd(f"release {LEVEL}")
released = level()
check("release ends the offset: back to 0.5", near(released, half), f"0.5: {half:.4f}, released: {released:.4f}")
check("no #CTR> for the modulation", [l for l in drain(out, 0.2) if l.startswith(f"#CTR> {LEVEL}#")] == [])

drain(err)
cmd(f"mod {OSCILLATOR} 1")
said = drain(err, 0.5)
check("mod on a control that takes no modulation: an error", any("takes no modulation" in l for l in said), said)

cmd("automation stats")
stats = [l for l in drain(out, 0.5) if l.startswith("#AUT> stats")]
check("automation stats: no invalid records", stats and "invalid=0" in stats[0], stats)

with lock:
    pending.append(bytes([0x80, 57, 0]))
cmd("quit")
try:
    rc = p.wait(timeout=5)
except subprocess.TimeoutExpired:
    p.kill()
    rc = "hung"
check("quit: status 0", rc == 0, rc)

c.deactivate()
print("PASS" if not failures else f"FAIL ({len(failures)})")
sys.exit(1 if failures else 0)
