#!/usr/bin/env python3
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: AGPL-3.0-or-later

"""End-to-end test of a CLAP plugin in clapjack (needs a JACK server, JACK-Client, numpy).

  python3 test/test_clap_e2e.py build/clapjack [PLUGIN.clap ...]

Each plugin (default: the system's Kars, OneTrick KEYS and OB-Xf where installed) runs in its own clapjack: the
prompt comes, its JACK ports are there (out_1, midi_in), a note sent to midi_in sounds on out_1 and stops after its
note-off, and `quit` ends it with status 0. With PipeWire's JACK: `pw-jack python3 test/...`."""
import jack, numpy as np, os, subprocess, sys, threading, time

jalv = sys.argv[1]
plugins = sys.argv[2:] or [p for p in ("/usr/lib/clap/Kars.clap", "/usr/lib/clap/OneTrick KEYS.clap", "/usr/lib/clap/OB-Xf.clap")
                           if os.path.exists(p)]
if not plugins:
    sys.exit("FAIL: no CLAP plugin (dpf-plugins-clap, ot-keys-clap or ob-xf-clap), or name one")

c = jack.Client("cjtest", no_start_server=True)
midi = c.midi_outports.register("midi")
rec = c.inports.register("rec")
lock = threading.Lock()
pending = []  # MIDI messages for the next cycle
buf = []


@c.set_process_callback
def process(n):
    midi.clear_buffer()
    with lock:
        for m in pending:
            midi.write_midi_event(0, m)
        pending.clear()
        buf.append(rec.get_array().copy())


c.activate()


def peak(seconds):
    with lock:
        buf.clear()
    time.sleep(seconds)
    with lock:
        a = np.concatenate(buf) if buf else np.zeros(1)
    return float(np.max(np.abs(a)))


def send(m):
    with lock:
        pending.append(bytes(m))


failures = []
for i, plugin in enumerate(plugins):
    name = f"cj{i}"
    p = subprocess.Popen([jalv, "-n", name, plugin], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                         stderr=subprocess.PIPE, text=True)
    prompt = False
    for line in p.stdout:
        if line.strip() == ">":
            prompt = True
            break
    if not prompt:
        failures.append(f"{plugin}: no prompt: {p.stderr.read()[-500:]}")
        continue
    ports = []
    for _ in range(20):  # the server may list them a moment after the prompt
        ports = [x.name for x in c.get_ports(name + ":")]
        if f"{name}:midi_in" in ports and f"{name}:out_1" in ports:
            break
        time.sleep(0.05)
    c.connect(f"cjtest:midi", f"{name}:midi_in")
    c.connect(f"{name}:out_1", "cjtest:rec")
    silent = peak(0.3)
    send([0x90, 60, 110])
    sounding = peak(0.5)
    send([0x80, 60, 0])
    time.sleep(1.5)  # release tails
    after = peak(0.3)
    p.stdin.write("quit\n")
    p.stdin.flush()
    try:
        rc = p.wait(timeout=5)
    except subprocess.TimeoutExpired:
        p.kill()
        rc = "hung"
    print(f"{plugin}: ports {ports}; silent {silent:.4f}, note {sounding:.4f}, after {after:.4f}, exit {rc}")
    if f"{name}:midi_in" not in ports or f"{name}:out_1" not in ports:
        failures.append(f"{plugin}: ports {ports}")
    if not (silent < 1e-3 and sounding > 1e-2 and after < sounding / 10):
        failures.append(f"{plugin}: silent {silent}, note {sounding}, after {after}")
    if rc != 0:
        failures.append(f"{plugin}: exit {rc}")

c.deactivate()
c.close()
print("\n".join(failures) if failures else "PASS")
sys.exit(1 if failures else 0)
