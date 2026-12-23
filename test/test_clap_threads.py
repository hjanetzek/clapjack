#!/usr/bin/env python3
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: AGPL-3.0-or-later

"""End-to-end test of CLAP's thread-pool (rust/src/pool.rs, patches/0005; CLAPJACK.md "Threads") with a plugin that
splits its voices into tasks: Firefly Synth (https://github.com/sjoerdvankreel/firefly-synth, AUR firefly-synth-git;
its .clap is a bundle folder, loaded by patches/0007). It also loads at all only with patches/0006 (it
has no audio inputs and read the dangling pointer Oscairn gave for them).

A 16-note chord, played again every 0.2 s (its patch decays to silence under held keys), measured over 3 s by the
`threads` command:
- without --threads the plugin is offered no pool: no request;
- with --threads 3 its tasks run on the helpers (some on them, none refused real-time scheduling, no process error),
  and a block takes clearly less than without (less than 0.7 of it; 3x measured in the test VM).

Needs a JACK server. The plugin: CLAPJACK_POOL_PLUGIN=PATH#ID (default: Firefly Synth in /usr/lib/clap or ~/.clap); skipped,
said so, without it.

  python3 test/test_clap_threads.py build/clapjack
"""

import jack, os, subprocess, sys, threading, time

# Its bundle folder (patches/0007), installed (AUR firefly-synth-git) or in ~/.clap
FIREFLY_ID = "#io.github.sjoerdvankreel.firefly_synth56AFFFF7565F48348C4359D5E6C856A4"
FIREFLY = next((p for p in ("/usr/lib/clap/firefly_synth_1.clap", os.path.expanduser("~/.clap/firefly_synth_1.clap"))
                if os.path.exists(p)), "/usr/lib/clap/firefly_synth_1.clap") + FIREFLY_ID
clapjack = sys.argv[1]
plugin = os.environ.get("CLAPJACK_POOL_PLUGIN", FIREFLY)
failures = 0


def check(what, ok, detail: object = ""):
    global failures
    print(f"{'ok  ' if ok else 'FAIL'} {what}" + ("" if ok else f": {detail}"))
    failures += not ok


if not os.path.exists(plugin.split("#")[0]):
    print(f"skip: no plugin that uses clap.thread-pool ({plugin.split('#')[0]}; CLAPJACK_POOL_PLUGIN)")
    print("PASS")
    sys.exit(0)

c = jack.Client("cjthreads-test", no_start_server=True)
midi = c.midi_outports.register("midi")
pending, lock = [], threading.Lock()


@c.set_process_callback
def process(n):
    midi.clear_buffer()
    with lock:
        for frame, data in enumerate(pending):
            midi.write_midi_event(min(frame, n - 1), bytes(data))
        pending.clear()


c.activate()


def threads_line(lines, count):
    """The `count`th #THR> line, as numbers"""
    for _ in range(100):
        got = [l for l in lines if l.startswith("#THR>")]
        if len(got) >= count:
            f = got[count - 1].split()[1:]
            return {f[i]: float(f[i + 1]) for i in range(0, len(f) - 1, 2)}
        time.sleep(0.05)
    return None


def run(threads):
    """Requests, tasks, tasks on helpers, refused, errors and the mean block time (us) over 3 s of chords"""
    name = f"cjthr{threads}"
    args = [clapjack, "-n", name] + (["--threads", str(threads)] if threads else []) + [plugin]
    p = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    lines = []  # read all along: Firefly's 4431 #CTR> lines are more than a pipe holds
    threading.Thread(target=lambda: [lines.append(l.rstrip("\n")) for l in p.stdout], daemon=True).start()
    # The port comes before the client is active (jackd refuses connections to it until then): until it connects
    for _ in range(1200):
        try:
            c.connect("cjthreads-test:midi", f"{name}:midi_in")
            break
        except jack.JackError:
            time.sleep(0.05)
    chord_on = [[0x90, 36 + 3 * k, 100] for k in range(16)]
    chord_off = [[0x80, 36 + 3 * k, 0] for k in range(16)]
    with lock:
        pending.extend(chord_on)
    time.sleep(1.0)
    p.stdin.write("threads\n")
    p.stdin.flush()
    a = threads_line(lines, 1)
    for _ in range(15):
        with lock:
            pending.extend(chord_off + chord_on)
        time.sleep(0.2)
    p.stdin.write("threads\n")
    p.stdin.flush()
    b = threads_line(lines, 2)
    p.stdin.write("quit\n")
    p.stdin.flush()
    try:
        p.wait(timeout=20)
    except subprocess.TimeoutExpired:
        p.kill()
    if not a or not b or b["blocks"] <= a["blocks"]:
        return None
    blocks = b["blocks"] - a["blocks"]
    mean = (b["block_us"] * b["blocks"] - a["block_us"] * a["blocks"]) / blocks
    return {k: b[k] - a[k] for k in ("requests", "tasks", "helped")} | {"serial": b["serial"], "errors": b["errors"], "block_us": mean}


serial = run(0)
pooled = run(3)
check("without --threads: measured, and no request (no pool offered)", serial is not None and serial["requests"] == 0, serial)
check("with --threads 3: tasks, some on the helpers, none refused, no process error",
      pooled is not None and pooled["tasks"] > 0 and pooled["helped"] > 0 and pooled["serial"] == 0 and pooled["errors"] == 0, pooled)
if serial and pooled:
    check(f"a block: {pooled['block_us']:.0f} us with 3 helpers, {serial['block_us']:.0f} us without (below 0.7 of it)",
          pooled["block_us"] < 0.7 * serial["block_us"], (pooled, serial))
c.deactivate()
c.close()
print("PASS" if not failures else f"FAIL ({failures})")
sys.exit(1 if failures else 0)
