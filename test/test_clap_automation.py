#!/usr/bin/env python3
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: AGPL-3.0-or-later

"""Timed automation of a CLAP plugin's parameters (needs a JACK server, JACK-Client, numpy; DPF's Kars:
Arch's dpf-plugins-clap).

  python3 test/test_clap_automation.py build/clapjack [Kars.clap]

Kars holds a note with sustain on (parameter 0); parameter 2 is its volume (0 to 100). The command line's
timed automation (the TPI area's CLI ring) drives the volume: `at +0 set 2 10` makes the held note quieter,
`ramp 2 100 400000` loud again over 0.4 s, `release 2` keeps the value and a plain `set` works again after it;
no automated value prints a #CTR> line, `automation stats` counts the records. Kars smooths its volume, so the
levels are compared over windows, not at frames. With PipeWire's JACK: `pw-jack python3 test/...`."""
import jack, numpy as np, os, queue, subprocess, sys, threading, time

jalv = os.path.abspath(sys.argv[1])
plugin = sys.argv[2] if len(sys.argv) > 2 else "/usr/lib/clap/Kars.clap"
if not os.path.exists(plugin):
    sys.exit(f"FAIL: no {plugin} (dpf-plugins-clap)")

c = jack.Client("cjaut", no_start_server=True)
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

p = subprocess.Popen([jalv, "-n", "cjaut-kars", plugin], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                     stderr=subprocess.PIPE, text=True, bufsize=1)
out = queue.Queue()
threading.Thread(target=lambda: [out.put(l.rstrip("\n")) for l in p.stdout], daemon=True).start()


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


def rms(seconds):
    with lock:
        buf.clear()
    time.sleep(seconds)
    with lock:
        a = np.concatenate(buf) if buf else np.zeros(1)
    return float(np.sqrt(np.mean(a ** 2)))


failures = []


def check(what, ok, detail):
    print(("ok   " if ok else "FAIL ") + what + ("" if ok else f": {detail}"))
    if not ok:
        failures.append(what)


start = drain(3.0)
check("the prompt", "> " in start, start)
for _ in range(20):
    if "cjaut-kars:midi_in" in [x.name for x in c.get_ports("cjaut-kars:")]:
        break
    time.sleep(0.05)
c.connect("cjaut:midi", "cjaut-kars:midi_in")
c.connect("cjaut-kars:out_1", "cjaut:rec")

cmd("set 0 1")    # sustain: the note holds
cmd("set 2 100")  # full volume
time.sleep(0.2)
with lock:
    pending.append(bytes([0x90, 57, 100]))
time.sleep(0.3)
loud = rms(0.3)
drain()

cmd("at +0 set 2 10")
time.sleep(0.3)
quiet = rms(0.3)
check("at +0 set: quieter", quiet < loud * 0.5, f"loud {loud:.4f}, quiet {quiet:.4f}")

# Kars's held note decays by itself: levels are compared as ratios of measurements close in time
cmd("ramp 2 100 400000")
time.sleep(0.6)
again = rms(0.3)
cmd("at +0 set 2 10")
time.sleep(0.3)
quiet2 = rms(0.3)
ratio1, ratio2 = loud / quiet, again / quiet2
check("ramp: back to the full volume (100 to 10 as loud as before)", again > quiet * 2 and abs(ratio2 - ratio1) < ratio1 * 0.3,
      f"100/10 before {ratio1:.2f}, after the ramp {ratio2:.2f}")

cmd("release 2")
time.sleep(0.2)
kept = rms(0.3)
check("release: the value kept", abs(kept - quiet2) < quiet2 * 0.3, f"before {quiet2:.4f}, kept {kept:.4f}")
echoes = [l for l in drain(0.2) if l.startswith("#CTR> 2#")]
check("no #CTR> for automated values", echoes == [], echoes)

cmd("set 2 30")
time.sleep(0.3)
after = rms(0.3)
check("set after the release", after > kept * 1.5, f"kept {kept:.4f}, after {after:.4f}")

cmd("automation stats")
stats = [l for l in drain(0.5) if l.startswith("#AUT> stats")]
applied = int(stats[0].split("applied=")[1].split()[0]) if stats else -1
check("automation stats counts the records", applied >= 3, stats)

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
c.close()
print(f"FAIL ({len(failures)})" if failures else "PASS")
sys.exit(1 if failures else 0)
