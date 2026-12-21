#!/usr/bin/env python3
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: ISC

"""End-to-end test of the timed automation's interplay with values the host
keeps: where ramps start, what presets and states store, soft bypass, and
which plugin reports are echoes (zynthian's "base" and "effective" values).

With tpi-probe.lv2 (test/tpi-probe.lv2: tpi-probe and tpi-quiet):
- a first ramp of a property the plugin never reported starts from its
  lv2:default (tpi-quiet's "quiet"), and after a plain set from the value set;
- "save state" / "save preset" store an automated port's base (the value set
  before or during the automation), not the automated value.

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
    CTL, TPI_ASAP, TPI_FRAMES, TPI_RAMP, TPI_RELEASE, TPI_SET, Area, Checks, Jalv, Recorder)

# tpi-quiet: tpi-probe with the property "quiet" (lv2:default 50, never reported)
QUIET_PROBE = "urn:jalv-test:tpi-quiet"
QUIET = 1  # its control index
QUIET_DEFAULT = 50.0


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


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--jalv", default="jalv")
    parser.add_argument("--only", help="run one part: s1, s2")
    args = parser.parse_args()
    args.jalv = os.path.abspath(args.jalv) if os.sep in args.jalv else args.jalv

    checks = Checks()
    parts = {"s1": check_ramp_starts, "s2": check_saved_bases}
    for name, part in parts.items():
        if not args.only or args.only == name:
            part(args, checks)
    print("PASS" if checks.ok else "FAIL", file=sys.stderr)
    return 0 if checks.ok else 1


if __name__ == "__main__":
    sys.exit(main())
