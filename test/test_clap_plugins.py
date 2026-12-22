#!/usr/bin/env python3
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: AGPL-3.0-or-later

"""clapjack with free-audio's example plugins (https://github.com/free-audio/clap-plugins, built), on a JACK
server (JACK-Client, numpy).

  python3 test/test_clap_plugins.py build/jalv PATH/TO/clap-plugins.clap

- DC Offset (com.github.free-audio.clap.dc-offset): its output is its input plus its `offset` parameter, so with
  nothing on its input the output is the parameter's value at each frame. A SET stamped for a JACK frame in the
  middle of a block (`at @FRAME set 0 0.5`) shows first at exactly that frame (the plugin smooths from there), and
  the value is reached; a ramp rises steadily to its target; `release` keeps the value.
- Gain (com.github.free-audio.clap.gain): its built-in presets (CLAP preset discovery) are listed by `presets` as
  clap-preset: URIs (Unity, Quiet, Boost 6.5), and `preset URI` of Quiet sets its gain to -12 dB (#CTR>).

With PipeWire's JACK: `pw-jack python3 test/...`."""
import jack, numpy as np, os, queue, subprocess, sys, threading, time

jalv = os.path.abspath(sys.argv[1])
bundle = sys.argv[2] if len(sys.argv) > 2 else ""
if not os.path.exists(bundle):
    sys.exit("FAIL: give the built clap-plugins.clap (free-audio/clap-plugins)")

failures = []


def check(what, ok, detail):
    print(("ok   " if ok else "FAIL ") + what + ("" if ok else f": {detail}"))
    if not ok:
        failures.append(what)


class Clapjack:
    """A clapjack running one plugin of the bundle, its stdout read by a thread of its own."""

    def __init__(self, name, plugin_id):
        self.name = name
        self.p = subprocess.Popen([jalv, "-n", name, f"{bundle}#{plugin_id}"], stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, bufsize=1)
        self.out = queue.Queue()
        threading.Thread(target=lambda: [self.out.put(l.rstrip("\n")) for l in self.p.stdout], daemon=True).start()
        self.start = self.lines(lambda l: l.strip() == ">", 5.0)

    def cmd(self, line):
        self.p.stdin.write(line + "\n")
        self.p.stdin.flush()

    def lines(self, until=None, timeout=1.0):
        got, end = [], time.time() + timeout
        while True:
            try:
                got.append(self.out.get(timeout=max(0.0, end - time.time())))
            except queue.Empty:
                return got
            if until and until(got[-1]):
                return got

    def quit(self):
        self.cmd("quit")
        try:
            return self.p.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.p.kill()
            return "hung"


# --- DC Offset: frame accuracy ------------------------------------------------------------------------------

c = jack.Client("cjplug", no_start_server=True)
rec = c.inports.register("rec")
lock = threading.Lock()
blocks = []  # (frame time of the block's first frame, samples)


@c.set_process_callback
def process(n):
    with lock:
        blocks.append((c.last_frame_time, rec.get_array().copy()))


c.activate()
dc = Clapjack("cjdc", "com.github.free-audio.clap.dc-offset")
check("dc-offset: the prompt", "> " in dc.start, dc.start)
for _ in range(20):
    if f"{dc.name}:out_1" in [x.name for x in c.get_ports(dc.name + ":")]:
        break
    time.sleep(0.05)
c.connect(f"{dc.name}:out_1", "cjplug:rec")
time.sleep(0.3)


def recorded():
    """The recording as one array, and the frame time of its first sample."""
    with lock:
        got = list(blocks)
    return got[0][0], np.concatenate([b for _, b in got])


# A SET for a frame half a block and a bit into a block a few blocks ahead
at = c.frame_time + 4 * c.blocksize + c.blocksize // 2 + 7
with lock:
    blocks.clear()
dc.cmd(f"at @{at} set 0 0.5")
time.sleep(0.5)
f0, a = recorded()
changed = np.flatnonzero(np.abs(a) > 1e-6)
first = f0 + int(changed[0]) if changed.size else None
check("dc-offset: a SET shows first at its frame", first == at, f"stamped {at}, first changed {first} ({(first or 0) - at:+d})")
check("dc-offset: the value is reached", changed.size and abs(float(a[-1]) - 0.5) < 1e-4, f"last {float(a[-1]):.6f}")

# A ramp from 0.5 to -0.5 over 0.2 s: falling steadily, then holding its target
with lock:
    blocks.clear()
dc.cmd("ramp 0 -0.5 200000")
time.sleep(0.5)
f0, a = recorded()
moving = a[np.flatnonzero(np.abs(a - 0.5) > 1e-4)[0]:] if (np.abs(a - 0.5) > 1e-4).any() else a
falls = np.all(np.diff(moving) <= 1e-6)
duration = np.flatnonzero(np.abs(moving + 0.5) < 1e-4)
took = int(duration[0]) / c.samplerate if duration.size else None
check("dc-offset: a ramp falls steadily to its target", falls and took is not None and 0.15 < took < 0.3,
      f"monotonic {falls}, reached after {took} s")

dc.cmd("release 0")
time.sleep(0.2)
with lock:
    blocks.clear()
time.sleep(0.2)
f0, a = recorded()
check("dc-offset: release keeps the value", np.all(np.abs(a + 0.5) < 1e-4), f"{float(a.min()):.4f}..{float(a.max()):.4f}")
echoes = [l for l in dc.lines(timeout=0.2) if l.startswith("#CTR>")]
check("dc-offset: no #CTR> for automated values", echoes == [], echoes)
check("dc-offset: quit, status 0", dc.quit() == 0, "")
c.deactivate()
c.close()

# --- Gain: the plugin's own presets -------------------------------------------------------------------------

gain = Clapjack("cjgain", "com.github.free-audio.clap.gain")
gain.cmd("presets")
listed = [l for l in gain.lines(lambda l: "Boost 6.5" in l, 10.0) if l.startswith("#PRS>")]
names = sorted(l.rsplit(" (", 1)[1].rstrip(")") for l in listed)
check("gain: presets lists its built-in ones", names == ["Boost 6.5", "Quiet", "Unity"], listed)
check("gain: as clap-preset: URIs", all(l.split()[1].startswith("clap-preset:") for l in listed), listed)
quiet = next((l.split()[1] for l in listed if l.endswith("(Quiet)")), None)
if quiet:
    gain.cmd(f"preset {quiet}")
    got = gain.lines(lambda l: l.startswith("#CTR> 0#"), 2.0)
    check("gain: preset Quiet sets -12 dB", "#CTR> 0#0=-12.000000" in got, got)
check("gain: quit, status 0", gain.quit() == 0, "")

print(f"FAIL ({len(failures)})" if failures else "PASS")
sys.exit(1 if failures else 0)
