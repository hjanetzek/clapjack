#!/usr/bin/env python3
# Copyright 2026 zynthian contributors
# SPDX-License-Identifier: ISC

"""End-to-end test of the soft bypass (needs a JACK server, JACK-Client, numpy).

  python3 test/test_bypass_e2e.py build/jalv

 eg-amp at -20 dB, a sine through it; RMS out/in inline, bypassed, inline again;
the crossfade block has no step (max sample difference between neighbours)."""
import jack, numpy as np, subprocess, sys, time, threading
jalv = sys.argv[1]
c = jack.Client("bptest")
src = c.outports.register("src"); rec = c.inports.register("rec")
phase = [0.0]; ratios = []; buf = []
lock = threading.Lock()
@c.set_process_callback
def process(n):
    t = (np.arange(n) + phase[0]) * 2 * np.pi * 440 / c.samplerate
    phase[0] += n
    x = (0.5 * np.sin(t)).astype(np.float32)
    src.get_array()[:] = x
    with lock:
        buf.append(rec.get_array().copy())
c.activate()
p = subprocess.Popen([jalv, "-n", "amp", "http://lv2plug.in/plugins/eg-amp"], stdin=subprocess.PIPE,
                     stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
for line in p.stdout:
    if line.strip() == ">": break
c.connect("bptest:src", "amp:in"); c.connect("amp:out", "bptest:rec")
def cmd(s): p.stdin.write(s + "\n"); p.stdin.flush()
def rms(seconds):
    with lock: buf.clear()
    time.sleep(seconds)
    with lock: a = np.concatenate(buf) if buf else np.zeros(1)
    return float(np.sqrt(np.mean(a[c.blocksize*4:] ** 2))) / (0.5 / np.sqrt(2)), a
cmd("set gain -20"); time.sleep(0.3)
r1, _ = rms(0.5)
with lock: buf.clear()
cmd("bypass 1"); time.sleep(0.5)
with lock: a = np.concatenate(buf)
r2, _ = rms(0.5)
cmd("controls"); time.sleep(0.2)
cmd("set bypass 0"); time.sleep(0.3)
r3, _ = rms(0.5)
step = float(np.max(np.abs(np.diff(a))))  # around the fade: a sine at 440 Hz moves at most ~0.029 per sample
print(f"inline {r1:.3f} bypassed {r2:.3f} inline {r3:.3f} max-step-during-switch {step:.4f}")
p.stdin.write("quit\n"); p.stdin.flush()
try:
    out = p.communicate(timeout=3)[0]
except subprocess.TimeoutExpired:
    p.terminate(); out = p.communicate()[0]
print([l for l in out.splitlines() if l.startswith("bypass=")])
ok = abs(r1 - 0.1) < 0.01 and abs(r2 - 1.0) < 0.01 and abs(r3 - 0.1) < 0.01 and step < 0.05
print("PASS" if ok else "FAIL")
sys.exit(0 if ok else 1)
