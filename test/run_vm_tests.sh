#!/bin/bash
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: ISC
#
# clapjack's JACK tests in a test VM (zynthian-ui's tools/vm_new.sh, Arch): a private jack2 with the dummy
# backend (/opt/jack, the kiosk session stopped), then the CLAP and the LV2 end-to-end tests.
#
#   test/run_vm_tests.sh [CLAP_PLUGINS_BUNDLE]   (OSCAIRN_PLUGINS: a build's plugins/, for the golden test's)
#
# Run from a tree built with -Dclap=enabled (build/clapjack and build/jalv). CLAP_PLUGINS_BUNDLE: free-audio/clap-plugins' clap-plugins.clap, for
# test_clap_plugins.py (skipped without it, said so). PY: the Python with JACK-Client and numpy
# (default ~/zyntest-venv/bin/python).

set -u
bundle=${1:-}
py=${PY:-$HOME/zyntest-venv/bin/python}

# The kiosk session's PipeWire off, jack2's libjack first, jackd with the dummy backend
systemctl is-active -q greetd && sudo systemctl stop greetd
# shellcheck disable=SC1091
. /opt/jack/env.sh
if ! pgrep -x jackd > /dev/null; then
    setsid jackd -d dummy -r 48000 -p 256 > /tmp/jackd.log 2>&1 < /dev/null &
    sleep 2
fi

# LV2_PATH: links to the test bundles only (lilv crashes on meson's *.p directories in build/test)
links=$(mktemp -d)
ln -s "$PWD"/build/test/*.lv2 "$links"/
export LV2_PATH="$links:/usr/lib/lv2"

# Each test's whole output, for a failure's details
logs=${LOGS:-/tmp/clapjack-tests}
mkdir -p "$logs"

failed=0
run() {
    local name=$1
    shift
    local out
    out=$(timeout 900 "$py" "$@" 2>&1)
    local rc=$?
    echo "$out" > "$logs/$name.log"
    echo "$name: $(echo "$out" | tail -1)"
    if [ $rc -ne 0 ]; then
        echo "$out" | grep -E "^FAIL" | sed 's/^/    /'
        echo "    (all of it: $logs/$name.log)"
        failed=1
    fi
}

run clap_e2e test/test_clap_e2e.py build/clapjack
run clap_protocol test/test_clap_protocol.py build/clapjack
run clap_automation test/test_clap_automation.py build/clapjack
run clap_mod test/test_clap_mod.py build/clapjack
run clap_notes test/test_clap_notes.py build/clapjack
run clap_tool test/test_clap_tool.py build/clapjack
run clap_threads test/test_clap_threads.py build/clapjack
# The plugins' windows on an X server of their own (Xvfb, when installed: xorg-server-xvfb)
if [ -z "${DISPLAY:-}" ] && command -v Xvfb > /dev/null; then
    pgrep -f "Xvfb :99" > /dev/null || { setsid Xvfb :99 -screen 0 1600x1000x24 > /tmp/xvfb.log 2>&1 < /dev/null & sleep 1; }
    DISPLAY=:99 run clap_gui test/test_clap_gui.py build/clapjack
    DISPLAY=:99 run lv2_x11_ui_jalv test/test_x11_ui_e2e.py build/jalv
    DISPLAY=:99 run lv2_x11_ui_clapjack test/test_x11_ui_e2e.py build/clapjack
else
    run clap_gui test/test_clap_gui.py build/clapjack
    run lv2_x11_ui_jalv test/test_x11_ui_e2e.py build/jalv
    run lv2_x11_ui_clapjack test/test_x11_ui_e2e.py build/clapjack
fi
if [ -n "$bundle" ]; then
    run clap_plugins test/test_clap_plugins.py build/clapjack "$bundle"
    run clap_mpe test/test_clap_mpe.py build/clapjack "$bundle"
else
    echo "clap_plugins: not run (no clap-plugins.clap given)"
fi
# The LV2 cases and the CLAP ones (clapjack hosts both); jalv itself (built without the CLAP host) for the rest
run lv2_golden test/test_protocol_golden.py --jalv build/clapjack
for program in jalv clapjack; do
    run "lv2_locale_$program" test/test_locale_e2e.py "build/$program"
    run "lv2_bypass_$program" test/test_bypass_e2e.py "build/$program"
    run "lv2_automation_$program" test/test_automation_e2e.py --jalv "build/$program" --server jack2-dummy --repeat 3
done

rm -rf "$links"
exit $failed
