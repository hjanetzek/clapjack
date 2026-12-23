// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: AGPL-3.0-or-later

//! States and host-side presets on disk, as jalv's zynthian protocol has them for LV2.
//!
//! - A state is a directory: Oscairn's `plugin.id` and `state.clap`. `save state DIR` writes them into DIR, which may
//!   exist (jalv's lilv_state_save does that too); Oscairn's own save refuses an existing destination, so the state
//!   goes into a fresh directory inside DIR first and its files are moved out.
//! - A host-side preset (`save preset [BANK,]LABEL`) is such a state in `BASE/PLUGIN.presets.clap/LABEL/`, BASE being
//!   the working directory (zynthian starts its engines in its presets directory, as for jalv's
//!   `PWD/PLUGIN.presets.lv2`), with `preset.txt`: `label=`, `bank=`, `plugin=` lines. Its URI is `file://` and the
//!   directory's path, with a trailing slash.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The metadata file of a host-side preset.
pub const PRESET_FILE: &str = "preset.txt";
/// The directories of a plugin's host-side presets end with this.
pub const PRESETS_SUFFIX: &str = ".presets.clap";

/// Letters, digits, '_', '-' and '.' only, as jalv's fix_filename(); never empty, never "." or "..".
pub fn file_name(text: &str) -> String {
    let name: String = text.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') { c } else { '_' }).collect();
    if name.is_empty() || name.chars().all(|c| c == '.') {
        format!("_{name}")
    } else {
        name
    }
}

/// One line of preset.txt: newlines would end it.
fn line(text: &str) -> String {
    text.replace(['\n', '\r'], " ")
}

/// A host-side preset's metadata.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PresetInfo {
    pub label: String,
    pub bank: String,
    pub plugin: String,
}

pub fn write_info(dir: &Path, info: &PresetInfo) -> io::Result<()> {
    let text = format!("label={}\nbank={}\nplugin={}\n", line(&info.label), line(&info.bank), line(&info.plugin));
    fs::write(dir.join(PRESET_FILE), text)
}

const MAX_INFO_BYTES: u64 = 65536;

/// The preset.txt of `dir`, if it has one (at most 64 KiB read: the file is outside input).
pub fn read_info(dir: &Path) -> Option<PresetInfo> {
    use std::io::Read;
    let mut text = Vec::new();
    fs::File::open(dir.join(PRESET_FILE)).ok()?.take(MAX_INFO_BYTES).read_to_end(&mut text).ok()?;
    let text = String::from_utf8_lossy(&text).into_owned();
    let mut info = PresetInfo::default();
    for l in text.lines() {
        match l.split_once('=') {
            Some(("label", v)) => info.label = v.to_owned(),
            Some(("bank", v)) => info.bank = v.to_owned(),
            Some(("plugin", v)) => info.plugin = v.to_owned(),
            _ => {}
        }
    }
    Some(info)
}

/// Save a state into `dir` (made if missing, kept if there) with `save`, which writes a state into a directory that
/// must not exist yet: into a fresh one inside `dir`, whose files are then moved into `dir`, replacing theirs.
pub fn save_into(dir: &Path, save: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("can't make {}: {e}", dir.display()))?;
    let fresh = (0..1000)
        .map(|i| dir.join(format!(".clapjack-save-{}-{i}", std::process::id())))
        .find(|p| !p.exists())
        .ok_or_else(|| format!("no room for a state in {}", dir.display()))?;
    let saved = save(&fresh);
    let moved = saved.and_then(|()| {
        for entry in fs::read_dir(&fresh).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let to = dir.join(entry.file_name());
            if to.is_dir() {
                fs::remove_dir_all(&to).map_err(|e| format!("can't replace {}: {e}", to.display()))?;
            }
            fs::rename(entry.path(), &to).map_err(|e| format!("can't move {}: {e}", to.display()))?;
        }
        Ok(())
    });
    let _ = fs::remove_dir_all(&fresh);
    moved
}

/// The state directory of `path` for `load state`: the directory, or the one of its state.clap.
pub fn state_dir(path: &str) -> PathBuf {
    let p = Path::new(path);
    if p.file_name().is_some_and(|n| n == "state.clap") {
        p.parent().map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    } else {
        p.to_path_buf()
    }
}

/// The directory of a host-side preset `label` of the plugin named `plugin_name` under `base`.
pub fn preset_dir(base: &Path, plugin_name: &str, label: &str) -> PathBuf {
    base.join(format!("{}{PRESETS_SUFFIX}", file_name(plugin_name))).join(file_name(label))
}

/// A host-side preset's URI.
pub fn preset_uri(dir: &Path) -> String {
    let abs = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    // Percent-encoded as lilv's file URIs are: no space (zynthian reads a #PRS> line's URI up to the first one), no
    // byte outside URIs' unreserved characters and the path's slashes
    let mut uri = String::from("file://");
    for &b in abs.as_os_str().as_encoded_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri.push('/');
    uri
}

/// The directory of a `file://` URI (percent-decoded), or None for another kind or a broken escape.
pub fn uri_dir(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file://")?.trim_end_matches('/').as_bytes();
    let mut out = Vec::with_capacity(path.len());
    let mut i = 0;
    while i < path.len() {
        if path[i] == b'%' {
            // Two hex digits (from_str_radix alone would take "+f")
            let hex = path.get(i + 1..i + 3).filter(|h| h.iter().all(u8::is_ascii_hexdigit))?;
            out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(path[i]);
            i += 1;
        }
    }
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

/// The host-side presets of the plugin `plugin_id` under each of `bases` (`*.presets.clap/*/preset.txt`), as
/// (URI, label), sorted by label.
pub fn scan(bases: &[PathBuf], plugin_id: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for base in bases {
        let Ok(entries) = fs::read_dir(base) else { continue };
        for set in entries.flatten() {
            if !set.file_name().to_string_lossy().ends_with(PRESETS_SUFFIX) {
                continue;
            }
            let Ok(presets) = fs::read_dir(set.path()) else { continue };
            for preset in presets.flatten() {
                let dir = preset.path();
                if let Some(info) = read_info(&dir).filter(|i| i.plugin == plugin_id) {
                    found.push((preset_uri(&dir), info.label));
                }
            }
        }
    }
    found.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    found.dedup();
    found
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("clapjack-presets-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A save as Oscairn's: refuses an existing directory, writes two files.
    fn oscairn_save(state: &'static [u8]) -> impl FnOnce(&Path) -> Result<(), String> {
        move |p: &Path| {
            if p.exists() {
                return Err("State destination already exists".into());
            }
            fs::create_dir(p).unwrap();
            fs::write(p.join("plugin.id"), b"org.example.synth").unwrap();
            fs::write(p.join("state.clap"), state).unwrap();
            Ok(())
        }
    }

    #[test]
    fn preset_uris_are_percent_encoded() {
        let dir = Path::new("/no such/Grün#1%");
        let uri = preset_uri(dir);
        assert_eq!(uri, "file:///no%20such/Gr%C3%BCn%231%25/");
        assert_eq!(uri_dir(&uri).as_deref(), Some(dir));
        assert_eq!(uri_dir("file:///plain/dir/").as_deref(), Some(Path::new("/plain/dir")));
        assert_eq!(uri_dir("file:///broken%2"), None);
        assert_eq!(uri_dir("file:///signed%+f"), None);
        assert_eq!(uri_dir("file:///signed%-1"), None);
        assert_eq!(uri_dir("clap-preset:0:x#"), None);
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(file_name("Warm Pad / 2"), "Warm_Pad___2");
        assert_eq!(file_name(""), "_");
        assert_eq!(file_name(".."), "_..");
        assert_eq!(file_name("OB-Xf.v1"), "OB-Xf.v1");
    }

    #[test]
    fn a_state_is_saved_into_an_existing_directory_and_replaces_the_last() {
        let dir = temp("into");
        fs::write(dir.join("other.txt"), b"kept").unwrap();
        save_into(&dir, oscairn_save(b"first")).unwrap();
        save_into(&dir, oscairn_save(b"second")).unwrap();
        assert_eq!(fs::read(dir.join("state.clap")).unwrap(), b"second");
        assert_eq!(fs::read(dir.join("other.txt")).unwrap(), b"kept", "the directory's other files stay");
        let left: Vec<_> = fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(".clapjack")).collect();
        assert!(left.is_empty(), "no working directory left");
        let failed = save_into(&dir, |_: &Path| Err("nope".to_owned()));
        assert_eq!(failed, Err("nope".to_owned()));
        assert_eq!(fs::read(dir.join("state.clap")).unwrap(), b"second", "a failed save changes nothing");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn presets_are_found_by_their_plugin_and_listed_by_label() {
        let base = temp("scan");
        for (label, plugin) in [("Pad", "org.example.synth"), ("Bass", "org.example.synth"), ("Other", "org.example.else")] {
            let dir = preset_dir(&base, "Example Synth", label);
            save_into(&dir, oscairn_save(b"x")).unwrap();
            write_info(&dir, &PresetInfo { label: label.into(), bank: "Mine".into(), plugin: plugin.into() }).unwrap();
        }
        let found = scan(std::slice::from_ref(&base), "org.example.synth");
        let labels: Vec<_> = found.iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(labels, ["Bass", "Pad"]);
        let dir = uri_dir(&found[1].0).unwrap();
        assert_eq!(read_info(&dir).unwrap().bank, "Mine");
        assert!(found[1].0.starts_with("file:///") && found[1].0.ends_with("/Pad/"), "{}", found[1].0);
        assert!(scan(&[base.join("missing")], "org.example.synth").is_empty());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_label_with_a_newline_stays_one_line() {
        let dir = temp("info");
        write_info(&dir, &PresetInfo { label: "a\nbank=evil".into(), bank: "b".into(), plugin: "p".into() }).unwrap();
        assert_eq!(read_info(&dir).unwrap(), PresetInfo { label: "a bank=evil".into(), bank: "b".into(), plugin: "p".into() });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_state_takes_the_directory_or_its_state_file() {
        assert_eq!(state_dir("/x/y"), PathBuf::from("/x/y"));
        assert_eq!(state_dir("/x/y/state.clap"), PathBuf::from("/x/y"));
    }
}
