// SPDX-License-Identifier: AGPL-3.0-or-later
//! StateFiles.h (core/plugin-host/src): a state bundle made in a private folder beside its destination and renamed
//! into place whole, and size-limited reads; failures worded as the C++ throws them.
use crate::host::Failure;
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
fn temporary_folder(parent: &Path) -> Option<PathBuf> {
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
fn temporary_folder(parent: &Path) -> Option<PathBuf> {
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
        // SAFETY: strerror's string, copied at once.
        Some(n) => unsafe { std::ffi::CStr::from_ptr(strerror(n)) }.to_string_lossy().into_owned(),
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
        if self.destination.exists() || self.destination.is_symlink() {
            return Err(Failure::runtime("State destination already exists"));
        }
        std::fs::rename(&self.temporary, &self.destination).map_err(|e| fs_error("rename", &e, &[&self.temporary, &self.destination]))?;
        self.temporary = PathBuf::new();
        Ok(())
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
