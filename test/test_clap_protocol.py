#!/usr/bin/env python3
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: AGPL-3.0-or-later

"""The zynthian line protocol with a CLAP plugin (needs a JACK server; DPF's Kars: Arch's dpf-plugins-clap).

  python3 test/test_clap_protocol.py build/clapjack [Kars.clap]

Kars has three parameters: 0 sustain (on/off), 1 release, 2 volume (0 to 100, 75). Checked, as jalv answers for LV2:
the initial #CTR> lines then the prompt; `set` and SYMBOL=VALUE without an echo; `save state` and `load state` with
their #STA> replies and a #CTR> line for each value the load changed; `save preset BANK,LABEL` answering #PRS> with a
file:// URI in PWD/Kars.presets.clap/, listed by `presets`, its preset.txt; `preset URI` and its #CTR> line; a
failing `load state` as #STA> error; `controls` ending with bypass=0; `quit` ending with 0.
With PipeWire's JACK: `pw-jack python3 test/...`."""
import os, queue, shutil, subprocess, sys, tempfile, threading, time

jalv = os.path.abspath(sys.argv[1])
plugin = sys.argv[2] if len(sys.argv) > 2 else "/usr/lib/clap/Kars.clap"
if not os.path.exists(plugin):
    sys.exit(f"FAIL: no {plugin} (dpf-plugins-clap)")

work = tempfile.mkdtemp(prefix="clapjack-protocol-")
env = dict(os.environ, PWD=work)
p = subprocess.Popen([jalv, "-n", "cjproto", plugin], cwd=work, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                     stderr=subprocess.DEVNULL, text=True, bufsize=1)


# stdout's lines, read by a thread of its own (select() on the pipe misses what the reader has buffered)
out = queue.Queue()


def reader():
    for line in p.stdout:
        out.put(line.rstrip("\n"))


threading.Thread(target=reader, daemon=True).start()


def lines_until(predicate, timeout=5.0):
    """Lines of stdout until one satisfies predicate (included), or the timeout."""
    got, end = [], time.time() + timeout
    while time.time() < end:
        try:
            got.append(out.get(timeout=max(0.0, end - time.time())))
        except queue.Empty:
            break
        if predicate(got[-1]):
            break
    return got


def quiet(seconds=0.4):
    """What stdout says within `seconds` (none expected)."""
    got, end = [], time.time() + seconds
    while time.time() < end:
        try:
            got.append(out.get(timeout=max(0.0, end - time.time())))
        except queue.Empty:
            break
    return got


def cmd(line):
    p.stdin.write(line + "\n")
    p.stdin.flush()


failures = []


def check(what, ok, detail):
    print(("ok   " if ok else "FAIL ") + what + ("" if ok else f": {detail}"))
    if not ok:
        failures.append(what)


start = lines_until(lambda l: l.strip() == ">")
check("initial values, then the prompt",
      [l for l in start if l.startswith("#") or l.strip() == ">"] ==
      ["#CTR> 0#0=0.000000", "#CTR> 1#1=0.010000", "#CTR> 2#2=75.000000", "> "], start)

cmd("set 2 50")
check("set: no echo", quiet() == [], "printed something")
cmd("2=40")
check("SYMBOL=VALUE: no echo", quiet() == [], "printed something")

state = os.path.join(work, "state")
cmd(f"save state {state}")
got = lines_until(lambda l: l.startswith("#STA>"))
check("save state: #STA> saved", got[-1:] == [f"#STA> saved {state}"], got)
check("save state: its files", sorted(os.listdir(state)) == ["plugin.id", "state.clap"], os.listdir(state) if os.path.isdir(state) else "none")
cmd("set 2 20")
cmd(f"load state {state}")
got = lines_until(lambda l: l.startswith("#STA>")) + quiet(0.6)
check("load state: #STA> loaded, then the restored value", got[:1] == [f"#STA> loaded {state}"] and "#CTR> 2#2=40.000000" in got, got)

cmd("set 2 30")
cmd("save preset Bank A,Quiet Pad")
got = lines_until(lambda l: l.startswith("#PRS>") or l.startswith("#STA>"))
uri = f"file://{os.path.realpath(work)}/Kars.presets.clap/Quiet_Pad/"
check("save preset: #PRS> URI (LABEL)", got[-1:] == [f"#PRS> {uri} (Quiet Pad)"], got)
info = open(os.path.join(work, "Kars.presets.clap", "Quiet_Pad", "preset.txt")).read().splitlines()
check("save preset: preset.txt", info == ["label=Quiet Pad", "bank=Bank A", "plugin=studio.kx.distrho.Kars"], info)
cmd("presets")
got = lines_until(lambda l: "Quiet Pad" in l)
check("presets lists it", f"#PRS> {uri} (Quiet Pad)" in got, got)

cmd("set 2 90")
quiet(0.2)
cmd(f"preset {uri}")
got = quiet(0.8)
check("preset URI: the preset's value", "#CTR> 2#2=30.000000" in got, got)

cmd(f"load state {work}/missing")
got = lines_until(lambda l: l.startswith("#STA>"))
check("load state of nothing: #STA> error load state", got[-1:] != [] and got[-1].startswith("#STA> error load state: "), got)

cmd("controls")
got = lines_until(lambda l: l.startswith("bypass="))
check("controls: every parameter, then bypass=0",
      got == ["#CTR> 0#0=0.000000", "#CTR> 1#1=0.010000", "#CTR> 2#2=30.000000", "bypass=0"], got)

cmd("quit")
try:
    rc = p.wait(timeout=5)
except subprocess.TimeoutExpired:
    p.kill()
    rc = "hung"
check("quit: status 0", rc == 0, rc)

shutil.rmtree(work, ignore_errors=True)
print(f"FAIL ({len(failures)})" if failures else "PASS")
sys.exit(1 if failures else 0)
