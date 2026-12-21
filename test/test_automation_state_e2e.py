#!/usr/bin/env python3
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: ISC

"""End-to-end test of the timed automation's interplay with values the host
keeps: where ramps start, what presets and states store, soft bypass, and
which plugin reports are echoes (zynthian's "base" and "effective" values).

With tpi-probe.lv2 (test/tpi-probe.lv2: tpi-probe and tpi-quiet),
locale-probe.lv2 for -D and, for the patch:Put check, eg-params (the lv2
package's examples):
- a first ramp of a property the plugin never reported starts from its
  lv2:default (tpi-quiet's "quiet"), and after a plain set from the value set;
- "save state" / "save preset" store an automated port's base (the value set
  before or during the automation), not the automated value;
- "base" sets that base without touching the plugin's value (a plain set would
  reach the plugin for a block), a driven property's value stays, and a port
  the automation doesn't drive is set;
- a property SET and RELEASEd while bypassed reaches the plugin when the bypass
  ends, and the next ramp starts from it;
- a patch:Put of the plugin (eg-params' answer to the patch:Get after a state
  load) prints no #CTR> for the automated properties in it, and does for the
  others;
- with -D a state load sets the ports the state lacks to their defaults, but
  not the pprops:notAutomatic ones (locale-probe's "option").

Needs JACK-Client (python3 -m jack) and a JACK server; x86-64 (the area is
written from Python, as in test_automation_e2e.py).

  LV2_PATH=$PWD/build/test:/usr/lib/lv2 python3 test/test_automation_state_e2e.py --jalv build/jalv

Exit status 0 if all checks pass.
"""

import argparse
import os
import re
import sys
import tempfile
import time
from array import array

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from test_automation_e2e import (  # noqa: E402
    CTL, PARAM, TPI_ASAP, TPI_FRAMES, TPI_RAMP, TPI_RELEASE, TPI_SET, Area, Checks, Jalv, Recorder)

# tpi-quiet: tpi-probe with the property "quiet" (lv2:default 50, never reported)
QUIET_PROBE = "urn:jalv-test:tpi-quiet"
QUIET = 1  # its control index
QUIET_DEFAULT = 50.0
EG_PARAMS = "http://lv2plug.in/plugins/eg-params"
LOCALE_PROBE = "urn:jalv-test:locale-probe"


class StateRecorder(Recorder):
    """Recorder with tpi-quiet's quiet_out too: cycles are (f0, n, ctl, param, quiet)"""

    def __init__(self, name="tpi-state"):
        super().__init__(name)
        self.ports.append(self.client.inports.register("quiet_in"))

    def process(self, frames):
        recording = self.recording
        self.recording = False
        super().process(frames)
        self.recording = recording
        if recording:
            self.cycles.append((self.client.last_frame_time, frames) + tuple(
                array("f", bytes(p.get_buffer())) for p in (self.ports[0], self.ports[1], self.ports[3])))

    def connect(self, jalv, quiet=False):
        for src, dst in (("ctl_out", "ctl_in"), ("param_out", "param_in"),
                         ("runs_out", "runs_in"), ("quiet_out", "quiet_in"))[:4 if quiet else 3]:
            self.client.connect(f"{jalv.jack_name}:{src}", f"{self.client.name}:{dst}")

    def starts(self, which, start, end):
        """(f0, value at the block start) of output which (0 ctl, 1 param, 2 quiet)"""
        return [(c[0], c[2 + which][0]) for c in self.cycles if start <= c[0] < end]


def ramp_start_error(rec, which, start, v0, v1, n_dur):
    """The worst distance of the block starts of a ramp from the line v0 -> v1 (None: no block)"""
    worst = None
    bs = rec.client.blocksize
    for f0, v in rec.starts(which, start + bs + 1, start + int(n_dur)):
        expect = v0 + (v1 - v0) * (f0 - start) / n_dur
        worst = max(worst or 0.0, abs(v - expect))
    return worst


def state_port_value(path, symbol):
    """A port's value in a state or preset file written by lilv"""
    with open(path) as f:
        text = f.read()
    m = re.search(r'lv2:symbol "%s"\s*;\s*pset:value\s+([-0-9.eE]+)' % re.escape(symbol), text)
    if not m:
        m = re.search(r'pset:value\s+([-0-9.eE]+)\s*;\s*lv2:symbol "%s"' % re.escape(symbol), text)
    return float(m.group(1)) if m else None


def wait_for(pred, timeout=2.0):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if pred():
            return True
        time.sleep(0.02)
    return False


def check_ramp_starts(args, checks):
    """S1: a property's first ramp starts from its default, after a set from the value set"""
    rec = StateRecorder("tpi-s1")
    rate = rec.rate
    lead = int(0.1 * rate)
    dur = 300000
    n_dur = dur * rate / 1e6
    step = 100.0 * rec.client.blocksize / n_dur  # a block's step of a ramp over 100
    for with_area in (True, False):
        area = Area() if with_area else None
        jalv = Jalv(args.jalv, area, name="tpi-s1", uri=QUIET_PROBE)
        rec.client.activate()
        rec.connect(jalv, quiet=True)
        time.sleep(0.2)
        rec.cycles.clear()
        rec.recording = True
        what = "ring" if with_area else "command line"
        F = rec.frame_now() + lead
        if area:
            area.write(0, [(TPI_RAMP, TPI_FRAMES, QUIET, 150.0, 0, F, dur)])
        else:
            jalv.cmd(f"ramp {QUIET} 150 {dur} at @{F}")
        time.sleep((F - rec.frame_now()) / rate + dur / 1e6 + 0.1)
        worst = ramp_start_error(rec, 2, F, QUIET_DEFAULT, 150.0, n_dur)
        checks.check(f"first ramp of an unreported property starts from its lv2:default ({what})",
                     worst is not None and worst < step + 0.01, f"worst {worst} (a block's step {step:.3f})")

        # Released, a plain set (the probe doesn't report it): the next ramp starts from it
        jalv.cmd(f"release {QUIET}")
        time.sleep(0.1)
        jalv.cmd("set quiet 70")
        time.sleep(0.2)
        G = rec.frame_now() + lead
        if area:
            area.write(0, [(TPI_RAMP, TPI_FRAMES, QUIET, 170.0, 0, G, dur)])
        else:
            jalv.cmd(f"ramp {QUIET} 170 {dur} at @{G}")
        time.sleep((G - rec.frame_now()) / rate + dur / 1e6 + 0.1)
        worst = ramp_start_error(rec, 2, G, 70.0, 170.0, n_dur)
        checks.check(f"a ramp after a plain set of an unreported property starts from the value set ({what})",
                     worst is not None and worst < step + 0.01, f"worst {worst}")
        rec.recording = False
        rec.client.deactivate()
        jalv.stop()


def check_saved_bases(args, checks):
    """S2: presets and states store an automated port's base, not the automated value"""
    rec = StateRecorder("tpi-s2")
    work = tempfile.mkdtemp(prefix="jalv-s2-")
    area = Area()
    os.environ["PWD"] = work  # "save preset" writes into PWD (zynthian runs jalv there)
    cwd = os.getcwd()
    os.chdir(work)
    try:
        jalv = Jalv(args.jalv, area, name="tpi-s2")
    finally:
        os.chdir(cwd)
    rec.client.activate()
    rec.connect(jalv)
    rec.recording = True

    def saved(name):
        path = os.path.join(work, name)
        t = time.monotonic()
        jalv.cmd(f"save state {path}")
        jalv.wait_line("#STA>", since=t)
        return state_port_value(os.path.join(path, "state.ttl"), "ctl")

    def preset(label):
        t = time.monotonic()
        jalv.cmd(f"save preset {label}")
        line = jalv.wait_line("#PRS> file://", since=t)
        if not line:
            return None
        return state_port_value(line.split()[1][len("file://"):], "ctl")

    # Without automation: the value set
    jalv.cmd("set ctl 10")
    time.sleep(0.2)
    plain = (saved("plain"), preset("plain"))
    checks.check("saved without automation: the value set", plain == (10.0, 10.0), str(plain))

    # Ramping: the base, the value set before the automation began
    area.write(0, [(TPI_RAMP, TPI_ASAP, CTL, 500.0, 0, 0, 2000000)])
    time.sleep(0.5)
    now = rec.value_at(0, rec.frame_now() - rec.client.blocksize * 2)
    ramping = (saved("ramping"), preset("ramping"))
    checks.check("saved while a port ramps: the base, not the automated value", ramping == (10.0, 10.0),
                 f"{ramping} (the plugin's value {now})")

    # A plain set while automated is the new base (a preset loaded while modulated, too)
    jalv.cmd("set ctl 30")
    time.sleep(0.3)
    reset = (saved("reset"), preset("reset"))
    checks.check("saved after a set while automated: the value set", reset == (30.0, 30.0), str(reset))

    # Released: the value the port keeps
    area.write(0, [(TPI_SET, TPI_ASAP, CTL, 42.0, 0, 0, 0), (TPI_RELEASE, TPI_ASAP, CTL, 0.0, 0, 0, 0)])
    time.sleep(0.3)
    released = (saved("released"), preset("released"))
    checks.check("saved after a RELEASE: the value the port keeps", released == (42.0, 42.0), str(released))
    rec.recording = False
    rec.client.deactivate()
    jalv.stop()


def check_base_command(args, checks):
    """S2, the host's side: "base" sets an automated port's base without touching its value"""
    rec = StateRecorder("tpi-base")
    work = tempfile.mkdtemp(prefix="jalv-base-")
    area = Area()
    os.environ["PWD"] = work  # "save preset" writes into PWD (zynthian runs jalv there)
    cwd = os.getcwd()
    os.chdir(work)
    try:
        jalv = Jalv(args.jalv, area, name="tpi-base")
    finally:
        os.chdir(cwd)
    rec.client.activate()
    rec.connect(jalv)
    rec.recording = True

    def saved(name):
        path = os.path.join(work, name)
        t = time.monotonic()
        jalv.cmd(f"save state {path}")
        jalv.wait_line("#STA>", since=t)
        state = state_port_value(os.path.join(path, "state.ttl"), "ctl")
        t = time.monotonic()
        jalv.cmd(f"save preset {name}")
        line = jalv.wait_line("#PRS> file://", since=t)
        preset = state_port_value(line.split()[1][len("file://"):], "ctl") if line else None
        return state, preset

    def values(which, start):
        """The output's values (0 ctl, 1 param) in the blocks from frame start on"""
        return {v for f0, n, *bufs in rec.cycles if f0 >= start for v in bufs[which][:n]}

    def errors(t):
        return [line for line in jalv.output_since(t) if "error" in line]

    jalv.cmd("set ctl 10")
    time.sleep(0.2)

    # Held by the automation: the base changes, the plugin's value doesn't
    area.write(0, [(TPI_SET, TPI_ASAP, CTL, 200.0, 0, 0, 0)])
    time.sleep(0.2)
    start, t = rec.frame_now(), time.monotonic()
    jalv.cmd("base ctl 60")
    time.sleep(0.3)
    got = values(0, start)
    checks.check("base while held: the plugin's value stays", got == {200.0}, str(sorted(got)))
    checks.check("base while held: no error", not errors(t), str(errors(t)))
    base = saved("held")
    checks.check("base while held: state and preset store it", base == (60.0, 60.0), str(base))

    # By index, while a ramp runs; a later record keeps it
    area.write(0, [(TPI_RAMP, TPI_ASAP, CTL, 400.0, 0, 0, 1000000)])
    time.sleep(0.2)
    jalv.cmd(f"base {CTL} 70")
    time.sleep(0.2)
    start = rec.frame_now()
    area.write(0, [(TPI_RAMP, TPI_ASAP, CTL, 300.0, 0, 0, 300000)])
    time.sleep(0.5)
    ramped = rec.value_at(0, rec.frame_now() - rec.client.blocksize * 2)
    jumped = sorted(v for v in values(0, start) if v <= 100.0)
    base = saved("ramping")
    checks.check("base by index while ramping, a new ramp after it: the base kept",
                 base == (70.0, 70.0) and ramped == 300.0 and not jumped,
                 f"{base}, plugin {ramped}, values near the base {jumped[:5]}")

    # What "base" avoids: a plain set reaches the plugin for a block (not a check)
    start = rec.frame_now()
    jalv.cmd("set ctl 80")
    time.sleep(0.3)
    print(f"info: a plain set while held reached the plugin: {80.0 in values(0, start)}", file=sys.stderr)

    # A property the automation drives: nothing (presets store the plugin's state)
    area.write(0, [(TPI_SET, TPI_ASAP, PARAM, 0.25, 0, 0, 0)])
    time.sleep(0.2)
    start, t = rec.frame_now(), time.monotonic()
    jalv.cmd(f"base {PARAM} 0.75")
    time.sleep(0.3)
    got = values(1, start)
    checks.check("base of a driven property: the plugin's value stays, no error",
                 got == {0.25} and not errors(t), f"{sorted(got)} {errors(t)}")

    # Not driven (released): as set
    area.write(0, [(TPI_RELEASE, TPI_ASAP, CTL, 0.0, 0, 0, 0)])
    time.sleep(0.2)
    jalv.cmd("base ctl 15")
    time.sleep(0.3)
    now = rec.value_at(0, rec.frame_now() - rec.client.blocksize * 2)
    base = saved("released")
    checks.check("base of a port not driven: set", now == 15.0 and base == (15.0, 15.0),
                 f"plugin {now}, saved {base}")

    # Errors as for set
    t = time.monotonic()
    jalv.cmd("base nosuch 1")
    jalv.cmd("base ctl")
    time.sleep(0.3)
    checks.check("base of an unknown control, without a value: errors", len(errors(t)) == 2, str(errors(t)))
    rec.recording = False
    rec.client.deactivate()
    jalv.stop()


def check_bypass_release(args, checks):
    """Edge 1: a property SET and RELEASEd while bypassed reaches the plugin afterwards"""
    rec = StateRecorder("tpi-e1")
    rate = rec.rate
    lead = int(0.1 * rate)
    bs = rec.client.blocksize
    area = Area()
    jalv = Jalv(args.jalv, area, name="tpi-e1")
    rec.client.activate()
    rec.connect(jalv)
    rec.recording = True
    # zynthian's unbind: a SET of the base, then the RELEASE; both while bypassed, the
    # RELEASE in the SET's cycle, or in a later one
    for value, later in ((20.0, False), (25.0, True)):
        what = "a later cycle" if later else "the same cycle"
        F = rec.frame_now() + lead
        area.write(0, [(TPI_SET, TPI_FRAMES, PARAM, 11.0, 0, F, 0)])
        time.sleep((F - rec.frame_now()) / rate + 0.1)
        area.write(0, [(TPI_RELEASE, TPI_ASAP, PARAM, 0.0, 0, 0, 0)])
        time.sleep(0.1)
        jalv.cmd("bypass 1")
        time.sleep(0.2)
        G = rec.frame_now() + lead
        if later:
            area.write(0, [(TPI_SET, TPI_FRAMES, PARAM, value, 0, G, 0)])
            time.sleep((G - rec.frame_now()) / rate + 0.1)
            area.write(0, [(TPI_RELEASE, TPI_ASAP, PARAM, 0.0, 0, 0, 0)])
        else:
            area.write(0, [(TPI_SET, TPI_FRAMES, PARAM, value, 0, G, 0),
                           (TPI_RELEASE, TPI_FRAMES, PARAM, 0.0, 0, G + bs // 2, 0)])
        time.sleep((G - rec.frame_now()) / rate + 0.2)
        t_end = time.monotonic()
        jalv.cmd("bypass 0")
        time.sleep(0.3)
        got = rec.value_at(1, rec.frame_now() - bs)
        checks.check(f"a property SET and RELEASEd ({what}) while bypassed reaches the plugin when the "
                     "bypass ends", got == value, f"param {got}")
        echoes = [line for line in jalv.output_since(t_end) if line.startswith("#CTR> 1#param")]
        checks.check(f"its value sent again after the bypass has no #CTR> echo ({what})", not echoes,
                     str(echoes[:3]))

        # The next ramp starts from the plugin's value: no step at its start
        dur = 300000
        n_dur = dur * rate / 1e6
        K = rec.frame_now() + lead
        area.write(0, [(TPI_RAMP, TPI_FRAMES, PARAM, value + 100.0, 0, K, dur)])
        time.sleep((K - rec.frame_now()) / rate + dur / 1e6 + 0.1)
        area.write(0, [(TPI_RELEASE, TPI_ASAP, PARAM, 0.0, 0, 0, 0)])
        before = rec.value_at(1, K - 1)
        worst = ramp_start_error(rec, 1, K, before if before is not None else 0.0, value + 100.0, n_dur)
        step = 100.0 * bs / n_dur
        checks.check(f"the next ramp starts from the plugin's value ({what})",
                     before == value and worst is not None and worst < step + 0.01,
                     f"plugin {before} before it, worst {worst} off the line from there")
        time.sleep(0.1)
    rec.recording = False
    rec.client.deactivate()
    jalv.stop()


def check_put_echo(args, checks):
    """Edge 2: in a patch:Put of the plugin, automated properties are echoes, the others news"""
    import subprocess
    import threading

    work = tempfile.mkdtemp(prefix="jalv-e2-")
    proc = subprocess.Popen([args.jalv, "-n", "eg-e2", EG_PARAMS], stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, bufsize=1)
    lines = []
    lock = threading.Lock()

    def reader():
        for line in proc.stdout:
            with lock:
                lines.append((time.monotonic(), line.rstrip("\n")))

    threading.Thread(target=reader, daemon=True).start()

    def cmd(line):
        proc.stdin.write(line + "\n")
        proc.stdin.flush()

    def since(t):
        with lock:
            return [line for ts, line in lines if ts >= t]

    if not wait_for(lambda: any(line.strip() == ">" for line in since(0)), 10):
        checks.check("eg-params starts", False, "\n".join(since(0)[-5:]))
        proc.kill()
        return
    cmd("controls")
    wait_for(lambda: any(line.startswith("bypass=") for line in since(0)))
    index = {m.group(2): int(m.group(1)) for m in
             (re.match(r"#CTR> (\d+)#(\w+)=", line) for line in since(0)) if m}
    f, d = index.get("float"), index.get("double")
    if f is None or d is None:
        checks.check("eg-params has float and double", False, str(index))
        proc.kill()
        return
    # float automated (held), double set plainly
    cmd(f"at +1000 set {f} 0.5")
    cmd("set double 2.5")
    time.sleep(0.3)
    cmd(f"save state {work}")
    wait_for(lambda: any(line.startswith("#STA> saved") for line in since(0)))
    # The state load's patch:Get: eg-params answers with a patch:Put of all its properties
    t = time.monotonic()
    cmd(f"load state {work}")
    time.sleep(0.5)
    out = [line for line in since(t) if line.startswith("#CTR>")]
    automated = [line for line in out if line.startswith(f"#CTR> {f}#float")]
    others = [line for line in out if line.startswith(f"#CTR> {d}#double")]
    checks.check("patch:Put: no #CTR> echo of an automated property", not automated, str(automated))
    checks.check("patch:Put: the other properties are reported", others == [f"#CTR> {d}#double=2.500000"],
                 str(out))
    cmd("quit")
    try:
        proc.wait(5)
    except subprocess.TimeoutExpired:
        proc.kill()


class Console:
    """A console jalv without automation, its output lines kept"""

    def __init__(self, jalv, args, uri, name):
        import subprocess
        import threading

        self.proc = subprocess.Popen([jalv, *args, "-n", name, uri], stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                                     bufsize=1)
        self.lines = []
        self.lock = threading.Lock()
        threading.Thread(target=self.read, daemon=True).start()
        self.ready = wait_for(lambda: any(line.strip() == ">" for line in self.since(0)), 10)

    def read(self):
        for line in self.proc.stdout:
            with self.lock:
                self.lines.append((time.monotonic(), line.rstrip("\n")))

    def since(self, t):
        with self.lock:
            return [line for ts, line in self.lines if ts >= t]

    def cmd(self, line):
        self.proc.stdin.write(line + "\n")
        self.proc.stdin.flush()

    def wait(self, prefix, since):
        wait_for(lambda: any(line.startswith(prefix) for line in self.since(since)))

    def controls(self):
        """{symbol: value} of the "controls" command"""
        t = time.monotonic()
        self.cmd("controls")
        self.wait("bypass=", t)
        return {m.group(1): float(m.group(2)) for m in
                (re.match(r"#CTR> \d+#(\w+)=([-0-9.]+)$", line) for line in self.since(t)) if m}

    def stop(self):
        self.cmd("quit")
        try:
            self.proc.wait(5)
        except Exception:
            self.proc.kill()


def check_unset_default(args, checks):
    """S3: -D defaults what a state lacks, not the notAutomatic ports"""
    work = tempfile.mkdtemp(prefix="jalv-s3-")
    jalv = Console(args.jalv, ["-D"], LOCALE_PROBE, "locale-s3")
    if not jalv.ready:
        checks.check("locale-probe starts", False, "\n".join(jalv.since(0)[-5:]))
        jalv.proc.kill()
        return
    jalv.cmd("set option 0.7")
    jalv.cmd("set value 0.3")
    time.sleep(0.2)
    t = time.monotonic()
    jalv.cmd(f"save state {work}/saved")
    jalv.wait("#STA>", t)
    jalv.cmd("set value 0.9")
    time.sleep(0.2)
    t = time.monotonic()
    jalv.cmd(f"load state {work}/saved")
    jalv.wait("#STA>", t)
    time.sleep(0.2)
    got = jalv.controls()
    checks.check("-D: a state load keeps a notAutomatic port (the state leaves it out)",
                 got.get("option") == 0.7 and got.get("value") == 0.3, str(got))

    # A state without the port "value": -D sets it to its default, still not "option"
    os.makedirs(f"{work}/bare")
    with open(f"{work}/bare/state.ttl", "w") as f:
        f.write("@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n"
                "@prefix pset: <http://lv2plug.in/ns/ext/presets#> .\n"
                f"<> a pset:Preset ; lv2:appliesTo <{LOCALE_PROBE}> .\n")
    t = time.monotonic()
    jalv.cmd(f"load state {work}/bare")
    jalv.wait("#STA>", t)
    time.sleep(0.2)
    got = jalv.controls()
    checks.check("-D: a state load sets a port the state lacks to its default",
                 got.get("option") == 0.7 and got.get("value") == 0.0, str(got))
    jalv.stop()


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--jalv", default="jalv")
    parser.add_argument("--only", help="run one part: s1, s2, base, bypass, put, s3")
    args = parser.parse_args()
    args.jalv = os.path.abspath(args.jalv) if os.sep in args.jalv else args.jalv

    checks = Checks()
    parts = {"s1": check_ramp_starts, "s2": check_saved_bases, "base": check_base_command,
             "bypass": check_bypass_release,
             "put": check_put_echo, "s3": check_unset_default}
    for name, part in parts.items():
        if not args.only or args.only == name:
            part(args, checks)
    print("PASS" if checks.ok else "FAIL", file=sys.stderr)
    return 0 if checks.ok else 1


if __name__ == "__main__":
    sys.exit(main())
