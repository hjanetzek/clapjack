#!/usr/bin/env python3
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: AGPL-3.0-or-later

"""clapjack with free-audio's example plugins (https://github.com/free-audio/clap-plugins, built), on a JACK
server (JACK-Client, numpy).

  python3 test/test_clap_plugins.py build/clapjack PATH/TO/clap-plugins.clap

- DC Offset (com.github.free-audio.clap.dc-offset): its output is its input plus its `offset` parameter, so with
  nothing on its input the output is the parameter's value at each frame. A SET stamped for a JACK frame in the
  middle of a block (`at @FRAME set 0 0.5`) shows first at exactly that frame (the plugin smooths from there), and
  the value is reached; a ramp rises steadily to its target; `release` keeps the value.
- Latency (com.github.free-audio.clap.latency): it delays by 0.2 s and says so (CLAP's latency extension); its
  output port's capture latency in JACK is those frames, and DC Offset's is 0.
- With --automation-order and --jack-metadata: the order port's #AUT> line, and each port's order and pretty name
  (the plugin's port name and the channel) as JACK metadata.
- Gain (com.github.free-audio.clap.gain): its built-in presets (CLAP preset discovery) are listed by `presets` as
  clap-preset: URIs (Unity, Quiet, Boost 6.5), and `preset URI` of Quiet sets its gain to -12 dB (#CTR>).

With PipeWire's JACK: `pw-jack python3 test/...`."""
import ctypes, jack, numpy as np, os, queue, subprocess, sys, threading, time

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

    def __init__(self, name, plugin_id, options=()):
        self.name = name
        self.p = subprocess.Popen([jalv, "-n", name, *options, f"{bundle}#{plugin_id}"], stdin=subprocess.PIPE,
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
# DC Offset returns CLAP_PROCESS_SLEEP, and a host lets a sleeping plugin with silent inputs sleep (its output silence)
# until the next event: a constant far below the checks' resolution on its inputs keeps it awake (0.5 + 1e-20 is 0.5)
awake = c.outports.register("awake")
lock = threading.Lock()
blocks = []  # (frame time of the block's first frame, samples)


@c.set_process_callback
def process(n):
    awake.get_array().fill(1e-20)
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
c.connect("cjplug:awake", f"{dc.name}:in_1")
time.sleep(0.3)


def recorded():
    """The recording as one array, and the frame time of its first sample."""
    with lock:
        got = list(blocks)
    return got[0][0], np.concatenate([b for _, b in got])


# A SET for a frame half a block and a bit into a block 20 blocks ahead: far enough that the command arrives before
# it under load (a SET that arrives late is applied at the next block's start; 4 blocks were too few once, with a
# build running beside the VM)
at = c.frame_time + 20 * c.blocksize + c.blocksize // 2 + 7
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

# --- Latency: reported to JACK ---------------------------------------------------------------------------

class JackLatency:
    """A port's capture latency, through libjack itself (JACK-Client has no call for it)."""

    class Range(ctypes.Structure):
        _fields_ = [("min", ctypes.c_uint32), ("max", ctypes.c_uint32)]

    def __init__(self):
        self.lib = ctypes.CDLL("libjack.so.0")
        self.lib.jack_client_open.restype = ctypes.c_void_p
        self.lib.jack_client_open.argtypes = [ctypes.c_char_p, ctypes.c_int, ctypes.c_void_p]
        self.lib.jack_port_by_name.restype = ctypes.c_void_p
        self.lib.jack_port_by_name.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
        self.lib.jack_port_get_latency_range.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.POINTER(self.Range)]
        self.lib.jack_client_close.argtypes = [ctypes.c_void_p]
        self.client = self.lib.jack_client_open(b"cjlatency", 1, None)  # JackNoStartServer

    def capture(self, port):
        p = self.lib.jack_port_by_name(self.client, port.encode())
        if not p:
            return None
        r = self.Range()
        self.lib.jack_port_get_latency_range(p, 0, ctypes.byref(r))  # JackCaptureLatency
        return (r.min, r.max)

    def close(self):
        self.lib.jack_client_close(self.client)


probe = JackLatency()
for plugin_id, seconds in (("com.github.free-audio.clap.latency", 0.2), ("com.github.free-audio.clap.dc-offset", 0.0)):
    name = "cjlat" if seconds else "cjnolat"
    run = Clapjack(name, plugin_id)
    expected = int(seconds * jack.Client("cjrate", no_start_server=True).samplerate)
    got = None
    for _ in range(40):  # JACK asks the client for its latencies a moment after it activates
        got = probe.capture(f"{name}:out_1")
        if got == (expected, expected):
            break
        time.sleep(0.05)
    check(f"{plugin_id.rsplit('.', 1)[1]}: capture latency {expected} frames in JACK", got == (expected, expected), got)
    run.quit()
probe.close()

# --- The order port and JACK metadata -----------------------------------------------------------------------

meta = Clapjack("cjmeta", "com.github.free-audio.clap.dc-offset", ("--automation-order", "--jack-metadata"))
check("order port: #AUT> order line", "#AUT> order cjmeta:automation_in" in meta.start, meta.start)
watcher = jack.Client("cjwatch", no_start_server=True)
props = {}
for _ in range(20):
    props = {p.name: jack.get_properties(p.uuid) for p in watcher.get_ports("cjmeta:out_")}
    if props:
        break
    time.sleep(0.05)
out1 = props.get("cjmeta:out_1", {})
order_key, name_key = "http://jackaudio.org/metadata/order", "http://jackaudio.org/metadata/pretty-name"
check("jack metadata: out_1's order and pretty name",
      out1.get(order_key, (b"",))[0] == b"2" and out1.get(name_key, (b"",))[0] == b"main 1", out1)
watcher.close()
check("order port: quit, status 0", meta.quit() == 0, "")

# --- Gain: the plugin's own presets -------------------------------------------------------------------------

gain = Clapjack("cjgain", "com.github.free-audio.clap.gain")
gain.cmd("presets")
# Until its end line (#PRS> end N; clapjack lists in URI order)
got = gain.lines(lambda l: l.startswith("#PRS> end "), 10.0)
listed = [l for l in got if l.startswith("#PRS>") and not l.startswith("#PRS> end ")]
check("gain: the list ends with its count", got[-1:] == ["#PRS> end 3"], got[-2:])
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
