// SPDX-License-Identifier: AGPL-3.0-or-later
//! The plugin search paths the C++ `oscairn::pluginSearchPaths` (core/plugin-host/src/discovery.cpp)
//! assembles: the CLAP host's own default paths, then the LV2 folders for the user and the system, then
//! `LV2_PATH`'s entries. The C++ stays in use; this is the Rust port, held to it by
//! tests/plugin_discovery.rs (the C++ oracle is core/plugin-host/tests/discovery_oracle.cpp).
use std::path::PathBuf;

/// The folders to look for plugins in, in order: `default_search_paths`' (CLAP_PATH, `~/.clap`, the
/// system's CLAP folders), then `~/.lv2` and, on macOS, `~/Library/Audio/Plug-Ins/LV2`, then the
/// system's LV2 folders (`/Library/Audio/Plug-Ins/LV2` on macOS, else `/usr/lib/lv2` and
/// `/usr/local/lib/lv2`), then `LV2_PATH`'s entries (split on `:`, empty ones left out).
pub fn plugin_search_paths() -> Vec<PathBuf> {
    let mut result = crate::discovery::default_search_paths();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        result.push(home.join(".lv2"));
        if cfg!(target_os = "macos") {
            result.push(home.join("Library/Audio/Plug-Ins/LV2"));
        }
    }
    if cfg!(target_os = "macos") {
        result.push("/Library/Audio/Plug-Ins/LV2".into());
    } else {
        result.push("/usr/lib/lv2".into());
        result.push("/usr/local/lib/lv2".into());
    }
    if let Some(paths) = std::env::var_os("LV2_PATH") {
        result.extend(std::env::split_paths(&paths).filter(|p| !p.as_os_str().is_empty()));
    }
    result
}
