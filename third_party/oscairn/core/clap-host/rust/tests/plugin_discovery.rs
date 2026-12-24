// SPDX-License-Identifier: AGPL-3.0-or-later
// The oracle the differential runs is built by the POSIX build (core/CMakeLists.txt), and the bytes below need
// std::os::unix::ffi::OsStrExt, so the file is built only where both exist.
#![cfg(unix)]
//
// The Rust `plugin_search_paths` (core/clap-host/rust/src/plugin_discovery.rs) against the C++
// `oscairn::pluginSearchPaths` (core/plugin-host/src/discovery.cpp): the same environment through both,
// every path compared as raw bytes. The C++ side is tests/discovery_oracle.cpp, built by CMake as
// oscairn-discovery-oracle (its path in OSCAIRN_DISCOVERY_ORACLE, which ctest sets) and run here.
//
// The C++ tests of discovery.cpp use no fixtures, so the inputs are generated: the environment variables
// the function reads (HOME, LV2_PATH, and CLAP_PATH, which default_search_paths reads) in hostile
// combinations -- unset, empty, separators, odd and non-UTF-8 names, long values.

use oscairn_clap_host::plugin_discovery::plugin_search_paths;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::Command;

#[path = "../../../test-support/recorded.rs"]
mod recorded;
/// What the C++ answered, for this system's own default folders; it is asked only with OSCAIRN_ORACLE set.
static CPP: recorded::Recorded = recorded::Recorded::new(if cfg!(target_os = "macos") {
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/recorded/discovery-macos.txt")
} else {
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/recorded/discovery-linux.txt")
});

/// What the C++ answers for `case`, which this process's environment holds.
fn cpp(case: &Case) -> String {
    CPP.text(format!("{case:?}"), || {
        let oracle = std::env::var_os("OSCAIRN_DISCOVERY_ORACLE").expect("OSCAIRN_DISCOVERY_ORACLE, which ctest sets");
        let output = Command::new(oracle).output().expect("runs the oracle");
        assert!(output.status.success(), "the oracle fails for {case:?}:\n{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).expect("the oracle's output is UTF-8")
    })
}

/// The search paths as the oracle prints them: a count line, then each path as its byte length and the
/// bytes in hex, one per line.
fn render(paths: &[PathBuf]) -> String {
    let mut out = format!("{}\n", paths.len());
    for path in paths {
        let bytes = path.as_os_str().as_bytes();
        out.push_str(&format!("{} ", bytes.len()));
        for byte in bytes {
            out.push_str(&format!("{byte:02x}"));
        }
        out.push('\n');
    }
    out
}

/// One environment: each variable is unset (None) or set to these bytes.
#[derive(Debug)]
struct Case {
    home: Option<Vec<u8>>,
    lv2_path: Option<Vec<u8>>,
    clap_path: Option<Vec<u8>>,
}

fn apply(case: &Case) {
    for (key, value) in [("HOME", &case.home), ("LV2_PATH", &case.lv2_path), ("CLAP_PATH", &case.clap_path)] {
        match value {
            Some(bytes) => std::env::set_var(key, OsStr::from_bytes(bytes)),
            None => std::env::remove_var(key),
        }
    }
}

#[test]
fn plugin_search_paths_match_the_cpp() {
    let mut cases = Vec::new();
    let homes: [Option<&[u8]>; 9] =
        [None, Some(b""), Some(b"/"), Some(b"/home/u"), Some(b"/home/u/"), Some(b"a:b"), Some(b".."), Some(b"/home/\xc3\xbcml\xaf\x74"), Some(&[b'/'; 300])];
    let lv2_paths: [Option<&[u8]>; 15] = [
        None,
        Some(b""),
        Some(b":"),
        Some(b"::"),
        Some(b"a"),
        Some(b"a:b"),
        Some(b"a::b"),
        Some(b":a"),
        Some(b"a:"),
        Some(b"a:b:c"),
        Some(b"/x:/y"),
        Some(b"with space:/and:colon"),
        Some(b"/\xc3\xbcml\xaf\x74"),
        Some(&[b':'; 250]),
        Some(b"one:two::three:"),
    ];
    let clap_paths: [Option<&[u8]>; 4] = [None, Some(b""), Some(b"x"), Some(b"x:y")];
    for home in homes {
        for lv2_path in lv2_paths {
            for clap_path in clap_paths {
                cases.push(Case { home: home.map(|v| v.to_vec()), lv2_path: lv2_path.map(|v| v.to_vec()), clap_path: clap_path.map(|v| v.to_vec()) });
            }
        }
    }
    assert!(cases.len() >= 200, "at least 200 hostile inputs: {}", cases.len());

    for (index, case) in cases.iter().enumerate() {
        apply(case);
        let expected = cpp(case);
        let actual = render(&plugin_search_paths());
        assert!(expected == actual, "case {index} ({case:?}):\n--- C++\n{expected}\n--- Rust\n{actual}");
    }

    // A value just past the environment's own bytes: a non-UTF-8 HOME and LV2_PATH (0xff) both sides.
    let case = Case { home: Some(b"/home/\xff".to_vec()), lv2_path: Some(b"/a\xff:/b".to_vec()), clap_path: None };
    apply(&case);
    let expected = cpp(&case);
    let actual = render(&plugin_search_paths());
    assert!(expected == actual, "non-UTF-8:\n--- C++\n{expected}\n--- Rust\n{actual}");

    std::env::remove_var("HOME");
    std::env::remove_var("LV2_PATH");
    std::env::remove_var("CLAP_PATH");
}
