#!/bin/sh
# Copyright 2026 Hannes Janetzek
# SPDX-License-Identifier: ISC
#
# Build the Rust static library of rust/ for meson and copy it where meson wants it:
#
#   tools/cargo-staticlib.sh CARGO CRATE_DIR TARGET_DIR OUTPUT BUILDTYPE
#
# BUILDTYPE is meson's: "debug" builds cargo's dev profile, everything else its release profile. Cargo.lock is
# used as it is (--locked); the crate has no crates.io dependencies, so this works offline.

set -eu

cargo=$1
crate=$2
target=$3
output=$4
buildtype=$5

if [ "$buildtype" = debug ]; then
    "$cargo" build --locked --manifest-path "$crate/Cargo.toml" --target-dir "$target"
    built="$target/debug/libclapjack_host.a"
else
    "$cargo" build --locked --release --manifest-path "$crate/Cargo.toml" --target-dir "$target"
    built="$target/release/libclapjack_host.a"
fi
cp "$built" "$output"
