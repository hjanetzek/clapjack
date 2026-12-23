#!/usr/bin/env python3
# Copyright 2026 zynthian contributors
# SPDX-License-Identifier: ISC

"""End-to-end test of the console's X11 UIs (--x11-ui, src/console/x11_ui.c): a plugin's own X11 UI in a plain X11
window, ui show|hide|toggle and #GUI> as jalv.gtk3 -H, without GTK. With a DPF UI (Nekobi, dpf-plugins-lv2), a JUCE
one (Surge XT, surge-xt-lv2) and x42's (dpl, x42-plugins):

- `ui show` makes the window, named with the client name, the UI a child of it; `#GUI> shown`;
- `ui hide` frees the UI and its window (as jalv.gtk3 -H's lazy UI); `ui show` makes them again;
- the person's close (WM_DELETE_WINDOW, sent here as a window manager sends it): `#GUI> hidden`, the window gone;
  `ui toggle` shows it again;
- no X error along the way (a UI looking up a window manager's atoms, a request on a window gone).

Needs a JACK server and an X display (DISPLAY; Xvfb will do); without one, skipped, said so. Plugins not installed
are skipped.

  python3 test/test_x11_ui_e2e.py build/jalv
"""

import ctypes, os, subprocess, sys, threading, time

jalv = sys.argv[1]
failures = 0
PLUGINS = [("nekobi", "http://distrho.sf.net/plugins/Nekobi"),
           ("surge", "https://surge-synthesizer.github.io/lv2/surge-xt"),
           ("dpl", "http://gareus.org/oss/lv2/dpl#stereo")]


def check(what, ok, detail: object = ""):
    global failures
    print(f"{'ok  ' if ok else 'FAIL'} {what}" + ("" if ok else f": {detail}"))
    failures += not ok


def installed(uri):
    try:
        import lilv
    except ImportError:
        return True
    w = lilv.World()
    w.load_all()
    return w.get_all_plugins().get_by_uri(w.new_uri(uri)) is not None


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
        self.x.XFetchName.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_char_p)]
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
            title = ctypes.c_char_p()
            if self.x.XFetchName(self.d, w, ctypes.byref(title)) and title.value == name.encode():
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

for short, uri in PLUGINS:
    if not installed(uri):
        print(f"skip {short}: not installed")
        continue
    name = f"x11ui-{short}"
    p = subprocess.Popen([jalv, "-n", name, "--x11-ui", uri], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                         stderr=subprocess.STDOUT, text=True)
    lines = []
    threading.Thread(target=lambda: [lines.append(l.rstrip("\n")) for l in p.stdout], daemon=True).start()

    def gui_lines():
        return [l for l in lines if l.startswith("#GUI>")]

    def cmd(c, want, wait=10.0):
        n = len(gui_lines())
        p.stdin.write(c + "\n")
        p.stdin.flush()
        end = time.time() + wait
        while time.time() < end:
            got = gui_lines()[n:]
            if got and got[-1] == want:
                return True
            time.sleep(0.05)
        return False

    def until(f, wait=8.0):
        end = time.time() + wait
        while time.time() < end:
            v = f()
            if v:
                return v
            time.sleep(0.05)
        return None

    for _ in range(400):
        if any(l.strip() == ">" for l in lines):
            break
        time.sleep(0.05)
    check(f"{short}: ui show answers #GUI> shown", cmd("ui show", "#GUI> shown"), lines[-5:])
    w = until(lambda: x.find(name))
    check(f"{short}: the window, named {name}, mapped, the UI in it",
          w is not None and until(lambda: x.mapped(w)) and len(x.children(w)) >= 1, w)
    check(f"{short}: ui hide frees it (the window gone)", cmd("ui hide", "#GUI> hidden") and until(lambda: x.find(name) is None),
          lines[-3:])
    check(f"{short}: ui show makes it again", cmd("ui show", "#GUI> shown") and until(lambda: x.find(name)), lines[-3:])
    w = until(lambda: x.find(name))
    n = len(gui_lines())
    if w:
        x.close(w)
    closed = until(lambda: "#GUI> hidden" in gui_lines()[n:])
    check(f"{short}: the person's close: #GUI> hidden, the window gone", closed and until(lambda: x.find(name) is None), lines[-3:])
    check(f"{short}: ui toggle shows it again", cmd("ui toggle", "#GUI> shown") and until(lambda: x.find(name)), lines[-3:])
    p.stdin.write("quit\n")
    p.stdin.flush()
    try:
        rc = p.wait(timeout=20)
    except subprocess.TimeoutExpired:
        p.kill()
        rc = None
    errors = [l for l in lines if "X error" in l]
    check(f"{short}: quit, status 0, no X error", rc == 0 and not errors, (rc, errors[:2]))

print("PASS" if not failures else f"FAIL ({failures})")
sys.exit(1 if failures else 0)
