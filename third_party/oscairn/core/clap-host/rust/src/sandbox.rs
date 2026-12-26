// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Linux sandbox of a process that runs plugins (a worker, the scan helper), which it puts on itself before it loads one
//! (#648): a view of the file system (Landlock) and a system-call filter (seccomp). Both hold for every thread and process
//! started later, and neither can be taken off. What a kernel lacks is left out and said; anything else that fails is an error.
use crate::isolated::{data_home, SHARED};
use std::ffi::{c_int, c_long, c_ulong};
use std::io::{Error, ErrorKind};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn prctl(option: c_int, ...) -> c_int;
}

// ---- Files (Landlock) ----

// linux/landlock.h's LANDLOCK_ACCESS_FS_*.
const READ: u64 = 1 | 1 << 2 | 1 << 3; // EXECUTE, READ_FILE, READ_DIR
const MAKE_DEVICES: u64 = 1 << 6 | 1 << 11; // MAKE_CHAR, MAKE_BLOCK
const OF_A_FILE: u64 = 1 | 1 << 1 | 1 << 2 | 1 << 14 | 1 << 15; // EXECUTE, WRITE_FILE, READ_FILE, TRUNCATE, IOCTL_DEV

/// The files this process may reach once `enter` puts it on: made while it still has its launcher's rights.
pub struct Files {
    rules: OwnedFd,
    all: u64, // the accesses this kernel can refuse
}
impl Files {
    /// What the user may read, less what is not a plugin's: hidden entries of the home folder (keys, browsers, other
    /// programs' settings), Oscairn's data folder but for SHARED, other workers' folders, devices. `also` stays readable
    /// wherever it is, and `own`, a worker's folder, may be written, as may the folders OSCAIRN_PLUGIN_WRITES lists; nothing else may. None: the kernel has no Landlock.
    /// shortcut: the folders are read once, so an entry made later at the top of the home, temporary or root folder, or a
    /// library installed later, is closed to a plugin already running; start its worker again if one must see it.
    pub fn new(also: &[&Path], own: Option<&Path>, display: bool) -> std::io::Result<Option<Files>> {
        // SAFETY: landlock_create_ruleset(NULL, 0, LANDLOCK_CREATE_RULESET_VERSION).
        let version = unsafe { syscall(444, std::ptr::null::<u8>(), 0usize, 1u32) };
        let all: u64 = match version {
            ..=0 => return Ok(None), // not built in, or off at boot
            1 => (1 << 13) - 1,
            2 => (1 << 14) - 1,
            3 | 4 => (1 << 15) - 1,
            _ => (1 << 16) - 1,
        };
        // Other processes' abstract sockets, and signals to them. With a display the sockets stay: libxcb asks for the X
        // server's abstract one first and gives up when that is refused, so no plugin would have a window.
        let scope: u64 = if version >= 6 { 2 | u64::from(!display) } else { 0 };
        let attributes = [all, 0, scope];
        // SAFETY: our landlock_ruleset_attr: accesses to files, to the network, and the scope.
        let rules = unsafe { syscall(444, attributes.as_ptr(), size_of_val(&attributes), 0u32) };
        if rules < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: a new descriptor, ours.
        let files = Files { rules: unsafe { OwnedFd::from_raw_fd(rules as c_int) }, all };

        let real = |p: PathBuf| p.canonicalize().ok();
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from).and_then(real);
        let (data, temporary) = (data_home().and_then(real), real(std::env::temp_dir()));
        let shut = |p: &Path| {
            let inside = |folder: &Option<PathBuf>, start: &str| {
                folder.as_deref() == p.parent() && p.file_name().is_some_and(|n| n.as_encoded_bytes().starts_with(start.as_bytes()))
            };
            data.as_deref() == Some(p) || p == Path::new("/dev") || p == Path::new("/run/user") || inside(&home, ".") || inside(&temporary, "oscairn-worker-")
        };
        let walls: Vec<&Path> = [&home, &temporary, &data].into_iter().flatten().map(|p| p.as_path()).chain([Path::new("/run/user")]).collect();
        files.allow_around(Path::new("/"), &walls, &shut)?;

        let mut open: Vec<PathBuf> = also.iter().map(|p| p.to_path_buf()).collect();
        open.extend(crate::plugin_discovery::plugin_search_paths());
        open.extend(std::env::var_os("XAUTHORITY").map(PathBuf::from).or_else(|| Some(home?.join(".Xauthority")))); // a plugin's window
        if let Some(data) = data {
            for name in SHARED.iter().filter(|n| **n != "Libraries") {
                // Made now if it is not there: a rule needs the folder, and the engine may fill it while a plugin runs.
                let _ = std::fs::create_dir(data.join(name));
                open.push(data.join(name));
            }
            for library in std::fs::read_dir(data.join("Libraries")).into_iter().flatten().flatten() {
                open.extend(SHARED.map(|name| library.path().join(name)));
            }
        }
        for path in open {
            files.allow(&path, READ, true)?;
        }
        for device in ["null", "zero", "full", "random", "urandom", "dri"] {
            files.allow(&Path::new("/dev").join(device), !MAKE_DEVICES, true)?;
        }
        for folder in std::env::var_os("OSCAIRN_PLUGIN_WRITES").iter().flat_map(std::env::split_paths) {
            files.allow(&folder, !MAKE_DEVICES, true)?; // a plugin developer's, or a test's
        }
        if let Some(own) = own {
            files.allow(own.parent().unwrap_or(own), READ, true)?; // the states the engine lends it lie beside it
            files.allow(own, !MAKE_DEVICES, true)?;
        }
        Ok(Some(files))
    }
    /// `folder` readable but for what `shut` names: an entry that leads to one of `walls` is looked into, not opened whole.
    fn allow_around(&self, folder: &Path, walls: &[&Path], shut: &dyn Fn(&Path) -> bool) -> std::io::Result<()> {
        let mut entries: std::collections::BTreeSet<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).collect();
        // The way on, where the folder may be passed but not listed.
        entries.extend(walls.iter().filter_map(|w| Some(folder.join(w.strip_prefix(folder).ok()?.components().next()?))));
        for path in entries.iter().filter(|p| !shut(p)) {
            if walls.iter().any(|w| w.starts_with(path)) {
                self.allow_around(path, walls, shut)?;
            } else {
                self.allow(path, READ, false)?; // a link's target is opened, or not, where it is
            }
        }
        Ok(())
    }
    /// `access` to `path` and what is beneath it; nothing when it is not there or out of reach.
    fn allow(&self, path: &Path, access: u64, follow: bool) -> std::io::Result<()> {
        #[cfg(target_arch = "aarch64")]
        const O_NOFOLLOW: c_int = 0o100000;
        #[cfg(not(target_arch = "aarch64"))]
        const O_NOFOLLOW: c_int = 0o400000;
        const O_PATH: c_int = 0o10000000;
        let Ok(file) = std::fs::OpenOptions::new().read(true).custom_flags(O_PATH | if follow { 0 } else { O_NOFOLLOW }).open(path) else { return Ok(()) };
        let kind = file.metadata()?.file_type();
        if kind.is_symlink() {
            return Ok(());
        }
        #[repr(C, packed)]
        struct Beneath {
            access: u64,
            parent: c_int,
        }
        let rule = Beneath { access: access & self.all & if kind.is_dir() { !0 } else { OF_A_FILE }, parent: file.as_raw_fd() };
        // SAFETY: landlock_add_rule with our landlock_path_beneath_attr (LANDLOCK_RULE_PATH_BENEATH).
        if unsafe { syscall(445, self.rules.as_raw_fd(), 1 as c_int, &rule as *const Beneath, 0u32) } != 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }
}

// ---- System calls (seccomp) ----

#[cfg(target_arch = "x86_64")]
mod number {
    pub const ARCHITECTURE: u32 = 0xc000_003e;
    pub const CLONE: u32 = 56;
    pub const IOCTL: u32 = 16;
    pub const KILL: u32 = 62;
    pub const PRLIMIT: u32 = 302;
    pub const SECCOMP: std::ffi::c_long = 317;
    pub const SIGQUEUE: [u32; 2] = [129, 297]; // rt_sigqueueinfo, rt_tgsigqueueinfo
    pub const SOCKET: u32 = 41;
    pub const TGKILL: u32 = 234;
    #[rustfmt::skip]
    pub const REFUSED: &[u32] = &[
        101, 310, 311, 312, // ptrace, process_vm_readv, process_vm_writev, kcmp
        298, 321, 323, 250, 248, 249, // perf_event_open, bpf, userfaultfd, keyctl, add_key, request_key
        165, 166, 155, 161, 272, 308, 304, // mount, umount2, pivot_root, chroot, unshare, setns, open_by_handle_at
        175, 313, 176, 246, 320, 169, 167, 168, // init_module, finit_module, delete_module, kexec_load, kexec_file_load, reboot, swapon, swapoff
        164, 227, 305, 163, 179, 103, 300, // settimeofday, clock_settime, clock_adjtime, acct, quotactl, syslog, fanotify_init
        200, 172, 173, // tkill, iopl, ioperm
    ];
}
#[cfg(target_arch = "aarch64")]
mod number {
    pub const ARCHITECTURE: u32 = 0xc000_00b7;
    pub const CLONE: u32 = 220;
    pub const IOCTL: u32 = 29;
    pub const KILL: u32 = 129;
    pub const PRLIMIT: u32 = 261;
    pub const SECCOMP: std::ffi::c_long = 277;
    pub const SIGQUEUE: [u32; 2] = [138, 240]; // rt_sigqueueinfo, rt_tgsigqueueinfo
    pub const SOCKET: u32 = 198;
    pub const TGKILL: u32 = 131;
    #[rustfmt::skip]
    pub const REFUSED: &[u32] = &[
        117, 270, 271, 272, // ptrace, process_vm_readv, process_vm_writev, kcmp
        241, 280, 282, 219, 217, 218, // perf_event_open, bpf, userfaultfd, keyctl, add_key, request_key
        40, 39, 41, 51, 97, 268, 265, // mount, umount2, pivot_root, chroot, unshare, setns, open_by_handle_at
        105, 273, 106, 104, 294, 142, 224, 225, // init_module, finit_module, delete_module, kexec_load, kexec_file_load, reboot, swapon, swapoff
        170, 112, 266, 89, 60, 116, 262, // settimeofday, clock_settime, clock_adjtime, acct, quotactl, syslog, fanotify_init
        130, // tkill
    ];
}
/// The same on both: pidfd_send_signal, io_uring_setup, _enter and _register (a socket without socket()), open_tree,
/// move_mount, fsopen, fsconfig, fsmount, fspick, pidfd_getfd, process_madvise, mount_setattr.
const REFUSED: [u32; 13] = [424, 425, 426, 427, 428, 429, 430, 431, 432, 433, 438, 440, 442];
const CLONE3: u32 = 435;
/// clone's flags for namespaces of its own, a user namespace's capabilities with them: CLONE_NEWTIME's bit is a signal's here.
const NAMESPACES: u32 = 0x0002_0000 | 0x0200_0000 | 0x0400_0000 | 0x0800_0000 | 0x1000_0000 | 0x2000_0000 | 0x4000_0000;
const EPERM: u32 = 1;
const ENOSYS: u32 = 38;
const EAFNOSUPPORT: u32 = 97;

/// linux/filter.h's sock_filter.
#[repr(C)]
#[derive(Clone, Copy)]
struct Step {
    code: u16,
    yes: u8,
    no: u8,
    k: u32,
}
const ALLOW: Step = Step { code: 0x06, yes: 0, no: 0, k: 0x7fff_0000 };
const fn refuse(errno: u32) -> Step {
    Step { code: 0x06, yes: 0, no: 0, k: 0x0005_0000 | errno }
}
const fn load(at: u32) -> Step {
    Step { code: 0x20, yes: 0, no: 0, k: at }
}
const fn equal(k: u32, yes: u8, no: u8) -> Step {
    Step { code: 0x15, yes, no, k }
}
/// A system call's argument, its low half: all of it for the int arguments looked at here (little endian).
const fn argument(i: u32) -> Step {
    load(16 + 8 * i)
}

/// What a plugin may ask of the kernel: all but what reaches other processes, the network, mounts or the running system.
/// Sockets are the local kind alone, for X11, and with no `display` there are none. Signals go to this process, `pid`, and
/// the group it leads only, so not to the engine, which on a desktop is the same user's.
fn filter(pid: u32, display: bool) -> Vec<Step> {
    use number::*;
    let mut f = vec![load(4), equal(ARCHITECTURE, 1, 0), refuse(EPERM), load(0)];
    if cfg!(target_arch = "x86_64") {
        // The x32 calls, the same ones by other numbers.
        f.extend([Step { code: 0x35, yes: 0, no: 1, k: 0x4000_0000 }, refuse(EPERM)]);
    }
    // Each rule returns, or leaves the call's number loaded for the next.
    for n in number::REFUSED.iter().chain(&self::REFUSED) {
        f.extend([equal(*n, 0, 1), refuse(EPERM)]);
    }
    f.extend([equal(CLONE3, 0, 1), refuse(ENOSYS)]); // its flags are out of a filter's sight: glibc then calls clone
    f.extend([equal(CLONE, 0, 4), argument(0), Step { code: 0x45, yes: 0, no: 1, k: NAMESPACES }, refuse(EPERM), ALLOW]);
    // Its own process group too, by number: how a worker ends with what its plugins started (sys::end_group).
    f.extend([equal(KILL, 0, 5), argument(0), equal(pid, 2, 0), equal(pid.wrapping_neg(), 1, 0), refuse(EPERM), ALLOW]);
    for n in [TGKILL, SIGQUEUE[0], SIGQUEUE[1]] {
        f.extend([equal(n, 0, 4), argument(0), equal(pid, 1, 0), refuse(EPERM), ALLOW]);
    }
    f.extend([equal(PRLIMIT, 0, 5), argument(0), equal(pid, 2, 0), equal(0, 1, 0), refuse(EPERM), ALLOW]);
    // TIOCSTI and TIOCLINUX type into the terminal the engine may be run from.
    f.extend([equal(IOCTL, 0, 5), argument(1), equal(0x5412, 1, 0), equal(0x541c, 0, 1), refuse(EPERM), ALLOW]);
    if display {
        // AF_UNIX alone.
        f.extend([equal(SOCKET, 0, 4), argument(0), equal(1, 1, 0), refuse(EAFNOSUPPORT), ALLOW]);
    } else {
        f.extend([equal(SOCKET, 0, 1), refuse(EAFNOSUPPORT)]);
    }
    f.push(ALLOW);
    f
}

/// Puts this process, one thread running, in the sandbox for good.
pub fn enter(files: Option<Files>, display: bool) -> Result<(), String> {
    let failed = |what: &str| format!("cannot sandbox plugins: {what}: {}", Error::last_os_error());
    let none: c_ulong = 0;
    // SAFETY: PR_SET_NO_NEW_PRIVS, which both need of a process that is not root's.
    if unsafe { prctl(38, 1 as c_ulong, none, none, none) } != 0 {
        return Err(failed("no_new_privs"));
    }
    match files {
        // SAFETY: landlock_restrict_self with our rules.
        Some(files) if unsafe { syscall(446, files.rules.as_raw_fd(), 0u32) } != 0 => return Err(failed("its files")),
        Some(_) => {}
        None => eprintln!("oscairn: this kernel has no Landlock: plugins see every file their user may read"),
    }
    #[repr(C)]
    struct Program {
        length: u16,
        steps: *const Step,
    }
    let steps = filter(std::process::id(), display);
    let program = Program { length: steps.len() as u16, steps: steps.as_ptr() };
    // SECCOMP_SET_MODE_FILTER with SECCOMP_FILTER_FLAG_SPEC_ALLOW: older kernels else slow a filtered process's every load
    // (the speculative store bypass), its audio thread's too.
    // SAFETY: our program, which the kernel copies.
    if unsafe { syscall(number::SECCOMP, 1u32, 4u32, &program as *const Program) } != 0 {
        let e = Error::last_os_error();
        if !matches!(e.kind(), ErrorKind::Unsupported | ErrorKind::InvalidInput) {
            return Err(failed("its system calls"));
        }
        eprintln!("oscairn: this kernel has no system-call filter: plugins may make any call ({e})");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    /// What the filter answers to a call, as the kernel runs it: 0 allowed, else the error.
    fn answer(steps: &[Step], architecture: u32, call: u32, arguments: [u64; 2]) -> u32 {
        let (mut at, mut loaded) = (0, 0u32);
        loop {
            let s = steps[at];
            let jump = |yes: bool| usize::from(if yes { s.yes } else { s.no });
            at += 1 + match s.code {
                0x20 => {
                    loaded = match s.k {
                        0 => call,
                        4 => architecture,
                        16 => arguments[0] as u32,
                        24 => arguments[1] as u32,
                        other => panic!("loads {other}"),
                    };
                    0
                }
                0x15 => jump(loaded == s.k),
                0x35 => jump(loaded >= s.k),
                0x45 => jump(loaded & s.k != 0),
                0x06 if s.k == 0x7fff_0000 => return 0,
                0x06 => return s.k & 0xffff,
                other => panic!("step {other:#x}"),
            };
        }
    }
    /// Each rule by itself: a container's own filter, or Landlock, refuses some of these before this one is asked.
    #[test]
    fn the_filter_refuses_what_it_names() {
        use number::*;
        let filters = [filter(77, true), filter(77, false)];
        let both = |call: u32, first: u64, second: u64| {
            let [with, without] = [0, 1].map(|i| answer(&filters[i], ARCHITECTURE, call, [first, second]));
            assert_eq!(with, without, "call {call}");
            with
        };
        for call in number::REFUSED.iter().chain(&super::REFUSED) {
            assert_eq!(both(*call, 0, 0), EPERM, "call {call}");
        }
        assert_eq!(both(CLONE3, 0, 0), ENOSYS);
        assert_eq!((both(CLONE, 0x3d_0f00, 0), both(CLONE, 0x1000_0011, 0), both(CLONE, 0x4000_0011, 0)), (0, EPERM, EPERM), "threads, not namespaces");
        for call in [KILL, TGKILL, SIGQUEUE[0], SIGQUEUE[1]] {
            assert_eq!([77, 0, 78, u64::from(u32::MAX)].map(|pid| both(call, pid, 0)), [0, EPERM, EPERM, EPERM], "call {call}: to itself alone");
        }
        let group = |pid: i32| u64::from(pid.unsigned_abs().wrapping_neg());
        assert_eq!([group(77), group(78), group(1)].map(|pid| both(KILL, pid, 0)), [0, EPERM, EPERM], "to its own group");
        assert_eq!(both(TGKILL, group(77), 0), EPERM);
        assert_eq!([77, 0, 78].map(|pid| both(PRLIMIT, pid, 0)), [0, 0, EPERM]);
        assert_eq!([0x5401, 0x5412, 0x541c].map(|request| both(IOCTL, 0, request)), [0, EPERM, EPERM]);
        let sockets = |i: usize| [1, 2, 10, 16].map(|domain| answer(&filters[i], ARCHITECTURE, SOCKET, [domain, 0]));
        assert_eq!(sockets(0), [0, EAFNOSUPPORT, EAFNOSUPPORT, EAFNOSUPPORT], "with a display, local ones");
        assert_eq!(sockets(1), [EAFNOSUPPORT; 4], "none without");
        assert_eq!(both(number::SECCOMP as u32, 0, 0), 0, "a stricter filter may follow");
        assert_eq!(answer(&filters[0], ARCHITECTURE ^ 1, 9999, [0, 0]), EPERM, "a 32-bit program's calls have other numbers");
        #[cfg(target_arch = "x86_64")]
        assert_eq!(both(0x4000_0000 | SOCKET, 1, 0), EPERM, "x32");
    }
}
