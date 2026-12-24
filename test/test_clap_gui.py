#!/usr/bin/env python3
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: AGPL-3.0-or-later

"""End-to-end test of a CLAP plugin's own window (CLAPJACK.md "Windows"): `ui show|hide|toggle` and `#GUI>`, with both
kinds of host window (--gui x11: Oscairn's, libX11; --gui gtk: clapjack's GTK ones), for a JUCE editor (OB-Xf, Arch's
ob-xf-clap) and a DPF one (Nekobi, dpf-plugins-clap):

- `ui show` makes the window, titled with the client name, the plugin's editor a child of it; `#GUI> shown`;
- `ui hide` unmaps it and keeps the editor; `ui show` again shows the same window;
- the person's close (WM_DELETE_WINDOW, sent here as a window manager sends it) ends the editor: `#GUI> hidden`; a
  later `ui show` makes it again;
- no X error along the way (an editor looking up a window manager's atoms, a request on a window gone).

Needs a JACK server and an X display (DISPLAY; Xvfb will do); without one, skipped, said so.

  python3 test/test_clap_gui.py build/clapjack
"""

import ctypes, os, subprocess, sys, threading, time

clapjack = sys.argv[1]
failures = 0
PLUGINS = [("obxf", "/usr/lib/clap/OB-Xf.clap#org.surge-synth-team.OB-Xf"),
           ("nekobi", "/usr/lib/clap/Nekobi.clap#studio.kx.distrho.Nekobi")]


def check(what, ok, detail: object = ""):
    global failures
    print(f"{'ok  ' if ok else 'FAIL'} {what}" + ("" if ok else f": {detail}"))
    failures += not ok


class TextProperty(ctypes.Structure):
    """Xutil.h's XTextProperty."""
    _fields_ = [("value", ctypes.c_void_p), ("encoding", ctypes.c_ulong), ("format", ctypes.c_int),
                ("nitems", ctypes.c_ulong)]


class X:
    """The display, through libX11: find a top-level window by name, its children and whether it's mapped, close it."""

    class ClientMessage(ctypes.Structure):
        _fields_ = [("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int),
                    ("display", ctypes.c_void_p), ("window", ctypes.c_ulong), ("message_type", ctypes.c_ulong),
                    ("format", ctypes.c_int), ("l", ctypes.c_long * 5), ("pad", ctypes.c_long * 12)]

    class Attributes(ctypes.Structure):
        _fields_ = [("x", ctypes.c_int), ("y", ctypes.c_int), ("width", ctypes.c_int), ("height", ctypes.c_int),
                    ("border_width", ctypes.c_int), ("depth", ctypes.c_int), ("visual", ctypes.c_void_p),
                    ("root", ctypes.c_ulong), ("class_", ctypes.c_int), ("bit_gravity", ctypes.c_int),
                    ("win_gravity", ctypes.c_int), ("backing_store", ctypes.c_int), ("backing_planes", ctypes.c_ulong),
                    ("backing_pixel", ctypes.c_ulong), ("save_under", ctypes.c_int), ("colormap", ctypes.c_ulong),
                    ("map_installed", ctypes.c_int), ("map_state", ctypes.c_int), ("all_event_masks", ctypes.c_long),
                    ("your_event_mask", ctypes.c_long), ("do_not_propagate_mask", ctypes.c_long),
                    ("override_redirect", ctypes.c_int), ("screen", ctypes.c_void_p)]

    def __init__(self):
        self.x = ctypes.CDLL("libX11.so.6")
        self.x.XOpenDisplay.restype = ctypes.c_void_p
        self.x.XDefaultRootWindow.restype = ctypes.c_ulong
        self.x.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
        self.x.XQueryTree.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
                                      ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.POINTER(ctypes.c_ulong)),
                                      ctypes.POINTER(ctypes.c_uint)]
        self.x.XGetWMName.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(TextProperty)]
        self.x.XInternAtom.restype = ctypes.c_ulong
        self.x.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
        self.x.XSendEvent.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_long, ctypes.c_void_p]
        self.x.XGetWindowAttributes.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_void_p]
        self.x.XFlush.argtypes = [ctypes.c_void_p]
        self.d = self.x.XOpenDisplay(None)

    def children(self, w):
        root, parent = ctypes.c_ulong(), ctypes.c_ulong()
        kids, n = ctypes.POINTER(ctypes.c_ulong)(), ctypes.c_uint()
        if not self.x.XQueryTree(self.d, w, ctypes.byref(root), ctypes.byref(parent), ctypes.byref(kids), ctypes.byref(n)):
            return []
        return [kids[i] for i in range(n.value)]

    def find(self, name):
        for w in self.children(self.x.XDefaultRootWindow(self.d)):
            # WM_NAME in any encoding (XFetchName reads only STRING's; a window may give UTF8_STRING): its bytes
            title = TextProperty()
            if self.x.XGetWMName(self.d, w, ctypes.byref(title)) and title.value and \
                    ctypes.string_at(title.value, title.nitems) == name.encode():
                return w
        return None

    def mapped(self, w):
        a = self.Attributes()
        return bool(self.x.XGetWindowAttributes(self.d, w, ctypes.byref(a))) and a.map_state == 2  # IsViewable

    def close(self, w):
        e = self.ClientMessage(type=33, window=w, format=32,
                               message_type=self.x.XInternAtom(self.d, b"WM_PROTOCOLS", 0))
        e.l[0] = self.x.XInternAtom(self.d, b"WM_DELETE_WINDOW", 0)
        self.x.XSendEvent(self.d, w, 0, 0, ctypes.byref(e))
        self.x.XFlush(self.d)


if not os.environ.get("DISPLAY"):
    print("skip: no X display (DISPLAY)")
    print("PASS")
    sys.exit(0)
x = X()

for gui in ("x11", "gtk"):
    for short, plugin in PLUGINS:
        if not os.path.exists(plugin.split("#")[0]):
            print(f"skip {short}: not installed")
            continue
        name = f"cjgui-{short}-{gui}"
        p = subprocess.Popen([clapjack, "-n", name, "--gui", gui, plugin], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             stderr=subprocess.STDOUT, text=True)
        lines = []
        threading.Thread(target=lambda: [lines.append(l.rstrip("\n")) for l in p.stdout], daemon=True).start()

        def cmd(c, want=None, wait=6.0):
            n = len([l for l in lines if l.startswith("#GUI>")])
            p.stdin.write(c + "\n")
            p.stdin.flush()
            end = time.time() + wait
            while time.time() < end:
                got = [l for l in lines if l.startswith("#GUI>")][n:]
                if got and (want is None or got[-1] == want):
                    return got[-1]
                time.sleep(0.05)
            return None

        def until(f, wait=6.0):
            end = time.time() + wait
            while time.time() < end:
                v = f()
                if v:
                    return v
                time.sleep(0.05)
            return None

        for _ in range(200):
            if any(l.strip() == ">" for l in lines):
                break
            time.sleep(0.05)
        what = f"{short} ({gui})"
        check(f"{what}: ui show answers #GUI> shown", cmd("ui show", "#GUI> shown") == "#GUI> shown", lines[-5:])
        w = until(lambda: x.find(name))
        check(f"{what}: the window, named {name}, mapped, the editor in it",
              w is not None and until(lambda: x.mapped(w)) and len(x.children(w)) >= 1, w)
        check(f"{what}: ui hide unmaps it", cmd("ui hide", "#GUI> hidden") == "#GUI> hidden" and until(lambda: not x.mapped(w)), w)
        check(f"{what}: ui show shows the same window again", cmd("ui show", "#GUI> shown") == "#GUI> shown"
              and until(lambda: x.mapped(w)) and x.find(name) == w, (w, x.find(name)))
        n = len([l for l in lines if l.startswith("#GUI>")])
        x.close(w)
        closed = until(lambda: "#GUI> hidden" in [l for l in lines if l.startswith("#GUI>")][n:])
        check(f"{what}: the person's close: #GUI> hidden, the window unmapped (kept)", closed and until(lambda: not x.mapped(w)), lines[-3:])
        check(f"{what}: ui toggle shows it again", cmd("ui toggle", "#GUI> shown") == "#GUI> shown" and until(lambda: x.mapped(w)), lines[-3:])
        p.stdin.write("quit\n")
        p.stdin.flush()
        try:
            rc = p.wait(timeout=20)
        except subprocess.TimeoutExpired:
            p.kill()
            rc = None
        errors = [l for l in lines if "X error" in l]
        check(f"{what}: quit, status 0, no X error", rc == 0 and not errors, (rc, errors[:2]))

print("PASS" if not failures else f"FAIL ({failures})")
sys.exit(1 if failures else 0)
