#!/usr/bin/env python3
# Copyright 2026 zynthian contributors
# SPDX-License-Identifier: ISC

"""End-to-end test: zynthian's protocol stays in the C locale when a plugin
switches the process to the user's locale (old JUCE versions do, see
locale-probe.lv2). Needs a JACK server and a locale with a decimal comma
(default de_DE.UTF-8: locale-gen it).

  LV2_PATH=build/test python3 test/test_locale_e2e.py build/jalv [LOCALE]
"""

import os
import re
import subprocess
import sys
import threading
import time

URI = "urn:jalv-test:locale-probe"


def main():
    jalv = sys.argv[1] if len(sys.argv) > 1 else "jalv"
    loc = sys.argv[2] if len(sys.argv) > 2 else "de_DE.UTF-8"
    env = dict(os.environ, LC_ALL=loc, LANG=loc)
    p = subprocess.Popen([jalv, "-p", "-n", "locale-probe", URI], stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, env=env)
    lines = []
    prompt = threading.Event()

    def reader():
        for line in p.stdout:
            lines.append(line.rstrip("\n"))
            if line.strip() == ">":
                prompt.set()

    threading.Thread(target=reader, daemon=True).start()
    if not prompt.wait(10):
        print("FAIL: no prompt:\n" + "\n".join(lines))
        return 1

    def cmd(c, wait=0.4):
        p.stdin.write(c + "\n")
        p.stdin.flush()
        time.sleep(wait)

    checks = []
    for command in ("set 0 0.5", "set value 0.25", "value=0.75"):
        expected = command.split()[-1].split("=")[-1]
        m = len(lines)
        cmd(command)
        cmd("controls")
        cmd("monitors")
        out = lines[m:]
        ctr = [line for line in out if line.startswith("#CTR> 0#value=")]
        mon = [line for line in out if line.startswith("#MON> 1#echo=")]
        good = (ctr and re.fullmatch(r"#CTR> 0#value=" + re.escape(expected) + r"0+", ctr[-1]) and
                mon and re.fullmatch(r"#MON> 1#echo=" + re.escape(expected) + r"0+", mon[-1]))
        checks.append((f"{command}: value and echo {expected} with a dot", bool(good), ctr[-1:] + mon[-1:]))

    p.stdin.write("quit\n")
    p.stdin.flush()
    try:
        p.wait(5)
    except subprocess.TimeoutExpired:
        p.kill()

    ok = True
    for name, good, info in checks:
        print(f"{'ok  ' if good else 'FAIL'} {name}: {info}")
        ok &= good
    print("PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
