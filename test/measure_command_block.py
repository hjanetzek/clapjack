#!/usr/bin/env python3
# Copyright 2026 zynthian contributors
# SPDX-License-Identifier: ISC

"""Measure how long commands block jalv's main thread (needs a JACK server).

jalv runs zynthian's commands in its main thread, which also drains the
plugin => UI ring (control outputs, the plugin's patch:Set messages) and runs
the GTK main loop. While a long command runs (a preset with a big preset
file, a state restore that loads models or samples) nothing else happens
there.

For each scenario this starts jalv with -p, runs the preparation commands,
then sends each measured command immediately followed by a probe
("set 999999 0", answered at once with an error line), and takes the time
from sending to the probe's answer as the time the main thread was busy.
It also reports what fills the plugin => UI ring meanwhile: the output
control ports (written at the update rate whether they change or not, 16
bytes each; readable properties only come when the plugin sends them), so how
long a blocked main thread may take before the ring ("Comm buffers")
overflows and values get lost.

  python3 test/measure_command_block.py --jalv /usr/lib/zynthian/bin/jalv [--json out.json]
  python3 test/measure_command_block.py --list          # the scenarios

Scenarios whose plugin or files aren't installed are skipped.
"""

import argparse
import glob
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

PROBE = "set 999999 0"
PROBE_ANSWER = "error: control index out of range"
CONTROL_MSG_BYTES = 16  # JalvMessageHeader + JalvControlChange

NAM_DIR = "/usr/share/zynthian/zynthian-data/files/Neural Models"


def nam_models(n):
    models = sorted(glob.glob(os.path.join(NAM_DIR, "**", "*.nam"), recursive=True),
                    key=os.path.getsize, reverse=True)
    return models[:n]


def first_presets(jalv_out, n=2):
    return [m.group(1) for m in (re.match(r"#PRS> (\S+) ", line) for line in jalv_out) if m][:n]


SCENARIOS = {
    # Many parameters (ring traffic only; no command)
    "surge-ring": {"uri": "https://surge-synthesizer.github.io/lv2/surge-xt"},
    "vaporizer2-ring": {"uri": "https://www.vast-dynamics.com/plugins/VASTvaporizer2"},
    # A preset of a plugin with all presets in one big file (first load: parsing it)
    "dexed-preset": {"uri": "https://github.com/dcoredump/dexed.lv2", "presets": True},
    "helm-preset": {"uri": "http://tytel.org/helm", "presets": True},
    # A state with a neural model (the plugin loads it in restore())
    "nam-state": {"uri": "http://github.com/mikeoliphant/neural-amp-modeler-lv2",
                  "models": [("model", 1)]},
    "ratatouille-state": {"uri": "urn:brummer:ratatouille",
                          "models": [("Neural_Model", 1), ("Neural_Model1", 1)]},
}


class Jalv:
    def __init__(self, jalv, uri, args):
        self.lines = []
        self.times = []
        self.lock = threading.Lock()
        self.start = time.monotonic()
        self.proc = subprocess.Popen([jalv, "-p", *args, "-n", "cmdblock", uri],
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     stderr=subprocess.STDOUT, text=True, bufsize=1)
        self.prompt = threading.Event()
        threading.Thread(target=self._read, daemon=True).start()
        if not self.prompt.wait(60):
            raise RuntimeError("no prompt:\n" + "\n".join(self.lines[-20:]))
        self.prompt_s = time.monotonic() - self.start

    def _read(self):
        for line in self.proc.stdout:
            now = time.monotonic()
            with self.lock:
                self.lines.append(line.rstrip("\n"))
                self.times.append(now)
            if line.strip() == ">":
                self.prompt.set()

    def mark(self):
        with self.lock:
            return len(self.lines)

    def send(self, text):
        self.proc.stdin.write(text + "\n")
        self.proc.stdin.flush()

    def wait_for(self, pattern, since, timeout):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            with self.lock:
                for i in range(since, len(self.lines)):
                    if pattern in self.lines[i]:
                        return self.times[i]
            time.sleep(0.002)
        return None

    def command(self, text, timeout=120.0):
        """Send text and the probe; seconds until the probe's answer"""
        m = self.mark()
        t0 = time.monotonic()
        self.send(text + "\n" + PROBE)
        t1 = self.wait_for(PROBE_ANSWER, m, timeout)
        return None if t1 is None else t1 - t0

    def output(self, since=0):
        with self.lock:
            return self.lines[since:]

    def info(self, key):
        for line in self.output():
            if line.startswith(key):
                return line[len(key):].strip()
        return None

    def quit(self):
        try:
            self.send("quit")
            self.proc.wait(5)
        except Exception:
            self.proc.kill()


def run_scenario(args, name, spec):
    result = {"scenario": name, "uri": spec["uri"]}
    tmp = tempfile.mkdtemp(prefix="jalv-cmdblock-")
    try:
        jalv = Jalv(args.jalv, spec["uri"], args.jalv_args)
        result["start_to_prompt_s"] = round(jalv.prompt_s, 3)
        # What fills the plugin => UI ring while the main thread is busy
        n_readable = output_control_ports(spec["uri"])
        rate = float((jalv.info("Update rate:") or "15").split()[0])
        ring = int((jalv.info("Comm buffers:") or "0").split()[0])
        fill = n_readable * rate * CONTROL_MSG_BYTES
        result.update({"output_control_ports": n_readable, "update_hz": rate, "ring_bytes": ring,
                       "ring_fill_bytes_per_s": fill,
                       "ring_full_after_s": round(ring / fill, 1) if fill else None})

        measured = []
        if spec.get("presets"):
            m = jalv.mark()
            jalv.send("presets")
            time.sleep(3)
            presets = first_presets(jalv.output(m))
            if not presets:
                result["skipped"] = "no presets"
                jalv.quit()
                return result
            # Fresh jalv: the first preset load parses the preset file
            jalv.quit()
            jalv = Jalv(args.jalv, spec["uri"], args.jalv_args)
            for i, preset in enumerate(presets):
                measured.append({"command": f"preset (#{i + 1})",
                                 "busy_s": jalv.command(f"preset {preset}")})
        if spec.get("models"):
            files = nam_models(sum(n for _, n in spec["models"]) or 1)
            if not files:
                result["skipped"] = "no models"
                jalv.quit()
                return result
            i = 0
            for sym, n in spec["models"]:
                for _ in range(n):
                    measured.append({"command": f"set {sym} <model {os.path.getsize(files[i]) // 1024} KiB>",
                                     "busy_s": jalv.command(f"set {sym} {files[i]}")})
                    i = min(i + 1, len(files) - 1)
            time.sleep(1.0)  # the plugin loads in its worker
            state = os.path.join(tmp, "state")
            measured.append({"command": "save state", "busy_s": jalv.command(f"save state {state}")})
            jalv.quit()
            jalv = Jalv(args.jalv, spec["uri"], args.jalv_args)
            for i in range(2):
                measured.append({"command": f"load state (#{i + 1})",
                                 "busy_s": jalv.command(f"load state {state}")})
        for entry in measured:
            if entry["busy_s"] is not None:
                entry["busy_s"] = round(entry["busy_s"], 3)
        result["commands"] = measured
        result["errors"] = [line for line in jalv.output() if line.startswith("error:")
                            and PROBE_ANSWER not in line][:5]
        jalv.quit()
    except Exception as e:
        result["error"] = str(e)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    return result


def output_control_ports(uri):
    try:
        import lilv
    except ImportError:
        return 0
    world = lilv.World()
    world.load_all()
    plugin = world.get_all_plugins().get_by_uri(world.new_uri(uri))
    if plugin is None:
        return 0
    out, ctl = world.new_uri(lilv.LILV_URI_OUTPUT_PORT), world.new_uri(lilv.LILV_URI_CONTROL_PORT)
    return sum(1 for i in range(plugin.get_num_ports())
               if plugin.get_port_by_index(i).is_a(out) and plugin.get_port_by_index(i).is_a(ctl))


def installed(uri):
    try:
        import lilv
    except ImportError:
        return True
    world = lilv.World()
    world.load_all()
    return world.get_all_plugins().get_by_uri(world.new_uri(uri)) is not None


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--jalv", default="jalv")
    parser.add_argument("--jalv-args", default="", help="extra jalv arguments (one string)")
    parser.add_argument("--only", help="comma-separated scenario names")
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--json", help="write the results to this file")
    args = parser.parse_args()
    args.jalv_args = args.jalv_args.split()
    if args.list:
        print("\n".join(SCENARIOS))
        return 0

    results = []
    for name, spec in SCENARIOS.items():
        if args.only and name not in args.only.split(","):
            continue
        if not installed(spec["uri"]):
            print(f"skip {name}: not installed")
            continue
        r = run_scenario(args, name, spec)
        results.append(r)
        print(f"== {name}: start {r.get('start_to_prompt_s')} s; {r.get('output_control_ports')} output"
              f" control ports at {r.get('update_hz')} Hz: ring {r.get('ring_bytes')} B full after"
              f" {r.get('ring_full_after_s')} s {r.get('skipped', '')}{r.get('error', '')}")
        for c in r.get("commands", []):
            print(f"   {c['command']:40s} main thread busy {c['busy_s']} s")
        for e in r.get("errors", []):
            print(f"   {e}")
    if args.json:
        with open(args.json, "w") as f:
            json.dump(results, f, indent=1)
    return 0


if __name__ == "__main__":
    sys.exit(main())
