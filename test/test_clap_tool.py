#!/usr/bin/env python3
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: AGPL-3.0-or-later

"""Test of clapjack's plugin list and parameter description (rust/src/tool.rs, CLAPJACK.md "For a host"), what
zynthian's CLAP engine builds its caches from:

- `clapjack --scan DIR`: a bundle folder (NAME.clap/Contents/<arch>-linux/NAME.clap, as Firefly Synth ships) is
  listed and described by the folder's path;
- `clapjack --scan DIR`: a JSON line per plugin with its id, name, vendor, features, zynthian's type and category,
  path, mtime and size; a library that isn't one, and one that crashes in its entry (built here with cc), each an
  error line, the others still listed (each library is inspected by a child process).
- `clapjack --describe PATH#ID`: a line about the plugin, then one per parameter; a plugin that prints to stdout
  (OB-Xf logs its start) doesn't spoil it; a missing plugin is an error line and exit status 1.
- the `params` command of a running clapjack: `#PAR>` lines with the same JSON as --describe's, then `#PAR> end N`;
  `presets` ends with `#PRS> end N` (Kars has none: `#PRS> end 0`);
- the plugin line's note dialects (Kars takes MIDI; Surge XT prefers CLAP notes, so clapjack reads MPE for it) and its
  editor (Kars none; Surge XT's embeds in X11 only, asked whatever the display: the test runs without one too);
- Surge XT renames 9 parameters after loading a factory preset: `#PAR> changed info`, those 9 lines, `#PAR> end 9`.

Also `-V` and `-h`: clapjack's texts, status 0. Needs a JACK server (for `params`), cc, and Arch's dpf-plugins-clap (Kars), ob-xf-clap and surge-xt-clap.

  python3 test/test_clap_tool.py build/clapjack [CLAP_DIR]
"""

import json, os, shutil, subprocess, sys, tempfile, time

clapjack = os.path.abspath(sys.argv[1])
clap_dir = sys.argv[2] if len(sys.argv) > 2 else "/usr/lib/clap"
KARS = f"{clap_dir}/Kars.clap#studio.kx.distrho.Kars"
OBXF = f"{clap_dir}/OB-Xf.clap#org.surge-synth-team.OB-Xf"
SURGE = f"{clap_dir}/Surge XT.clap#org.surge-synth-team.surge-xt"
SURGE_PRESET = "clap-preset:0:/usr/share/surge-xt/patches_factory/Basses/Bass%201.fxp#"
failures = 0


def check(what, ok, detail: object = ""):
    global failures
    print(f"{'ok  ' if ok else 'FAIL'} {what}" + ("" if ok else f": {detail}"))
    failures += not ok


def lines(output):
    """Each line as JSON, or the line itself where it isn't JSON."""
    rows = []
    for line in output.splitlines():
        try:
            rows.append(json.loads(line))
        except ValueError:
            rows.append(line)
    return rows


CRASH_C = r"""
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
typedef struct { uint32_t major, minor, revision; } version;
static bool init(const char *path) { (void)path; raise(SIGSEGV); return true; }
static void deinit(void) {}
static const void *get_factory(const char *id) { (void)id; return 0; }
__attribute__((visibility("default"))) const struct {
    version v; bool (*init)(const char *); void (*deinit)(void); const void *(*get_factory)(const char *);
} clap_entry = { {1, 2, 0}, init, deinit, get_factory };
"""

# --- -V, -h: clapjack's, status 0 ------------------------------------------------------------------------------
v = subprocess.run([clapjack, "-V"], capture_output=True, text=True, timeout=30)
check("-V: clapjack's version, status 0", v.returncode == 0 and v.stdout.startswith("clapjack "), (v.returncode, v.stdout[:80]))
h = subprocess.run([clapjack, "-h"], capture_output=True, text=True, timeout=30)
check("-h: lists --scan and --describe, status 0", h.returncode == 0 and "--scan" in h.stdout and "--describe" in h.stdout,
      (h.returncode, h.stdout[:200]))

work = tempfile.mkdtemp(prefix="clapjack-tool-")
try:
    # --- the scan --------------------------------------------------------------------------------------------
    root = os.path.join(work, "clap")
    os.makedirs(root)
    shutil.copy(f"{clap_dir}/Kars.clap", root)
    with open(os.path.join(root, "not-a-plugin.clap"), "w") as f:
        f.write("text\n")
    with open(os.path.join(work, "crash.c"), "w") as f:
        f.write(CRASH_C)
    built = subprocess.run(["cc", "-shared", "-fPIC", "-o", os.path.join(root, "crash.clap"), os.path.join(work, "crash.c")],
                           capture_output=True, text=True)
    check("a crashing test library is built", built.returncode == 0, built.stderr)

    scan = subprocess.run([clapjack, "--scan", root], capture_output=True, text=True, timeout=120)
    rows = lines(scan.stdout)
    check("scan: exit 0, every line JSON", scan.returncode == 0 and all(isinstance(r, dict) for r in rows), scan.stdout[-500:])
    plugins = [r for r in rows if isinstance(r, dict) and "id" in r]
    errors = {os.path.basename(r.get("path", "")): r["error"] for r in rows if isinstance(r, dict) and "error" in r}
    kars = next((p for p in plugins if p["id"] == "studio.kx.distrho.Kars"), None)
    keys = {"id", "name", "vendor", "version", "description", "features", "type", "category", "path", "mtime", "size", "presets"}
    check("scan: Kars with every field", kars is not None and keys <= set(kars), kars)
    if kars:
        st = os.stat(kars["path"])
        check("scan: Kars is a MIDI Synth, its file's mtime and size",
              kars["type"] == "MIDI Synth" and kars["mtime"] == int(st.st_mtime) and kars["size"] == st.st_size, kars)
    check("scan: the crashing library is an error line", "crash.clap" in errors, errors)
    check("scan: the text file is an error line", "not-a-plugin.clap" in errors, errors)
    check("scan: only Kars listed", [p["id"] for p in plugins] == ["studio.kx.distrho.Kars"], [p["id"] for p in plugins])

    # A bundle folder, as Firefly Synth ships its CLAP on Linux (patches/0007): its binary in Contents/<arch>-linux/
    bundles = os.path.join(work, "bundles")
    inside = os.path.join(bundles, "KarsBundle.clap", "Contents", f"{os.uname().machine}-linux")
    os.makedirs(inside)
    shutil.copy(f"{clap_dir}/Kars.clap", os.path.join(inside, "KarsBundle.clap"))
    scan = subprocess.run([clapjack, "--scan", bundles], capture_output=True, text=True, timeout=120)
    rows = [r for r in lines(scan.stdout) if isinstance(r, dict)]
    check("scan: a bundle folder's plugin, with the folder as its path",
          [(r.get("id"), os.path.basename(r.get("path", ""))) for r in rows] == [("studio.kx.distrho.Kars", "KarsBundle.clap")], rows)
    d = subprocess.run([clapjack, "--describe", os.path.join(bundles, "KarsBundle.clap") + "#studio.kx.distrho.Kars"],
                       capture_output=True, text=True, timeout=60)
    check("describe: a plugin by its bundle folder", d.returncode == 0 and '"plugin":"studio.kx.distrho.Kars"' in d.stdout, d.stdout[:200])

    # --- describe --------------------------------------------------------------------------------------------
    d = subprocess.run([clapjack, "--describe", KARS], capture_output=True, text=True, timeout=60)
    rows = lines(d.stdout)
    head = rows[0] if rows else {}
    check("describe Kars: the plugin line, then its parameters",
          d.returncode == 0 and isinstance(head, dict) and head.get("plugin") == "studio.kx.distrho.Kars"
          and head.get("params") == len(rows) - 1 == 3, d.stdout[:500])
    params = rows[1:]
    check("describe Kars: no editor (gui null)", "gui" in head and head["gui"] is None, head.get("gui", "missing"))
    check("describe Kars: its notes are MIDI (no MPE for it)",
          head.get("notes", {}).get("preferred") == "midi" and head["notes"].get("mpe") is None, head.get("notes"))
    sustain = params[0] if params else {}
    check("describe Kars: Sustain is a toggle with labels for 0 and 1",
          sustain.get("name") == "Sustain" and sustain.get("toggle") is True and [l["value"] for l in sustain.get("labels", [])] == [0, 1],
          sustain)
    volume = params[2] if len(params) > 2 else {}
    check("describe Kars: Volume's range and default", (volume.get("min"), volume.get("max"), volume.get("default")) == (0, 100, 75), volume)

    if os.path.exists(OBXF.split("#")[0]):
        d = subprocess.run([clapjack, "--describe", OBXF], capture_output=True, text=True, timeout=60)
        rows = lines(d.stdout)
        check("describe OB-Xf: stdout is JSON alone (its log goes to stderr)",
              d.returncode == 0 and rows and all(isinstance(r, dict) for r in rows) and len(rows) == rows[0]["params"] + 1, d.stdout[:300])
    else:
        print("skip describe OB-Xf: not installed")

    d = subprocess.run([clapjack, "--describe", os.path.join(work, "nosuch.clap#x")], capture_output=True, text=True, timeout=60)
    rows = lines(d.stdout)
    check("describe a missing plugin: an error line, exit 1", d.returncode == 1 and len(rows) == 1 and "error" in rows[0], d.stdout)

    # --- params in a running clapjack ------------------------------------------------------------------------
    p = subprocess.Popen([clapjack, "-n", "cjtool", KARS], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                         stderr=subprocess.DEVNULL, text=True)
    time.sleep(2)
    out, _ = p.communicate("params\npresets\nquit\n", timeout=20)
    running = [json.loads(line[6:]) for line in out.splitlines() if line.startswith("#PAR> {")]
    check("params: a #PAR> line per parameter, as --describe gives them", running == params, (running, params))
    check("params and presets end with their counts", "#PAR> end 3" in out.splitlines() and "#PRS> end 0" in out.splitlines(), out)

    # --- Surge XT: its notes, and a rescan after a preset load ----------------------------------------------
    if os.path.exists(SURGE.split("#")[0]):
        d = subprocess.run([clapjack, "--describe", SURGE], capture_output=True, text=True, timeout=120)
        head = lines(d.stdout)[0] if d.stdout else {}
        notes = head.get("notes") or {}
        check("describe Surge XT: an editor embedded in X11, none floating, none in Wayland",
              head.get("gui") == {"x11": True, "x11_floating": False, "wayland": False, "wayland_floating": False}, head.get("gui"))
        check("describe Surge XT: prefers CLAP notes, clapjack reads MPE for it, per-note parameters",
              notes.get("preferred") == "clap" and notes.get("mpe") == "host" and head.get("per_note_params", 0) > 0, head)
        p = subprocess.Popen([clapjack, "-n", "cjsurge", SURGE], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             stderr=subprocess.DEVNULL, text=True)
        time.sleep(6)
        p.stdin.write(f"preset {SURGE_PRESET}\n")
        p.stdin.flush()
        time.sleep(3)
        out, _ = p.communicate("quit\n", timeout=30)
        par = [line for line in out.splitlines() if line.startswith("#PAR>")]
        changed = [json.loads(line[6:]) for line in par if line.startswith("#PAR> {")]
        check("Surge XT preset: #PAR> changed info, the 9 renamed parameters, #PAR> end 9",
              par[:1] == ["#PAR> changed info"] and par[-1:] == ["#PAR> end 9"] and len(changed) == 9
              and any(c["name"] == "A Osc 1 Morph" for c in changed), par[:3] + par[-2:])
    else:
        print("skip Surge XT: not installed")
finally:
    shutil.rmtree(work, ignore_errors=True)

print("PASS" if not failures else f"FAIL ({failures})")
sys.exit(1 if failures else 0)
