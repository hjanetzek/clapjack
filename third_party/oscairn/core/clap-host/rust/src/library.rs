// SPDX-License-Identifier: AGPL-3.0-or-later
//! A CLAP binary, opened once per process however many instances use it (Internal.h's Library and openLibrary).
use clap_sys::entry::clap_plugin_entry;
use clap_sys::factory::plugin_factory::{clap_plugin_factory, CLAP_PLUGIN_FACTORY_ID};
use clap_sys::version::clap_version_is_compatible;
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

#[cfg(unix)]
extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}
#[cfg(unix)]
const RTLD_NOW: c_int = 2;
#[cfg(target_os = "macos")]
const RTLD_LOCAL: c_int = 4;
#[cfg(all(unix, not(target_os = "macos")))]
const RTLD_LOCAL: c_int = 0;

/// The binary loaded, its initializers run (null when it cannot be).
#[cfg(unix)]
fn load(binary: &Path) -> Result<*mut c_void, String> {
    let binary = CString::new(binary.to_string_lossy().into_owned()).map_err(|e| e.to_string())?;
    // SAFETY: a NUL-terminated string; the library's initializers run, as loading a plugin means.
    Ok(unsafe { dlopen(binary.as_ptr(), RTLD_NOW | RTLD_LOCAL) })
}
#[cfg(unix)]
/// SAFETY: `handle` is load's, not yet closed.
unsafe fn symbol(handle: *mut c_void, name: &std::ffi::CStr) -> *mut c_void {
    // SAFETY: as the caller promises.
    unsafe { dlsym(handle, name.as_ptr()) }
}
#[cfg(unix)]
/// SAFETY: `handle` is load's, closed once.
unsafe fn close(handle: *mut c_void) {
    // SAFETY: as the caller promises.
    unsafe { dlclose(handle) };
}

// kernel32's, which every Windows program links (a staticlib carries no #[link]).
#[cfg(windows)]
extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
}
/// The DLLs the plugin depends on are looked for in its own folder first, as other CLAP hosts load them.
#[cfg(windows)]
const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x8;
#[cfg(windows)]
fn load(binary: &Path) -> Result<*mut c_void, String> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = binary.as_os_str().encode_wide().chain([0]).collect();
    if wide[..wide.len() - 1].contains(&0) {
        return Err("path holds a NUL".into());
    }
    // SAFETY: a NUL-terminated wide string; the DLL's initializers run, as loading a plugin means.
    Ok(unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) })
}
#[cfg(windows)]
/// SAFETY: `handle` is load's, not yet freed.
unsafe fn symbol(handle: *mut c_void, name: &std::ffi::CStr) -> *mut c_void {
    // SAFETY: as the caller promises.
    unsafe { GetProcAddress(handle, name.as_ptr()) }
}
#[cfg(windows)]
/// SAFETY: `handle` is load's, freed once.
unsafe fn close(handle: *mut c_void) {
    // SAFETY: as the caller promises.
    unsafe { FreeLibrary(handle) };
}

pub struct Library {
    handle: *mut c_void,
    pub entry: *const clap_plugin_entry,
    pub path: String,
    pub cpath: CString,
}
// SAFETY: the entry's calls are the plugin's to make thread-safe (CLAP); the handle is only closed on drop.
unsafe impl Send for Library {}
// SAFETY: as Send.
unsafe impl Sync for Library {}

/// A bundle's binary: on macOS Contents/MacOS/<its stem>; elsewhere Contents/<arch>-<os>/<its stem>.clap (VST3's
/// layout, which Firefly Synth ships its CLAP in: Contents/x86_64-linux/), or <its stem> there; else the first file
/// there. A file is its own binary.
fn executable(path: &Path) -> PathBuf {
    if !cfg!(target_os = "macos") && path.is_dir() {
        let directory = path.join("Contents").join(format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS));
        let stem = path.file_stem().unwrap_or_default();
        for name in [path.file_name().unwrap_or_default(), stem] {
            if directory.join(name).is_file() {
                return directory.join(name);
            }
        }
        if let Ok(entries) = std::fs::read_dir(&directory) {
            for entry in entries.flatten() {
                if entry.path().is_file() {
                    return entry.path();
                }
            }
        }
    }
    if cfg!(target_os = "macos") && path.is_dir() {
        let directory = path.join("Contents/MacOS");
        let conventional = directory.join(path.file_stem().unwrap_or_default());
        if conventional.is_file() {
            return conventional;
        }
        if let Ok(entries) = std::fs::read_dir(&directory) {
            for entry in entries.flatten() {
                if entry.path().is_file() {
                    return entry.path();
                }
            }
        }
    }
    path.to_path_buf()
}

/// How the error of a file that does not load as a plugin begins.
pub const NOT_LOADED: &str = "Cannot load a compatible native CLAP binary";

impl Library {
    fn open(source: &str) -> Result<Library, String> {
        let cpath = CString::new(source).map_err(|e| e.to_string())?;
        crate::window::prepare(); // before the binary loads and its entry starts, where a toolkit may look at the display once
        let handle = load(&executable(Path::new(source)))?;
        // SAFETY: a handle load gave.
        let entry = if handle.is_null() { std::ptr::null() } else { unsafe { symbol(handle, c"clap_entry") }.cast::<clap_plugin_entry>() };
        let mut library = Library { handle, entry: std::ptr::null(), path: source.to_owned(), cpath };
        // SAFETY: clap_entry, when found, is the plugin's entry structure.
        let usable = !entry.is_null()
            && unsafe {
                clap_version_is_compatible((*entry).clap_version) && (*entry).init.is_some() && (*entry).deinit.is_some() && (*entry).get_factory.is_some()
            };
        if !usable {
            return Err(format!("{NOT_LOADED}: {source}"));
        }
        // SAFETY: checked above.
        if !unsafe { ((*entry).init.unwrap())(library.cpath.as_ptr()) } {
            return Err(format!("CLAP entry initialization failed: {source}"));
        }
        library.entry = entry;
        Ok(library)
    }
    pub fn factory(&self) -> Option<&clap_plugin_factory> {
        // SAFETY: an initialized entry; the factory it gives lives as long as the library.
        let f = unsafe { ((*self.entry).get_factory.unwrap())(CLAP_PLUGIN_FACTORY_ID.as_ptr()) }.cast::<clap_plugin_factory>();
        // SAFETY: as above.
        let f = unsafe { f.as_ref()? };
        (f.get_plugin_count.is_some() && f.get_plugin_descriptor.is_some() && f.create_plugin.is_some()).then_some(f)
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        if !self.entry.is_null() {
            // SAFETY: initialized; deinit once.
            unsafe { ((*self.entry).deinit.unwrap())() };
        }
        if !self.handle.is_null() {
            // SAFETY: load's handle, closed once.
            unsafe { close(self.handle) };
        }
    }
}

/// entry.init and deinit are per binary, not per instance: every host holds the library it uses, and the next
/// instance of a binary in use shares it.
pub fn open(source: &str) -> Result<Arc<Library>, String> {
    static LIBRARIES: Mutex<Option<HashMap<String, Weak<Library>>>> = Mutex::new(None);
    let mut libraries = LIBRARIES.lock().unwrap_or_else(|e| e.into_inner());
    let path = std::fs::canonicalize(source).map_err(|e| canonical_error(source, &e))?.to_string_lossy().into_owned();
    let map = libraries.get_or_insert_with(HashMap::new);
    if let Some(existing) = map.get(&path).and_then(Weak::upgrade) {
        return Ok(existing);
    }
    let library = Arc::new(Library::open(&path)?);
    map.insert(path, Arc::downgrade(&library));
    Ok(library)
}

/// What std::filesystem::canonical's filesystem_error says: libc++'s words on macOS, libstdc++'s elsewhere (Linux).
fn canonical_error(path: &str, e: &std::io::Error) -> String {
    let what = e.raw_os_error().map(|n| {
        // SAFETY: strerror's string, copied at once.
        unsafe { std::ffi::CStr::from_ptr(strerror(n)) }.to_string_lossy().into_owned()
    });
    let what = what.unwrap_or_else(|| e.to_string());
    if cfg!(target_os = "macos") {
        format!("filesystem error: in canonical: {what} [\"{path}\"] [\"\"]")
    } else {
        format!("filesystem error: cannot make canonical path: {what} [{path}]") // libstdc++'s, as clap-host-rust sees it on Linux
    }
}
extern "C" {
    fn strerror(n: c_int) -> *const c_char;
}
