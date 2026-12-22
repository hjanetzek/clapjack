#!/usr/bin/env python3
# Copyright 2026 zynthian contributors
# SPDX-License-Identifier: ISC

"""End-to-end test: a plugin's latency (its lv2:reportsLatency port) reaches JACK
on the right ports. JACK's latency callback asks, for the capture latency, for
the outputs' range from the inputs' (and for the playback latency the inputs'
from the outputs'): with nothing connected, the outputs' capture latency and the
inputs' playback latency are the plugin's, the other two 0. Needs a JACK server
and x42's digital peak limiter (x42-plugins: its lookahead, 64 frames at 48 kHz).

  python3 test/test_latency_e2e.py build/jalv [URI]
"""

import ctypes
import subprocess
import sys
import time

URI = "http://gareus.org/oss/lv2/dpl#stereo"
NAME = "latency-probe"


class Range(ctypes.Structure):
    _fields_ = [("min", ctypes.c_uint32), ("max", ctypes.c_uint32)]


def jack():
    """libjack itself (JACK-Client has no call for latencies)."""
    lib = ctypes.CDLL("libjack.so.0")
    lib.jack_client_open.restype = ctypes.c_void_p
    lib.jack_client_open.argtypes = [ctypes.c_char_p, ctypes.c_int, ctypes.c_void_p]
    lib.jack_port_by_name.restype = ctypes.c_void_p
    lib.jack_port_by_name.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
    lib.jack_port_get_latency_range.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.POINTER(Range)]
    lib.jack_port_flags.argtypes = [ctypes.c_void_p]
    lib.jack_get_ports.restype = ctypes.POINTER(ctypes.c_char_p)
    lib.jack_get_ports.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.c_ulong]
    lib.jack_client_close.argtypes = [ctypes.c_void_p]
    return lib


def latencies(lib, client):
    """{port: (is_output, capture (min, max), playback (min, max))} of the plugin's audio ports."""
    names = lib.jack_get_ports(client, f"^{NAME}:".encode(), b"audio", 0)
    found = {}
    i = 0
    while names and names[i]:
        name = names[i].decode()
        port = lib.jack_port_by_name(client, names[i])
        r = Range()
        lib.jack_port_get_latency_range(port, 0, ctypes.byref(r))  # JackCaptureLatency
        capture = (r.min, r.max)
        lib.jack_port_get_latency_range(port, 1, ctypes.byref(r))  # JackPlaybackLatency
        found[name] = (bool(lib.jack_port_flags(port) & 0x2), capture, (r.min, r.max))  # JackPortIsOutput
        i += 1
    return found


def main():
    jalv = sys.argv[1] if len(sys.argv) > 1 else "jalv"
    uri = sys.argv[2] if len(sys.argv) > 2 else URI
    lib = jack()
    client = lib.jack_client_open(b"latency-watch", 1, None)  # JackNoStartServer
    if not client:
        print("FAIL: no JACK server")
        return 1
    p = subprocess.Popen([jalv, "-n", NAME, uri], stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    failures = 0
    try:
        # The plugin reports its latency after its first run; JACK asks the callback again then
        ports = {}
        for _ in range(60):
            time.sleep(0.05)
            ports = latencies(lib, client)
            if any(out and capture[1] > 0 for out, capture, _ in ports.values()):
                break
        outputs = [n for n, (out, _, _) in ports.items() if out]
        inputs = [n for n, (out, _, _) in ports.items() if not out]
        if not outputs or not inputs:
            print(f"FAIL: audio inputs and outputs: {sorted(ports)}")
            return 1
        latency = ports[outputs[0]][1]
        print(f"plugin latency (the outputs' capture latency): {latency}")
        checks = [
            ("the outputs' capture latency is the plugin's (> 0)",
             latency[0] > 0 and all(ports[n][1] == latency for n in outputs)),
            ("the inputs' playback latency is the plugin's",
             all(ports[n][2] == latency for n in inputs)),
            ("the inputs' capture latency is 0 (nothing feeds them)",
             all(ports[n][1] == (0, 0) for n in inputs)),
            ("the outputs' playback latency is 0 (they feed nothing)",
             all(ports[n][2] == (0, 0) for n in outputs)),
        ]
        for what, ok in checks:
            print(f"{'ok  ' if ok else 'FAIL'} {what}")
            failures += not ok
        if failures:
            for n, (out, capture, playback) in sorted(ports.items()):
                print(f"    {n}: {'out' if out else 'in'} capture {capture} playback {playback}")
    finally:
        try:
            p.communicate("quit\n", timeout=10)
        except subprocess.TimeoutExpired:
            p.kill()
        lib.jack_client_close(client)
    print("PASS" if not failures else f"FAIL ({failures})")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
