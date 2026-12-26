// SPDX-License-Identifier: AGPL-3.0-or-later
//! A helper program run isolated (the scan helper, the library's extractors): its own process group (Windows: the Job
//! Object it puts itself in, `confine`), its output bounded, the last of its stderr kept, killed at a timeout, on request,
//! or past a memory limit; and the helper's side, which ends it when the process that started it dies.
use std::ffi::c_int;
#[cfg(target_os = "linux")]
use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// How a helper ended (C++'s IsolatedRun::Outcome, in its order).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    Exited,
    Failed,
    TimedOut,
    Canceled,
    Oversized,
    OverMemory,
    NoPipe,
    NoLaunch,
}
/// A helper's run: how it ended, its output, and the last 2 KiB of its stderr, its newlines as spaces.
#[derive(Debug)]
pub struct Isolated {
    pub outcome: Outcome,
    pub output: Vec<u8>,
    pub stderr_tail: String,
}

#[cfg(unix)]
#[repr(C)]
pub(crate) struct PollFd {
    pub fd: c_int,
    pub events: i16,
    pub revents: i16,
}
#[cfg(unix)]
pub(crate) const POLLIN: i16 = 1;
#[cfg(unix)]
const SIGKILL: c_int = 9;
#[cfg(target_os = "macos")]
type Nfds = u32;
#[cfg(all(unix, not(target_os = "macos")))]
type Nfds = std::ffi::c_ulong;
#[cfg(unix)]
extern "C" {
    pub(crate) fn poll(fds: *mut PollFd, count: Nfds, milliseconds: c_int) -> c_int;
    fn kill(pid: c_int, signal: c_int) -> c_int;
    fn _exit(status: c_int) -> !;
}
#[cfg(unix)]
use std::os::fd::{AsRawFd, RawFd as Raw};
#[cfg(unix)]
fn raw(pipe: &impl AsRawFd) -> Raw {
    pipe.as_raw_fd()
}
/// Whether the pipe can be read without waiting (data, or its end), waiting up to `milliseconds` for that.
#[cfg(unix)]
fn ready(fd: Raw, milliseconds: c_int) -> bool {
    let mut p = PollFd { fd, events: POLLIN, revents: 0 };
    // SAFETY: one pollfd, ours.
    unsafe { poll(&mut p, 1, milliseconds) > 0 && p.revents != 0 }
}

#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, RawHandle as Raw};
#[cfg(windows)]
fn raw(pipe: &impl AsRawHandle) -> Raw {
    pipe.as_raw_handle()
}
// kernel32's, which every Windows program links (a staticlib carries no #[link]).
#[cfg(windows)]
extern "system" {
    fn PeekNamedPipe(pipe: Raw, buffer: *mut u8, size: u32, read: *mut u32, available: *mut u32, left: *mut u32) -> i32;
    fn GetStdHandle(which: u32) -> Raw;
    fn GetFileType(file: Raw) -> u32;
    fn GetLastError() -> u32;
    fn GetCurrentProcess() -> Raw;
    fn TerminateProcess(process: Raw, code: u32) -> i32;
    fn CreateJobObjectW(security: *const u8, name: *const u16) -> Raw;
    fn SetInformationJobObject(job: Raw, class: c_int, information: *const u64, size: u32) -> i32;
    fn AssignProcessToJobObject(job: Raw, process: Raw) -> i32;
    fn CloseHandle(handle: Raw) -> i32;
    fn SetErrorMode(mode: u32) -> u32;
}
/// Whether the pipe can be read without waiting (data, or its end); if not, this waits `milliseconds`.
#[cfg(windows)]
fn ready(pipe: Raw, milliseconds: u64) -> bool {
    let mut available = 0;
    // SAFETY: our end of a pipe, open while this runs; nothing is read, only counted.
    let open = unsafe { PeekNamedPipe(pipe, std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut available, std::ptr::null_mut()) } != 0;
    if open && available == 0 {
        std::thread::sleep(Duration::from_millis(milliseconds));
        return false;
    }
    true
}

/// The helper and what it started ended: its process group, or on Windows the Job Object, which goes with the helper.
#[cfg(unix)]
fn end(child: &mut Child) {
    // SAFETY: a signal to the helper's own process group.
    unsafe { kill(-(child.id() as c_int), SIGKILL) };
}
#[cfg(windows)]
fn end(child: &mut Child) {
    let _ = child.kill(); // fails only for one that has ended
}

/// A pipe read as far as it goes without waiting, or until `most` bytes: one filled as fast as it is read would keep the
/// caller here. False once it ended.
fn drain(pipe: &mut impl Read, most: usize, ready: impl Fn() -> bool, mut take: impl FnMut(&[u8]) -> bool) -> bool {
    let (mut buffer, mut taken) = ([0u8; 4096], 0);
    while taken < most && ready() {
        match pipe.read(&mut buffer) {
            Ok(0) | Err(_) => return false,
            Ok(n) if !take(&buffer[..n]) => return true,
            Ok(n) => taken += n,
        }
    }
    true
}

/// Runs `arguments[0]` with the rest isolated: a process group of its own (no console window on Windows), its stdout kept up to `max_output` bytes,
/// the last 2 KiB of its stderr, and a stdin pipe only this process holds, which it can watch (`watch_parent_pipe`).
/// It is killed with its group at the timeout, when `canceled`, when its output passes `max_output`, or when
/// `memory_of(its pid)`, read every 10 ms or so, passes `memory_limit` (0: none; a spike between two readings is not
/// seen). Exited: it ended with status 0. Off any thread that must keep answering.
pub fn run_isolated(
    arguments: &[String],
    timeout: Duration,
    max_output: usize,
    canceled: Option<&AtomicBool>,
    memory_limit: u64,
    memory_of: Option<&dyn Fn(u32) -> u64>,
) -> Isolated {
    #[cfg(unix)]
    use std::os::unix::process::CommandExt;
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    let mut run = Isolated { outcome: Outcome::NoLaunch, output: Vec::new(), stderr_tail: String::new() };
    let Some((program, rest)) = arguments.split_first() else { return run };
    let mut command = Command::new(program);
    command.args(rest).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(target_os = "linux")]
    command.env_clear().envs(environment());
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let Ok(mut child) = command.spawn() else { return run };
    let _life = child.stdin.take(); // dropped at our return, which ends the helper's watch
    let (Some(mut output), Some(mut errors)) = (child.stdout.take(), child.stderr.take()) else {
        run.outcome = Outcome::NoPipe;
        return run;
    };
    let (out_pipe, errors_pipe) = (raw(&output), raw(&errors));
    let (mut open, mut errors_open, mut oversized, mut over_memory, mut stopped) = (true, true, false, false, false);
    let mut tail = Vec::new();
    // Both pipes read as far as they go: stdout up to max_output, which ends the helper, stderr 64 KiB a time (what a pipe
    // holds on Linux and macOS), so that a flood of it does not put off the timeout.
    let mut read_all = |open: &mut bool, errors_open: &mut bool, oversized: &mut bool, kept: &mut Vec<u8>| {
        if *open && !*oversized {
            *open = drain(
                &mut output,
                usize::MAX,
                || ready(out_pipe, 0),
                |b| {
                    *oversized = kept.len() + b.len() > max_output;
                    if !*oversized {
                        kept.extend_from_slice(b);
                    }
                    !*oversized
                },
            );
        }
        if *errors_open {
            *errors_open = drain(
                &mut errors,
                64 << 10,
                || ready(errors_pipe, 0),
                |b| {
                    tail.extend_from_slice(b);
                    tail.drain(..tail.len().saturating_sub(2048));
                    true
                },
            );
        }
    };
    let deadline = Instant::now() + timeout;
    let status = loop {
        read_all(&mut open, &mut errors_open, &mut oversized, &mut run.output);
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Err(_) => break None,
            Ok(None) => {}
        }
        over_memory = memory_limit != 0 && memory_of.is_some_and(|f| f(child.id()) > memory_limit);
        if oversized || over_memory || Instant::now() >= deadline || canceled.is_some_and(|c| c.load(Relaxed)) {
            stopped = !oversized && !over_memory;
            end(&mut child);
            break child.wait().ok();
        }
        if open {
            ready(out_pipe, 10);
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    read_all(&mut open, &mut errors_open, &mut oversized, &mut run.output);
    run.stderr_tail = String::from_utf8_lossy(&tail).trim_end().replace(['\n', '\r'], " ");
    run.outcome = if stopped {
        if canceled.is_some_and(|c| c.load(Relaxed)) {
            Outcome::Canceled
        } else {
            Outcome::TimedOut
        }
    } else if oversized {
        Outcome::Oversized
    } else if over_memory {
        Outcome::OverMemory
    } else if status.is_some_and(|s| s.success()) {
        Outcome::Exited
    } else {
        Outcome::Failed
    };
    run
}

/// The helper's side: when the stdin pipe its launcher holds ends (the launcher died), the helper exits at once, so a
/// hung plugin never leaves it running alone. Nothing when stdin is not a pipe (a run by hand keeps its input).
#[cfg(unix)]
pub fn watch_parent_pipe() {
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::FileTypeExt;
    std::thread::spawn(|| {
        // SAFETY: stdin, borrowed, never closed here.
        let stdin = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(0) });
        if !stdin.metadata().is_ok_and(|m| m.file_type().is_fifo()) {
            return;
        }
        let mut byte = [0u8];
        loop {
            match (&*stdin).read(&mut byte) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Ok(1) => return,
                // SAFETY: the launcher is gone and nobody waits for this process; it ends without unwinding the plugin's threads.
                _ => unsafe { _exit(1) },
            }
        }
    });
}

/// The same on Windows. The pipe is asked every 100 ms, never read: while a read waits on it, GetFileType on it waits too,
/// and a plugin's C runtime calls that for stdin as its DLL loads.
#[cfg(windows)]
pub fn watch_parent_pipe() {
    let (watching, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = watching.send(());
        // SAFETY: stdin's handle, never closed here.
        let stdin = unsafe { GetStdHandle(-10i32 as u32) };
        // SAFETY: as above; FILE_TYPE_PIPE.
        if unsafe { GetFileType(stdin) } != 3 {
            return;
        }
        loop {
            // SAFETY: as ready.
            if unsafe { PeekNamedPipe(stdin, std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) } == 0 {
                // SAFETY: plain calls. ERROR_BROKEN_PIPE: the launcher is gone. TerminateProcess, as ExitProcess waits for the
                // loader's lock, which a plugin hung in its DllMain holds. Any other failure: no pipe that can be watched.
                unsafe {
                    if GetLastError() == 109 {
                        TerminateProcess(GetCurrentProcess(), 1);
                    }
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    let _ = started.recv(); // a thread starts under the loader's lock, so before any plugin loads
}

/// The users plugin processes run as when their launcher is root (the devices): 60706 to 61183, which no distribution or
/// systemd gives out (systemd's docs/UIDS-GIDS.md), so no account is needed. The last ones are the helpers'.
pub const PLUGIN_USERS: std::ops::Range<u32> = 60706..61084;
#[cfg(target_os = "linux")]
const HELPER_USERS: std::ops::Range<u32> = 61084..61184;

/// The data folder's entries a plugin may read: its bundle, the asset libraries and the items the engine answers with.
#[cfg(target_os = "linux")]
pub(crate) const SHARED: [&str; 6] = ["Plugins", "AssetLibraries", "assets", "Assets", "Items", "Libraries"];

/// Root's data folder as a plugin's user finds it: the way to it open (search only), what SHARED names as it is, the rest
/// (Performances, Sounds, keys, settings) closed to all but root, in each of its Libraries too. Folders another user owns
/// are left alone, and hidden entries (installs under way) and workers' folders (worker_host's os::worker_user), which their
/// users pass through when the temporary folder is here.
/// shortcut: an entry first made while a plugin runs is closed when the next plugin process starts; close it where it is
/// made if a plugin must never see one.
#[cfg(target_os = "linux")]
fn guard_data_home(home: &Path) {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let change = |path: &Path, to: &dyn Fn(u32) -> u32| {
        let Ok(m) = std::fs::metadata(path) else { return };
        let (mode, wanted) = (m.mode() & 0o7777, to(m.mode() & 0o7777));
        if m.uid() == 0 && mode != wanted {
            if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(wanted)) {
                eprintln!("oscairn: {} keeps its permissions: {e}", path.display());
            }
        }
    };
    let close = |folder: &Path| {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let passed = [&b"."[..], b"oscairn-worker-"].iter().any(|start| name.as_encoded_bytes().starts_with(start));
            if !SHARED.iter().any(|s| name == *s) && !passed {
                change(&entry.path(), &|mode| mode & !0o077);
            }
        }
    };
    let Ok(real) = home.canonicalize() else { return };
    if !real.metadata().is_ok_and(|m| m.uid() == 0) {
        return;
    }
    close(&real);
    for library in std::fs::read_dir(real.join("Libraries")).into_iter().flatten().flatten() {
        close(&library.path());
    }
    // Opened last, once what lies behind is closed.
    for folder in home.ancestors().chain(real.ancestors()).filter(|f| !f.as_os_str().is_empty()) {
        change(folder, &|mode| mode | 0o001);
    }
}
/// The data folder's place on Linux (assets.cpp's defaultRoot, files.rs's data_home).
#[cfg(target_os = "linux")]
pub(crate) fn data_home() -> Option<PathBuf> {
    let env = |n: &str| std::env::var_os(n).filter(|v| !v.is_empty()).map(PathBuf::from);
    env("OSCAIRN_DATA_HOME").or_else(|| Some(env("XDG_DATA_HOME").or_else(|| Some(env("HOME")?.join(".local/share")))?.join("oscairn")))
}

/// Linux, as root: this process becomes `user` for good, its group alone, no capability left and none to gain, before it
/// loads a plugin; it may still give its threads real-time priority up to `priority`. Not root (every desktop), nothing.
/// Called with one thread running.
#[cfg(target_os = "linux")]
pub fn drop_root(user: u32, priority: u64) -> Result<(), String> {
    extern "C" {
        fn geteuid() -> u32;
        fn setgroups(count: usize, groups: *const u32) -> c_int;
        fn setresgid(real: u32, effective: u32, saved: u32) -> c_int;
        fn setresuid(real: u32, effective: u32, saved: u32) -> c_int;
        fn setrlimit(resource: c_int, limits: *const [u64; 2]) -> c_int;
        fn prctl(option: c_int, ...) -> c_int;
    }
    // SAFETY: no arguments.
    if unsafe { geteuid() } != 0 {
        return Ok(());
    }
    if let Some(home) = data_home() {
        guard_data_home(&home);
    }
    let failed = |what: &str| format!("cannot run plugins as user {user}: {what}: {}", std::io::Error::last_os_error());
    // SAFETY: plain calls on this process: RLIMIT_RTPRIO (14), PR_SET_NO_NEW_PRIVS (38), then the groups while still root.
    unsafe {
        if priority != 0 && setrlimit(14, &[priority, priority]) != 0 {
            eprintln!("oscairn: a plugin's audio thread gets no real-time priority: {}", std::io::Error::last_os_error());
        }
        if prctl(38, 1 as std::ffi::c_ulong, 0 as std::ffi::c_ulong, 0 as std::ffi::c_ulong, 0 as std::ffi::c_ulong) != 0 {
            return Err(failed("no_new_privs"));
        }
        if setgroups(0, std::ptr::null()) != 0 || setresgid(user, user, user) != 0 {
            return Err(failed("its group"));
        }
        if setresuid(user, user, user) != 0 {
            return Err(failed("its user"));
        }
    }
    Ok(())
}
/// drop_root, then the sandbox (sandbox.rs), for good: this process reads what a plugin may and `also`, and writes only in
/// `own`. As drop_root, with one thread running and before a plugin is loaded.
#[cfg(target_os = "linux")]
pub fn sandbox(user: u32, priority: u64, also: &[&Path], own: Option<&Path>) -> Result<(), String> {
    use crate::sandbox;
    let display = std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty());
    let files = sandbox::Files::new(also, own, display).map_err(|e| format!("cannot sandbox plugins: their files: {e}"))?;
    drop_root(user, priority)?;
    sandbox::enter(files, display)
}
/// The sandbox for a helper (the scan helper), which reads `also` and writes nothing: under a root launcher as a user of the
/// helpers' own, never a running worker's.
#[cfg(target_os = "linux")]
pub fn sandbox_helper(also: &[&Path]) -> Result<(), String> {
    sandbox(HELPER_USERS.start + std::process::id() % HELPER_USERS.len() as u32, 0, also, None)
}
#[cfg(not(target_os = "linux"))]
pub fn sandbox_helper(_: &[&Path]) -> Result<(), String> {
    Ok(())
}

/// The part of this process's environment a plugin's process is started with: where things are, the language, the display,
/// Oscairn's own settings. The rest (a session's tokens and sockets, other programs' settings) is not a plugin's.
#[cfg(target_os = "linux")]
pub fn environment() -> impl Iterator<Item = (OsString, OsString)> {
    const NAMES: [&str; 13] =
        ["PATH", "HOME", "TMPDIR", "XDG_DATA_HOME", "LANG", "LANGUAGE", "TZ", "TZDIR", "DISPLAY", "XAUTHORITY", "CLAP_PATH", "LV2_PATH", "RUST_BACKTRACE"];
    const STARTS: [&str; 4] = ["OSCAIRN_", "KICK_", "LC_", "LD_"];
    std::env::vars_os().filter(|(name, _)| {
        let name = name.to_string_lossy();
        NAMES.contains(&&*name) || STARTS.iter().any(|s| name.starts_with(s)) || name.ends_with("SAN_OPTIONS")
    })
}

/// The helper's side on Windows, before it loads anything: this process put in a Job Object of its own, at most `memory`
/// bytes committed in each of its processes, and no error dialog for a crash or a missing DLL. Only this process holds the
/// job, so whatever a plugin started ends with it, however it ends. False when it could not be.
#[cfg(windows)]
pub fn confine(memory: u64) -> bool {
    let mut limits = [0u64; 18]; // JOBOBJECT_EXTENDED_LIMIT_INFORMATION, x64: LimitFlags at byte 16, ProcessMemoryLimit at 112
    limits[2] = 0x2000 | 0x100; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_PROCESS_MEMORY
    limits[14] = memory;
    // SAFETY: a new job (not inherited), our limits and their size (class 9); its handle is left open on purpose, for the
    // process's end to close. SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX.
    unsafe {
        SetErrorMode(0x0001 | 0x0002 | 0x8000);
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return false;
        }
        let confined =
            SetInformationJobObject(job, 9, limits.as_ptr(), size_of_val(&limits) as u32) != 0 && AssignProcessToJobObject(job, GetCurrentProcess()) != 0;
        if !confined {
            CloseHandle(job);
        }
        confined
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Only what a plugin needs of root's data folder stays readable. The files must be root's: elsewhere nothing changes.
    #[cfg(target_os = "linux")]
    #[test]
    fn data_home_guarded() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let top = std::env::temp_dir().join(format!("oscairn-guard-{}", std::process::id()));
        let home = top.join("private/oscairn");
        for d in ["Performances", "Keys", "Plugins/clap", "Libraries/one/Performances", "Libraries/one/Items", ".install-1", "oscairn-worker-1"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        std::fs::write(home.join("settings.json"), "{}").unwrap();
        let mode = |p: &str| std::fs::metadata(top.join(p)).unwrap().mode() & 0o777;
        let set = |p: &str, m: u32| std::fs::set_permissions(top.join(p), std::fs::Permissions::from_mode(m)).unwrap();
        let paths = [
            "private",
            "private/oscairn",
            "private/oscairn/Performances",
            "private/oscairn/Keys",
            "private/oscairn/settings.json",
            "private/oscairn/Libraries/one/Performances",
            "private/oscairn/Plugins",
            "private/oscairn/Libraries/one/Items",
            "private/oscairn/.install-1",
            "private/oscairn/oscairn-worker-1",
        ];
        let before = [0o700, 0o755, 0o755, 0o750, 0o644, 0o755, 0o755, 0o755, 0o755, 0o711];
        paths.iter().zip(before).for_each(|(p, m)| set(p, m));
        guard_data_home(&home);
        let after = if std::fs::metadata(&home).unwrap().uid() == 0 { [0o701, 0o755, 0o700, 0o700, 0o600, 0o700, 0o755, 0o755, 0o755, 0o711] } else { before };
        assert_eq!(paths.map(mode), after);
        std::fs::remove_dir_all(&top).unwrap();
    }
    /// A pipe that always has more, as a helper flooding its stderr can make it.
    #[test]
    fn a_pipe_that_never_empties_is_left_after_its_share() {
        let mut taken = 0;
        let take = |b: &[u8]| {
            taken += b.len();
            assert!(taken <= 1 << 20, "read on without end");
            true
        };
        assert!(drain(&mut std::io::repeat(b'x'), 64 << 10, || true, take));
        assert_eq!(taken, 64 << 10);
    }
    /// What `sandboxed` tries as a plugin would, run by it as a process of its own.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn sandboxed_plugin() {
        use std::os::unix::net::{UnixListener, UnixStream};
        extern "C" {
            fn unshare(flags: c_int) -> c_int;
            fn prlimit(pid: c_int, resource: c_int, new: *const [u64; 2], old: *mut [u64; 2]) -> c_int;
            fn getppid() -> c_int;
        }
        let top = std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).parent().unwrap().to_path_buf();
        let own = top.join("tmp/oscairn-worker-mine/own");
        sandbox(PLUGIN_USERS.start, 0, &[&top.join("home/.also")], Some(&own)).unwrap();
        let mut said = String::new();
        let mut say = |what: &str, ok: bool| said.push_str(&format!("{what}={};", u8::from(ok)));
        for file in FILES {
            say(file.0, std::fs::read(top.join(file.0)).is_ok());
        }
        say("write own", std::fs::write(own.join("a"), "a").and_then(|()| std::fs::rename(own.join("a"), own.join("b"))).is_ok());
        say("write lent", std::fs::write(top.join("tmp/oscairn-worker-mine/x"), "a").is_ok());
        say("write home", std::fs::write(top.join("home/new"), "a").is_ok());
        say("write tmp", std::fs::write(top.join("tmp/new"), "a").is_ok());
        say("write logs", std::fs::write(top.join("logs/new"), "a").is_ok());
        say("write items", std::fs::write(top.join("data/Items/new"), "a").is_ok());
        say("write null", std::fs::write("/dev/null", "a").is_ok());
        say("run", Command::new("/bin/true").status().is_ok_and(|s| s.success()));
        say("thread", std::thread::Builder::new().spawn(|| ()).is_ok_and(|t| t.join().is_ok()));
        say("inet", std::net::UdpSocket::bind("127.0.0.1:0").is_ok());
        say("inet6", std::net::TcpListener::bind("[::1]:0").is_err_and(|e| e.raw_os_error() != Some(97))); // the filter's own refusal
        say("unix", UnixListener::bind(own.join("s")).and_then(|_l| UnixStream::connect(own.join("s"))).is_ok());
        let _ = std::fs::remove_file(own.join("s"));
        say("pair", UnixStream::pair().is_ok());
        let x_server = <std::os::unix::net::SocketAddr as std::os::linux::net::SocketAddrExt>::from_abstract_name(std::env::var("OSCAIRN_TEST_SOCKET").unwrap()).unwrap();
        say("display", UnixStream::connect_addr(&x_server).is_ok());
        // SAFETY: plain calls on this process or its launcher: signal 0, limits read, CLONE_NEWUSER.
        unsafe {
            let launcher = getppid();
            let mut limits = [0u64; 2];
            say("signal self", kill(std::process::id() as c_int, 0) == 0);
            say("signal launcher", kill(launcher, 0) == 0);
            say("signal group", kill(0, 0) == 0);
            say("signal own group", kill(-(std::process::id() as c_int), 0) == 0); // how a worker ends with what it started
            say("limit self", prlimit(0, 7, std::ptr::null(), &mut limits) == 0);
            say("limit launcher", prlimit(launcher, 7, std::ptr::null(), &mut limits) == 0);
            say("launcher memory", std::fs::File::open(format!("/proc/{launcher}/mem")).is_ok());
            say("namespace", unshare(0x1000_0000) == 0);
        }
        println!("said:{said}:");
    }
    /// The files sandboxed_plugin reads, and whether a plugin may.
    #[cfg(target_os = "linux")]
    const FILES: [(&str, bool); 12] = [
        ("home/Samples/a.wav", true),
        ("home/.ssh/id", false),
        ("home/.clap/a.clap", true),
        ("home/.also/a", true),
        ("data/Performances/one/performance.json", false),
        ("data/settings.json", false),
        ("data/Items/a", true),
        ("data/Libraries/one/Performances/a", false),
        ("data/Libraries/one/Items/a", true),
        ("tmp/shared", true),
        ("tmp/oscairn-worker-other/own/a", false),
        ("tmp/oscairn-worker-mine/lent", true),
    ];
    /// A plugin's process in the sandbox reads and writes what is its own, reaches no network, and does nothing to its
    /// launcher, which on a desktop is of the same user; what a plugin needs still works.
    #[cfg(target_os = "linux")]
    #[test]
    fn sandboxed() {
        use std::os::unix::fs::PermissionsExt;
        let top = std::env::temp_dir().canonicalize().unwrap().join(format!("oscairn-sandbox-{}", std::process::id()));
        for (file, _) in FILES {
            std::fs::create_dir_all(top.join(file).parent().unwrap()).unwrap();
            std::fs::write(top.join(file), "a").unwrap();
        }
        let own = top.join("tmp/oscairn-worker-mine/own");
        std::fs::create_dir(&own).unwrap();
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o777)).unwrap(); // as root, another user's
        std::fs::create_dir(top.join("logs")).unwrap();
        std::fs::set_permissions(top.join("logs"), std::fs::Permissions::from_mode(0o777)).unwrap();
        std::os::unix::fs::symlink(top.join("home/.ssh"), top.join("home/link")).unwrap();
        // As an X server listens, in the abstract name space libxcb asks first.
        let name = format!("oscairn-sandbox-{}", std::process::id());
        let address = <std::os::unix::net::SocketAddr as std::os::linux::net::SocketAddrExt>::from_abstract_name(&name).unwrap();
        let _x_server = std::os::unix::net::UnixListener::bind_addr(&address).unwrap();
        let run = |display: bool| {
            let mut c = Command::new(std::env::current_exe().unwrap());
            c.args(["isolated::tests::sandboxed_plugin", "--exact", "--ignored", "--nocapture"]).env_remove("DISPLAY").env_remove("CLAP_PATH");
            c.env("HOME", top.join("home")).env("OSCAIRN_DATA_HOME", top.join("data")).env("TMPDIR", top.join("tmp"));
            std::os::unix::process::CommandExt::process_group(&mut c, 0); // as a worker leads its own
            c.env("OSCAIRN_PLUGIN_WRITES", top.join("logs")).env("OSCAIRN_TEST_SOCKET", &name);
            if display {
                c.env("DISPLAY", ":0");
            }
            let out = c.output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let said = text.split("said:").nth(1).and_then(|s| s.split(':').next()).map(str::to_owned);
            said.unwrap_or_else(|| panic!("{text}{}", String::from_utf8_lossy(&out.stderr)))
        };
        let no_landlock = !matches!(crate::sandbox::Files::new(&[], None, true), Ok(Some(_)));
        if no_landlock {
            crate::eprintln!("this kernel has no Landlock: files not checked");
        }
        let said = run(true);
        let calls = [
            ("write own", true),
            ("write lent", false),
            ("write home", false),
            ("write tmp", false),
            ("write logs", true),
            ("write items", false),
            ("write null", true),
            ("run", true),
            ("thread", true),
            ("inet", false),
            ("inet6", false),
            ("unix", true),
            ("pair", true),
            ("display", true),
            ("signal self", true),
            ("signal launcher", false),
            ("signal group", false),
            ("signal own group", true),
            ("limit self", true),
            ("limit launcher", false),
            ("launcher memory", false),
            ("namespace", false),
        ];
        for (what, may) in FILES.into_iter().chain(calls) {
            let of_files = what.contains('/') || what.starts_with("write") || what == "launcher memory";
            let as_said = said.contains(&format!("{what}={};", u8::from(may)));
            assert!(as_said || of_files && no_landlock, "{what}, wanted {may}: {said}");
        }
        let said = run(false);
        assert!(said.contains("unix=0;") && said.contains("pair=1;"), "no display, no sockets: {said}");
        std::fs::remove_dir_all(&top).unwrap();
    }
    #[cfg(windows)]
    fn cmd(script: &str, timeout_ms: u64, max_output: usize) -> Isolated {
        let arguments = ["cmd", "/c", script].map(String::from);
        run_isolated(&arguments, Duration::from_millis(timeout_ms), max_output, None, 0, None)
    }
    #[test]
    #[cfg(windows)]
    fn a_helper_ends_in_each_way_on_windows() {
        let run = cmd("echo out& echo one>&2& echo two>&2", 20_000, 100);
        assert_eq!((run.outcome, run.output.as_slice(), run.stderr_tail.as_str()), (Outcome::Exited, &b"out\r\n"[..], "one  two"));
        assert_eq!(cmd("exit 3", 20_000, 100).outcome, Outcome::Failed);
        assert_eq!(cmd("for /L %i in (0,0,1) do @echo yyyyyyyyyyyyyyyyyyyyyyyyyyyy", 20_000, 1000).outcome, Outcome::Oversized);
        let start = Instant::now();
        assert_eq!(cmd("pause", 300, 1000).outcome, Outcome::TimedOut); // it waits on stdin, which stays open
        assert!(start.elapsed() < Duration::from_secs(10));
        let arguments = ["cmd", "/c", "pause"].map(String::from);
        let heavy = |_: u32| 1 << 30;
        assert_eq!(run_isolated(&arguments, Duration::from_secs(20), 1000, None, 1 << 20, Some(&heavy)).outcome, Outcome::OverMemory);
        let canceled = AtomicBool::new(true);
        assert_eq!(run_isolated(&arguments, Duration::from_secs(20), 1000, Some(&canceled), 0, None).outcome, Outcome::Canceled);
        assert_eq!(run_isolated(&["C:/nonexistent/helper".into()], Duration::from_secs(1), 100, None, 0, None).outcome, Outcome::NoLaunch);
    }
    /// The helper's side of a_confined_helper_takes_what_it_started_with_it, run by it as a process of its own.
    #[test]
    #[ignore]
    #[cfg(windows)]
    fn confined_helper() {
        watch_parent_pipe();
        assert!(confine(256 << 20));
        assert!(Vec::<u8>::new().try_reserve_exact(1 << 30).is_err(), "no more than its limit");
        let mut started =
            Command::new("ping").args(["-n", "60", "127.0.0.1"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        println!("started={};", started.id());
        let _ = started.wait();
    }
    #[test]
    #[cfg(windows)]
    fn a_confined_helper_takes_what_it_started_with_it() {
        extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Raw;
            fn WaitForSingleObject(handle: Raw, milliseconds: u32) -> u32;
        }
        let program = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        let arguments = [program.as_str(), "isolated::tests::confined_helper", "--exact", "--ignored", "--nocapture"].map(String::from);
        let run = run_isolated(&arguments, Duration::from_secs(8), 4096, None, 0, None);
        let output = String::from_utf8_lossy(&run.output);
        assert_eq!(run.outcome, Outcome::TimedOut, "{output} {}", run.stderr_tail);
        let pid: u32 = output.split_once("started=").and_then(|(_, rest)| rest.split_once(';')).expect("its pid").0.parse().unwrap();
        // SAFETY: plain calls; SYNCHRONIZE. No such process, or one that has ended.
        unsafe {
            let started = OpenProcess(0x0010_0000, 0, pid);
            assert!(started.is_null() || WaitForSingleObject(started, 5000) == 0, "what it started has ended");
        }
    }
    #[cfg(unix)]
    fn sh(script: &str, timeout_ms: u64, max_output: usize) -> Isolated {
        let arguments = ["/bin/sh", "-c", script].map(String::from);
        run_isolated(&arguments, Duration::from_millis(timeout_ms), max_output, None, 0, None)
    }
    #[test]
    #[cfg(unix)]
    fn exited_with_output_and_errors() {
        let run = sh("printf out; printf 'one\\ntwo\\n' >&2", 5000, 100);
        assert_eq!((run.outcome, run.output.as_slice(), run.stderr_tail.as_str()), (Outcome::Exited, &b"out"[..], "one two"));
        assert_eq!(sh("exit 3", 5000, 100).outcome, Outcome::Failed);
    }
    #[test]
    #[cfg(unix)]
    fn stopped_by_time_size_memory_or_request() {
        let start = Instant::now();
        assert_eq!(sh("sleep 5 & wait", 100, 100).outcome, Outcome::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(3), "the group killed, its child too");
        assert_eq!(sh("yes", 5000, 1000).outcome, Outcome::Oversized);
        let arguments = ["/bin/sh", "-c", "sleep 5"].map(String::from);
        let heavy = |_: u32| 1 << 30;
        assert_eq!(run_isolated(&arguments, Duration::from_secs(5), 100, None, 1 << 20, Some(&heavy)).outcome, Outcome::OverMemory);
        let canceled = AtomicBool::new(true);
        assert_eq!(run_isolated(&arguments, Duration::from_secs(5), 100, Some(&canceled), 0, None).outcome, Outcome::Canceled);
        assert_eq!(run_isolated(&["/nonexistent/helper".into()], Duration::from_secs(1), 100, None, 0, None).outcome, Outcome::NoLaunch);
    }
}
