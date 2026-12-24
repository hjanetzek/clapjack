#!/bin/sh
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: ISC
#
# Import Oscairn's CLAP host (https://github.com/oscairn/oscairn, AGPL-3.0-or-later) into third_party/oscairn/, in
# Oscairn's own layout, at one commit, then apply our changes from patches/*.patch on top.
#
#   tools/import-oscairn.sh OSCAIRN_REPOSITORY [COMMIT]
#
# OSCAIRN_REPOSITORY: a local clone of Oscairn. COMMIT: what to import (default: the one in third_party/oscairn/COMMIT).
# The result is committed by hand, one commit per import ("Import oscairn SHORT"). A patch that doesn't apply any more
# stops the script with its rejected hunks in *.rej files; fix them, then refresh the patch file.

set -eu

repository=${1:?usage: tools/import-oscairn.sh OSCAIRN_REPOSITORY [COMMIT]}
root=$(git rev-parse --show-toplevel)
target="$root/third_party/oscairn"
commit=${2:-$(cat "$target/COMMIT" 2>/dev/null || true)}
[ -n "$commit" ] || { echo "import-oscairn: no COMMIT given and none in $target/COMMIT" >&2; exit 2; }
commit=$(git -C "$repository" rev-parse --verify "$commit^{commit}")

# What we take: the crate (with its vendored clap-sys and oscairn-clap-sys), the files its tests read from outside it,
# and Oscairn's licence.
paths="
core/clap-host/rust
core/plugin-host/src/clap_host.h
core/plugin-host/include/kick_clap/Host.h
core/clap-ext/include/oscairn-clap
core/clap-host/third_party/clap/include/clap/version.h
core/test-support/recorded.rs
LICENSE
"

rm -rf "$target"
mkdir -p "$target"
# shellcheck disable=SC2086 # the paths are one per word
git -C "$repository" archive --format=tar "$commit" $paths | tar -x -C "$target"
echo "$commit" > "$target/COMMIT"

# On the files alone (not the index: it holds the last import's patched files). A patch that doesn't fit any more
# leaves its rejected hunks in *.rej files: fix those, then refresh the patch from the result.
for patch in "$root"/patches/*.patch; do
    [ -e "$patch" ] || break
    echo "import-oscairn: applying $(basename "$patch")"
    if ! git -C "$root" apply "$patch"; then
        git -C "$root" apply --reject "$patch" || true
        echo "import-oscairn: $(basename "$patch") doesn't apply: see the *.rej files" >&2
        exit 1
    fi
done

echo "import-oscairn: oscairn $(git -C "$repository" rev-parse --short "$commit") in third_party/oscairn"
