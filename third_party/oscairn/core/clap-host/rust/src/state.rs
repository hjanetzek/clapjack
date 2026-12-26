// SPDX-License-Identifier: AGPL-3.0-or-later
//! StateFiles.h (core/plugin-host/src): a state bundle made in a private folder beside its destination and renamed
//! into place whole, and size-limited reads; failures worded as the C++ throws them.
use crate::host::{Failure, Parameter, MAX_EVENTS};
use crate::instance::precise;
use clap_sys::ext::params::{CLAP_PARAM_IS_READONLY, CLAP_PARAM_IS_STEPPED};
use std::ffi::{c_char, c_int};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

extern "C" {
    #[cfg(unix)]
    fn mkdtemp(template: *mut c_char) -> *mut c_char;
    fn strerror(n: c_int) -> *const c_char;
}

/// A new folder in `parent` named `.oscairn-state-` and six characters, made private (mkdtemp).
#[cfg(unix)]
pub fn temporary_folder(parent: &Path) -> Option<PathBuf> {
    let template = std::ffi::CString::new(parent.join(".oscairn-state-XXXXXX").into_os_string().into_encoded_bytes()).unwrap_or_default();
    let raw = template.into_raw();
    // SAFETY: a NUL-terminated template mkdtemp fills in place; taken back at once.
    let made = !unsafe { mkdtemp(raw) }.is_null();
    // SAFETY: into_raw's.
    let pattern = unsafe { std::ffi::CString::from_raw(raw) };
    made.then(|| PathBuf::from(pattern.to_string_lossy().into_owned()))
}
/// Windows has no mkdtemp: create_dir fails on a name that exists, so a name taken by someone else is never reused.
/// The folder takes its parent's permissions, as the destination will.
#[cfg(windows)]
pub fn temporary_folder(parent: &Path) -> Option<PathBuf> {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos()) ^ std::process::id();
    for _ in 0..100 {
        let name = format!(".oscairn-state-{:06x}", (seed.wrapping_add(COUNT.fetch_add(1, Relaxed).wrapping_mul(0x9e37_79b9))) & 0xff_ffff);
        match std::fs::create_dir(parent.join(&name)) {
            Ok(()) => return Some(parent.join(name)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return None,
        }
    }
    None
}

/// std::filesystem's filesystem_error text for a call on paths (libc++'s on macOS, libstdc++'s elsewhere).
pub fn fs_error(call: &str, e: &std::io::Error, paths: &[&Path]) -> Failure {
    let what = match e.raw_os_error() {
        // Windows' own numbers are not errno's: a missing folder is its 3. ENOENT is 2 everywhere.
        // SAFETY: strerror's string, copied at once.
        Some(n) => unsafe { std::ffi::CStr::from_ptr(strerror(if e.kind() == std::io::ErrorKind::NotFound { 2 } else { n })) }.to_string_lossy().into_owned(),
        None => e.to_string(),
    };
    let message = if cfg!(target_os = "macos") {
        let quoted: String = paths.iter().map(|p| format!(" [\"{}\"]", p.display())).collect();
        format!("filesystem error: in {call}: {what}{quoted}")
    } else {
        // libstdc++ names each failed call in words (canonical and file_size as clap-host-rust sees them on Linux; the others as its
        // filesystem sources word them), and shows only the paths a call was given, none empty.
        let words = match call {
            "canonical" => "cannot make canonical path",
            "file_size" => "cannot get file size",
            "create_directories" => "cannot create directories",
            "create_directory" => "cannot create directory",
            "rename" => "cannot rename",
            other => other,
        };
        let bracketed: String = paths.iter().filter(|p| !p.as_os_str().is_empty()).map(|p| format!(" [{}]", p.display())).collect();
        format!("filesystem error: {words}: {what}{bracketed}")
    };
    Failure::runtime(message)
}

/// std::filesystem's filesystem_error text where the C++ makes the call with its own standard library (the control
/// layer's canonical and file_size, which the C++ Session calls itself): MSVC's words on Windows, else fs_error's.
pub fn std_fs_error(call: &str, e: &std::io::Error, paths: &[&Path]) -> Failure {
    if !cfg!(windows) {
        return fs_error(call, e, paths);
    }
    // FormatMessage's text, as io::Error words it, without its " (os error N)".
    let system = e.to_string();
    let system = system.rsplit_once(" (os error ").map_or(system.as_str(), |(text, _)| text);
    let paths: Vec<String> = paths.iter().filter(|p| !p.as_os_str().is_empty()).map(|p| p.display().to_string()).collect();
    Failure::runtime(msvc_message(call, system, &paths))
}
/// MSVC's filesystem_error::what() for a call on one path: the call, the system's message, the path quoted. Checked
/// against MSVC for canonical and file_size; a call on two paths is not.
fn msvc_message(call: &str, system: &str, paths: &[String]) -> String {
    let quoted: Vec<String> = paths.iter().map(|p| format!("\"{p}\"")).collect();
    if quoted.is_empty() {
        format!("{call}: {system}")
    } else {
        format!("{call}: {system}: {}", quoted.join(", "))
    }
}

/// std::filesystem::canonical.
pub fn canonical(path: &Path) -> Result<PathBuf, Failure> {
    std::fs::canonicalize(path).map_err(|e| fs_error("canonical", &e, &[path, Path::new("")]))
}

/// fs::absolute(path).lexically_normal().
fn normal(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(path) };
    let mut out = PathBuf::new();
    for c in absolute.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// A state bundle: written into `temporary`, published to its destination whole.
pub struct Bundle {
    destination: PathBuf,
    pub temporary: PathBuf,
}
impl Bundle {
    pub fn new(path: &str) -> Result<Bundle, Failure> {
        if path.is_empty() {
            return Err(Failure::invalid("Invalid state directory"));
        }
        let destination = normal(Path::new(path));
        if destination.exists() || destination.is_symlink() {
            return Err(Failure::runtime(format!("State destination already exists: {}", destination.display())));
        }
        let parent = destination.parent().unwrap_or(Path::new("/")).to_path_buf();
        std::fs::create_dir_all(&parent).map_err(|e| fs_error("create_directories", &e, &[&parent]))?;
        let Some(pattern) = temporary_folder(&parent) else {
            return Err(Failure::runtime("Cannot create state working directory"));
        };
        let temporary = canonical(&pattern)?;
        Ok(Bundle { destination, temporary })
    }
    pub fn publish(mut self) -> Result<(), Failure> {
        let whole = self.temporary.clone();
        self.publish_folder(&whole)?;
        self.temporary = PathBuf::new();
        Ok(())
    }
    /// `folder`, inside this bundle's own, takes the destination's name; the rest goes with the bundle.
    pub fn publish_folder(&self, folder: &Path) -> Result<(), Failure> {
        if self.destination.exists() || self.destination.is_symlink() {
            return Err(Failure::runtime("State destination already exists"));
        }
        std::fs::rename(folder, &self.destination).map_err(|e| fs_error("rename", &e, &[folder, &self.destination]))
    }
}
impl Drop for Bundle {
    fn drop(&mut self) {
        if !self.temporary.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(&self.temporary);
        }
    }
}

pub fn write(path: &Path, data: &[u8]) -> Result<(), Failure> {
    let written = std::fs::File::create(path).and_then(|mut f| f.write_all(data));
    written.map_err(|_| Failure::runtime(format!("Cannot write state file: {}", path.display())))
}
pub fn read(path: &Path, limit: u64) -> Result<Vec<u8>, Failure> {
    use std::io::Read;
    let size = std::fs::metadata(path).map_err(|e| fs_error("file_size", &e, &[path]))?.len();
    if size > limit {
        return Err(Failure::runtime("State file exceeds size limit"));
    }
    // Take exactly the metadata-sized prefix: a file replaced or grown after metadata cannot make this read unbounded.
    let mut data = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(size).read_to_end(&mut data))
        .map_err(|_| Failure::runtime(format!("Cannot read state file: {}", path.display())))?;
    if data.len() as u64 != size {
        return Err(Failure::runtime(format!("Cannot read state file: {}", path.display())));
    }
    Ok(data)
}

/// PluginHost::saveSnapshot: the whole state where the plugin saves one (`save_state`), else its writable parameters as
/// text, in a bundle published at `directory`.
pub fn save_snapshot(
    directory: &str,
    parameters: &[Parameter],
    value_of: impl Fn(u32) -> f64,
    save_state: Option<impl FnOnce(&str) -> Result<(), Failure>>,
) -> Result<(), Failure> {
    let bundle = Bundle::new(directory)?;
    let mut out = String::new();
    if let Some(save) = save_state {
        save(&bundle.temporary.join("state").to_string_lossy())?;
        out += "state 1\n";
    } else {
        let writable: Vec<u32> = parameters.iter().filter(|p| p.flags & CLAP_PARAM_IS_READONLY == 0).map(|p| p.id).collect();
        if writable.len() > MAX_EVENTS {
            return Err(Failure::runtime("Parameter-only snapshots support at most 2048 writable parameters"));
        }
        out += "parameters 1\n";
        for id in writable {
            let value = value_of(id);
            if !value.is_finite() {
                return Err(Failure::runtime("Nonfinite plugin parameter"));
            }
            out += &format!("{id} {}\n", precise(value));
        }
    }
    write(&bundle.temporary.join("snapshot"), out.as_bytes())?;
    bundle.publish()
}
/// PluginHost::loadSnapshot; a plugin with sound `contexts` takes no parameter-only snapshot.
pub fn load_snapshot(
    directory: &str,
    parameters: &[Parameter],
    contexts: bool,
    load_state: impl FnOnce(&str) -> Result<(), Failure>,
    set_parameter: impl Fn(u32, f64) -> bool,
) -> Result<(), Failure> {
    let data = read(&Path::new(directory).join("snapshot"), 2 * 1024 * 1024)?;
    let text = String::from_utf8_lossy(&data);
    let mut words = text.split_ascii_whitespace();
    let kind = words.next().unwrap_or_default();
    if words.next().and_then(|v| v.parse::<u32>().ok()) != Some(1) {
        return Err(Failure::runtime("Invalid plugin snapshot version"));
    }
    if kind == "state" {
        if words.next().is_some() {
            return Err(Failure::runtime("Trailing snapshot data"));
        }
        return load_state(&Path::new(directory).join("state").to_string_lossy());
    }
    if kind != "parameters" || contexts {
        return Err(Failure::runtime("Unsupported parameter-only snapshot"));
    }
    let mut values: Vec<(u32, f64)> = Vec::new();
    let invalid = || Failure::runtime("Invalid parameter snapshot");
    while let Some(id) = words.next() {
        let id = id.parse::<u32>().map_err(|_| invalid())?;
        let value = words.next().and_then(|v| v.parse::<f64>().ok()).ok_or_else(invalid)?;
        if values.len() >= MAX_EVENTS || !value.is_finite() {
            return Err(invalid());
        }
        let fits = parameters.iter().find(|p| p.id == id).is_some_and(|p| {
            p.flags & CLAP_PARAM_IS_READONLY == 0
                && value >= p.minimum
                && value <= p.maximum
                && (p.flags & CLAP_PARAM_IS_STEPPED == 0 || value == value.trunc())
        });
        if !fits || values.iter().any(|v| v.0 == id) {
            return Err(Failure::runtime("Snapshot parameter does not match plugin"));
        }
        values.push((id, value));
    }
    if values.len() != parameters.iter().filter(|p| p.flags & CLAP_PARAM_IS_READONLY == 0).count() {
        return Err(Failure::runtime("Incomplete parameter snapshot"));
    }
    for (id, value) in values {
        if !set_parameter(id, value) {
            return Err(Failure::runtime("Snapshot parameter queue full"));
        }
    }
    Ok(())
}
/// The state files of the folder `from` copied into the folder `to`: what a snapshot, a saved sound or a state holds
/// (instance.rs, more.rs), nothing else in it. A plugin's user may own `from` and change it meanwhile: each part is opened
/// from its folder's descriptor, links never followed, and is a plain file, at most a state's size; with an `owner`, that
/// user's own (a hard link to root's is not). One that is gone, or holds neither a state nor a snapshot, is a missing file
/// in `read`'s words.
#[cfg(target_os = "linux")]
pub fn copy_bundle(from: &Path, to: &Path, owner: Option<u32>) -> Result<(), Failure> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    const O_NONBLOCK: c_int = 0o4000; // a FIFO opens at once, then is refused
    #[cfg(target_arch = "aarch64")]
    const O_NOFOLLOW: c_int = 0o100000;
    #[cfg(not(target_arch = "aarch64"))]
    const O_NOFOLLOW: c_int = 0o400000;
    let refused = || Failure::runtime(format!("Cannot read state directory: {}", from.display()));
    let missing = || fs_error("file_size", &std::io::Error::from_raw_os_error(2), &[&from.join("snapshot")]); // ENOENT
    let open = |path: &Path| match std::fs::OpenOptions::new().read(true).custom_flags(O_NOFOLLOW | O_NONBLOCK).open(path) {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(refused()),
    };
    let copy = |folder: &std::fs::File, to: &Path, names: &[&str]| -> Result<usize, Failure> {
        if !folder.metadata().is_ok_and(|m| m.is_dir()) {
            return Err(refused());
        }
        let mut found = 0;
        for name in names {
            let Some(file) = open(Path::new(&format!("/proc/self/fd/{}/{name}", folder.as_raw_fd())))? else { continue };
            let about = file.metadata().map_err(|_| refused())?;
            if !about.is_file() || owner.is_some_and(|o| about.uid() != o) {
                return Err(refused());
            }
            let mut out =
                std::fs::File::create(to.join(name)).map_err(|_| Failure::runtime(format!("Cannot write state file: {}", to.join(name).display())))?;
            let most = crate::more::MAX_STATE_BYTES;
            let copied = std::io::copy(&mut std::io::Read::take(file, most + 1), &mut out)
                .map_err(|_| Failure::runtime(format!("Cannot write state file: {}", to.join(name).display())))?;
            if copied > most {
                return Err(Failure::runtime("State file exceeds size limit"));
            }
            found += 1;
        }
        Ok(found)
    };
    let folder = open(from)?.ok_or_else(missing)?;
    if copy(&folder, to, &["state.clap", "snapshot"])? == 0 {
        return Err(missing());
    }
    copy(&folder, to, &["plugin.id"])?;
    if let Some(state) = open(Path::new(&format!("/proc/self/fd/{}/state", folder.as_raw_fd())))? {
        let to = to.join("state");
        std::fs::create_dir(&to).map_err(|e| fs_error("create_directory", &e, &[&to]))?;
        copy(&state, &to, &["plugin.id", "state.clap"])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    // MSVC's words, as the Windows CI's C++ Session answered performance.load (run 49485467094).
    #[test]
    fn msvc_wording() {
        let system = "The system cannot find the file specified.";
        assert_eq!(super::msvc_message("canonical", system, &["D:/t/none".into()]), r#"canonical: The system cannot find the file specified.: "D:/t/none""#);
        assert_eq!(
            super::msvc_message("file_size", system, &[r"D:\t\performance.json".into()]),
            r#"file_size: The system cannot find the file specified.: "D:\t\performance.json""#
        );
    }

    /// Whether a file or its whole folder is gone, it is a missing file: the control layer goes by these words.
    #[test]
    fn a_missing_folder_is_a_missing_file() {
        let gone = std::env::temp_dir().join(format!("oscairn-state-gone-{}", std::process::id()));
        for path in [gone.clone(), gone.join("snapshot")] {
            assert!(super::read(&path, 5).is_err_and(|e| e.message.contains("No such file")), "{}", path.display());
        }
    }

    /// Only a bundle's own plain files cross: a link, a FIFO and, from a plugin user's folder, a hard link of root's do not.
    #[cfg(target_os = "linux")]
    #[test]
    fn copied_bundle_takes_only_its_files() {
        use std::os::unix::fs::{symlink, MetadataExt};
        let top = std::env::temp_dir().join(format!("oscairn-copy-{}", std::process::id()));
        let from = top.join("from");
        let made = std::cell::Cell::new(0);
        let copy_of = |owner: Option<u32>| {
            let to = top.join(format!("to-{}", made.replace(made.get() + 1)));
            std::fs::create_dir(&to).unwrap();
            super::copy_bundle(&from, &to, owner).map(|()| to).map_err(|e| e.message)
        };
        let copy = || copy_of(None);
        std::fs::create_dir_all(from.join("state")).unwrap();
        std::fs::write(top.join("secret"), "secret").unwrap();
        assert!(copy().is_err_and(|e| e.contains("filesystem error") && e.contains("No such file")), "nothing saved: a missing file");
        for (name, text) in [("snapshot", "state 1\n"), ("state/plugin.id", "a.b"), ("state/state.clap", "bytes"), ("other", "left")] {
            std::fs::write(from.join(name), text).unwrap();
        }
        let to = copy().unwrap();
        assert_eq!(std::fs::read(to.join("state/state.clap")).unwrap(), b"bytes");
        assert_eq!(std::fs::read(to.join("snapshot")).unwrap(), b"state 1\n");
        assert!(!to.join("other").exists());
        let bytes = from.join("state/state.clap");
        std::fs::remove_file(&bytes).unwrap();
        symlink(top.join("secret"), &bytes).unwrap();
        assert!(copy().is_err(), "a symbolic link");
        std::fs::remove_file(&bytes).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(&bytes).status().unwrap().success());
        assert!(copy().is_err(), "a FIFO");
        std::fs::remove_dir_all(from.join("state")).unwrap();
        symlink(&top, from.join("state")).unwrap();
        assert!(copy().is_err(), "a linked folder");
        std::fs::remove_file(from.join("state")).unwrap();
        std::fs::remove_file(from.join("snapshot")).unwrap();
        std::fs::hard_link(top.join("secret"), from.join("state.clap")).unwrap();
        let own = top.metadata().unwrap().uid();
        assert!(copy_of(Some(own)).is_ok() && copy_of(Some(own + 1)).is_err(), "another user's file, linked");
        std::fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn read_enforces_the_size_limit() -> Result<(), String> {
        let path = std::env::temp_dir().join(format!("oscairn-state-read-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, b"12345").map_err(|e| e.to_string())?;
        assert_eq!(super::read(&path, 5).map_err(|e| e.message)?, b"12345");
        let error = match super::read(&path, 4) {
            Err(error) => error.message,
            Ok(_) => return Err("an over-limit state file was read".into()),
        };
        assert_eq!(error, "State file exceeds size limit");
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
        Ok(())
    }
    // StateFiles.h reads exactly file_size bytes; procfs makes that prefix distinction deterministic.
    #[cfg(target_os = "linux")]
    #[test]
    fn read_uses_the_metadata_sized_prefix() -> Result<(), String> {
        let path = std::path::Path::new("/proc/self/status");
        let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        assert_eq!(size, 0, "procfs must report its metadata size separately from its contents");
        assert!(!std::fs::read(path).map_err(|e| e.to_string())?.is_empty());
        let data = super::read(path, 1).map_err(|e| e.message)?;
        assert!(data.is_empty(), "the read must stop at the metadata-sized prefix");
        Ok(())
    }
}
