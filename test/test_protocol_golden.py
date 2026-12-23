#!/usr/bin/env python3
# Copyright 2026 zynthian contributors
# SPDX-License-Identifier: ISC

"""Golden-output test of zynthian's line protocol (src/zynthian.c).

Runs the console jalv with a few plugins of different kinds, sends each a
fixed list of commands and compares what it prints (stdout, and the error
lines of stderr) with test/golden/NAME.txt. Control indices, their order,
the #CTR>/#MON>/#PRS> formats and the values after presets are what
zynthian's zynthian_engine_jalv relies on.

  python3 test/test_protocol_golden.py --jalv build/jalv            # check
  python3 test/test_protocol_golden.py --jalv build/jalv --update   # rewrite
  python3 test/test_protocol_golden.py --jalv build/jalv.gtk3 --gtk  # the same with jalv.gtk3 -H

Plugins that aren't installed are skipped (eg-*: the lv2 package's examples;
MiMi-d: mimid-lv2). Needs a JACK server.

clapjack's CLAP plugins (clap-*, PATH#ID) go through the same commands: Arch's
ob-xf-clap, ot-keys-clap, ot-chonk-clap, spectmorph-clap and surge-xt-clap, and
Oscairn's Basic Synth and Delay from $OSCAIRN_PLUGINS (a build's plugins/).
"""

import argparse
import os
import shutil
import subprocess
import sys
import threading
import time

MIMID_PRESET = "file:///usr/lib/lv2/MiMi-d.presets.lv2/Bowed_Strings_S.ttl"

# eg-params-grow: a path longer than a pointer (a file that exists), the state directory
GROW_PATH = "/usr/lib/lv2/eg-params.lv2/params.so"
GROW_STATE = "/tmp/jalv-golden-grow-state"

# State commands: a state directory, one that can't be written (/proc) or read
STATE_DIR = "/tmp/jalv-golden-state"
BAD_DIR = "/proc/jalv-golden-nosuch"

CASES = [
    # Ports only
    ("eg-amp", "http://lv2plug.in/plugins/eg-amp", ["-p"],
     ["controls", "monitors", "set 0 3", "gain=-6", "set gain 1.5", "controls",
      "set 9 1", "set nosuch 1", "bogus",
      # base: a port the automation doesn't drive is set
      "base gain 2", "base 0 2.5", "controls", "base 9 1", "base nosuch 1", "base gain"]),
    # Properties of all types (int, long, float, double, bool, string, path)
    ("eg-params", "http://lv2plug.in/plugins/eg-params", [],
     ["controls", "monitors", "set 0 1", "set int 9", "float=0.25", "set double 2.5",
      "set path /tmp/golden.wav", "set string hello", "controls",
      # base: properties not driven are set (strings too)
      "base int 7", "base string base", "controls"]),
    # Property values growing from inline (at most a pointer's size) to
    # allocated ones, also through a state load: jalv crashed (any_value_set())
    ("eg-params-grow", "http://lv2plug.in/plugins/eg-params", [],
     ["set path _", f"set path {GROW_PATH}", "set string hello",
      "set string a string longer than a pointer", "set path 1234567", "controls",
      f"set path {GROW_PATH}", f"save state {GROW_STATE}", "set path _",
      f"load state {GROW_STATE}", "sleep", "controls"]),
    # Event ports and no controls
    ("eg-fifths", "http://lv2plug.in/plugins/eg-fifths", [], ["controls", "monitors"]),
    # Audio/MIDI ports before the control ports, presets, -D
    ("mimid", "https://butoba.net/homepage/mimid.html", ["-D"],
     ["set 30 0.77", f"preset {MIMID_PRESET}", "sleep", "controls"]),
    ("mimid-presetn", "https://butoba.net/homepage/mimid.html", [],
     ["set 30 0.77", f"presetn {MIMID_PRESET}", "sleep", "controls"]),
    # State commands' replies (#STA> saved/loaded, #STA> error CMD: REASON) with stderr on
    # stdout's pipe, as zynthian reads them; commands in one line of this list ("\n") are sent
    # at once: the error of the unrelated "bogus" comes before save state's #STA> (stdout is
    # flushed after the batch), and must not be taken for its reply
    ("eg-amp-state", "http://lv2plug.in/plugins/eg-amp", [],
     [f"save state {STATE_DIR}", f"load state {STATE_DIR}", f"save state {BAD_DIR}",
      f"load state {BAD_DIR}", "save preset golden",
      f"save state {STATE_DIR}\nbogus", f"load state {BAD_DIR}\nset nosuch 1"],
     {"merge": True, "env": {"PWD": BAD_DIR}}),
]

# CLAP plugins (clapjack): the commands an LV2 plugin gets above, on parameters, presets and states
CLAP = "/usr/lib/clap"
OSCAIRN = "$OSCAIRN_PLUGINS"


def clap_case(name, plugin, commands, *opts, presets=True):
    state = f"/tmp/jalv-golden-{name}-state"
    return (name, plugin, [], ["controls", "monitors", *(["presets"] if presets else []), *commands, "set nosuch 1", "bogus",
                               f"save state {state}", f"load state {state}", "sleep", "bypass 1", "bypass 0",
                               f"load state {BAD_DIR}"], *opts)


CASES += [
    clap_case("clap-oscairn-basic-synth", f"{OSCAIRN}/oscairn-basic-synth.clap#org.oscairn.basic-synth",
              ["set 0 0.25", "1=0.5", "controls", "preset clap-preset:1:#bright", "sleep", "controls"]),
    clap_case("clap-oscairn-delay", f"{OSCAIRN}/oscairn-delay.clap#org.oscairn.delay", ["set 0 0.25", "controls"]),
    # Factory presets in paths with spaces: %20 in the URI (zynthian reads it up to the first space)
    clap_case("clap-ob-xf", f"{CLAP}/OB-Xf.clap#org.surge-synth-team.OB-Xf",
              ["set 0 0.25", "preset clap-preset:0:/usr/share/Surge%20Synth%20Team/OB-Xf/Patches/Atmospheres/"
               "Aboard%20The%20Arp%20Train.fxp#", "sleep", "sleep", "controls"]),
    clap_case("clap-ot-keys", f"{CLAP}/OneTrick KEYS.clap#com.punklabs.onetrick.keys", ["set 0 0.25", "controls"]),
    clap_case("clap-ot-chonk", f"{CLAP}/OneTrick CHONK.clap#com.punklabs.onetrick.chonk", ["set 0 0.25", "controls"]),
    # Its get_factory gives its plugin factory for every id: no preset discovery (patches/0003), no crash
    clap_case("clap-spectmorph", f"{CLAP}/SpectMorph.clap#org.spectmorph.clap.SpectMorph", ["set 0 0.25", "controls"]),
    clap_case("clap-surge-xt", f"{CLAP}/Surge XT.clap#org.surge-synth-team.surge-xt",
              # (a load of Surge's took longer than two settles once, under the other tests' load). No presets list:
              # Surge's own discovery leaves out 7 of its 637 factory presets, and once a different 7
              ["set 0 0.25", "preset clap-preset:0:/usr/share/surge-xt/patches_factory/Basses/Bass%201.fxp#", "sleep",
               "sleep", "controls"], presets=False),
]

# The end lines of a CLAP plugin's answers (CLAPJACK.md)
END_LINES = {"presets": "#PRS> end ", "params": "#PAR> end "}

# stderr lines that belong to the output (errors), the rest is jalv's log
ERROR_PREFIXES = ("error:",)
# with stderr merged: the protocol's lines and the prompt (the rest is the log)
PROTOCOL_PREFIXES = ("#", "> ", "bypass=")


def plugin_installed(uri):
    if "#" in uri:  # a CLAP plugin: its file
        path = os.path.expandvars(uri.split("#")[0])
        return "$" not in path and os.path.exists(path)
    try:
        import lilv
    except ImportError:
        return True  # can't tell: try
    world = lilv.World()
    world.load_all()
    return world.get_all_plugins().get_by_uri(world.new_uri(uri)) is not None


def run_case(jalv, uri, args, commands, settle, opts):
    # opts: "merge": stderr into stdout's pipe (zynthian's view), "env": more environment
    merge = opts.get("merge", False)
    proc = subprocess.Popen([jalv, *args, "-n", "golden", os.path.expandvars(uri)], stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT if merge else subprocess.PIPE, text=True,
                            bufsize=1, env={**os.environ, **opts.get("env", {})})
    lines = []
    lock = threading.Lock()

    def reader(stream, is_err):
        for line in stream:
            line = line.rstrip("\n")
            if is_err and not line.startswith(ERROR_PREFIXES + PROTOCOL_PREFIXES):
                continue
            with lock:
                lines.append(line)

    threads = [threading.Thread(target=reader, args=(proc.stdout, merge), daemon=True)]
    if not merge:
        threads.append(threading.Thread(target=reader, args=(proc.stderr, True), daemon=True))
    for t in threads:
        t.start()

    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        with lock:
            if any(line.strip() == ">" for line in lines):
                break
        time.sleep(0.02)
    else:
        proc.kill()
        return None

    out = []
    with lock:
        out += lines
        lines.clear()
    for command in commands:
        if command == "sleep":
            time.sleep(settle)
            continue
        out.append(f"=== {command.replace(chr(10), ' | ')}")
        try:
            proc.stdin.write(command + "\n")
            proc.stdin.flush()
        except BrokenPipeError:
            break  # jalv ended (crashed): its exit status ends the output
        # A CLAP plugin's lists end with a count line: the whole answer, however long it takes (Surge XT's 600-odd
        # presets came past the settle time)
        end = END_LINES.get(command) if "#" in uri else None
        deadline = time.monotonic() + 15
        while end and time.monotonic() < deadline:
            with lock:
                if any(line.startswith(end) for line in lines):
                    break
            time.sleep(0.02)
        time.sleep(settle)
        with lock:
            out += lines
            lines.clear()

    try:
        proc.stdin.write("quit\n")
        proc.stdin.flush()
        proc.stdin.close()
    except BrokenPipeError:
        pass
    try:
        proc.wait(5)
    except subprocess.TimeoutExpired:
        proc.kill()
        out.append("=== (killed)")
    out.append(f"=== exit {proc.returncode}")
    return "\n".join(out) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--jalv", default="jalv")
    parser.add_argument("--golden", default=os.path.join(os.path.dirname(__file__), "golden"))
    parser.add_argument("--update", action="store_true", help="write the golden files")
    parser.add_argument("--settle", type=float, default=0.4, help="seconds per command")
    parser.add_argument("--out", help="also write the outputs into this directory")
    parser.add_argument("--gtk", action="store_true",
                        help="JALV is jalv.gtk3: run it with -H -m (needs a display), without its #GUI> lines")
    args = parser.parse_args()

    failed = 0
    shutil.rmtree(GROW_STATE, ignore_errors=True)
    shutil.rmtree(STATE_DIR, ignore_errors=True)
    for case in CASES:  # the CLAP cases' state directories (clap_case)
        shutil.rmtree(f"/tmp/jalv-golden-{case[0]}-state", ignore_errors=True)
    for name, uri, jalv_args, commands, *opts in CASES:
        if not plugin_installed(uri):
            print(f"skip {name}: {uri} not installed")
            continue
        output = run_case(args.jalv, uri, (["-H", "-m"] if args.gtk else []) + jalv_args,
                          commands, args.settle, opts[0] if opts else {})
        if output is not None and args.gtk:
            output = "".join(line for line in output.splitlines(True)
                             if not line.startswith("#GUI>"))
        if output is None:
            print(f"FAIL {name}: no prompt")
            failed += 1
            continue
        if args.out:
            os.makedirs(args.out, exist_ok=True)
            with open(os.path.join(args.out, name + ".txt"), "w") as f:
                f.write(output)
        path = os.path.join(args.golden, name + ".txt")
        if args.update:
            os.makedirs(args.golden, exist_ok=True)
            with open(path, "w") as f:
                f.write(output)
            print(f"wrote {path}")
            continue
        try:
            with open(path) as f:
                golden = f.read()
        except FileNotFoundError:
            print(f"FAIL {name}: no golden file {path}")
            failed += 1
            continue
        if output == golden:
            print(f"ok   {name}")
        else:
            failed += 1
            print(f"FAIL {name}:")
            import difflib
            sys.stdout.writelines(difflib.unified_diff(
                golden.splitlines(True), output.splitlines(True), "golden", "output"))
    shutil.rmtree(GROW_STATE, ignore_errors=True)
    shutil.rmtree(STATE_DIR, ignore_errors=True)
    for case in CASES:  # the CLAP cases' state directories (clap_case)
        shutil.rmtree(f"/tmp/jalv-golden-{case[0]}-state", ignore_errors=True)
    print("PASS" if not failed else f"FAIL ({failed})")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
