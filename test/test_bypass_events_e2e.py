#!/usr/bin/env python3
# Copyright 2026 zynthian contributors
# SPDX-License-Identifier: ISC

"""End-to-end test: what the plugin gets while it is soft-bypassed (needs a JACK server).

While bypassed the plugin doesn't run. Property sets and the state request after a
state restore must reach it when it runs again, not get lost:
- "set int 9" while bypassed, then "bypass 0": a saved state has int 9;
- "load state" (int 7) while bypassed, then "bypass 0": the property is reported
  (#CTR> ...#int=7, the plugin's answer to the patch:Get after the restore).

  python3 test/test_bypass_events_e2e.py build/jalv
"""

import os
import re
import subprocess
import sys
import tempfile
import threading
import time

URI = "http://lv2plug.in/plugins/eg-params"


def main():
    jalv = sys.argv[1] if len(sys.argv) > 1 else "jalv"
    tmp = tempfile.mkdtemp(prefix="jalv-bypass-events-")
    p = subprocess.Popen([jalv, "-n", "bypass-events", URI], stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    lines = []
    prompt = threading.Event()

    def reader():
        for line in p.stdout:
            lines.append(line.rstrip("\n"))
            if line.strip() == ">":
                prompt.set()

    threading.Thread(target=reader, daemon=True).start()
    if not prompt.wait(10):
        print("FAIL: no prompt")
        return 1

    def cmd(c, wait=0.4):
        p.stdin.write(c + "\n")
        p.stdin.flush()
        time.sleep(wait)

    def mark():
        return len(lines)

    s1 = os.path.join(tmp, "s1")
    s2 = os.path.join(tmp, "s2")
    cmd("set int 7")
    cmd(f"save state {s1}")

    # 1. A property set while bypassed reaches the plugin afterwards
    cmd("bypass 1")
    cmd("set int 9")
    cmd("bypass 0", 0.6)
    cmd(f"save state {s2}")
    with open(os.path.join(s2, "state.ttl")) as f:
        state2 = f.read()
    set_kept = re.search(r'eg-params#int>\s+"?9"?\b', state2) is not None

    # 2. The state request after a restore while bypassed is answered afterwards
    cmd("bypass 1")
    cmd(f"load state {s1}", 0.6)
    m = mark()
    cmd("bypass 0", 0.8)
    after = lines[m:]
    reported = any(re.match(r"#CTR> \d+#int=7\.0+$", line) for line in after)

    p.stdin.write("quit\n")
    p.stdin.flush()
    try:
        p.wait(5)
    except subprocess.TimeoutExpired:
        p.kill()

    ok = True
    for name, good, info in (
        ("property set while bypassed is applied after it", set_kept,
         re.findall(r"eg-params#int>\s+\S+", state2)),
        ("state request while bypassed is answered after it", reported,
         [line for line in after if "#int" in line]),
    ):
        print(f"{'ok  ' if good else 'FAIL'} {name}: {info}")
        ok &= good
    print("PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
