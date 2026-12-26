// SPDX-License-Identifier: AGPL-3.0-or-later
// RFC 0004 step 1 through a plugin, as core/hardware/tests/plugin.cpp ran it: the hardware fixture renders on the simulated
// accelerator when the profile declares it and on its CPU path otherwise, with the same output; two plugins cannot both
// hold its exclusive region; a failure while playing falls back to the CPU path without a gap when CPU time was reserved
// for it, and is reported, silent, when not; a late job is rendered on the CPU; offline rendering uses the CPU path; the
// host releases what an unloaded plugin held. The service is the Rust one (core/hardware/rust) behind the CLAP host's
// table (hardware_service.rs), the plugin is built by CMake (OSCAIRN_TEST_HARDWARE, which ctest sets), the host is
// the Rust one through its C functions, as the engine loads a plugin.
#![cfg(unix)]

use oscairn_clap_host::hardware_service::table;
use oscairn_clap_host::services::set_hardware;
use oscairn_clap_host::{eprintln, *};
use oscairn_hardware_timeline::capabilities::{from_profile, Accelerator, Capabilities};
use oscairn_hardware_timeline::service::*;
use std::ffi::{c_char, c_int, c_void, CString};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;

const BLOCKS: usize = 400;
const FRAMES: usize = 128;
const SIM_ABI: &str = "oscairn.sim/1";
const SINE_OP: &str = "oscairn.sim.sine/1";
const ID: &str = "org.oscairn.test.hardware";
/// The tolerance between the accelerator and the CPU path (RFC 0004: equivalent backends match within a stated tolerance).
const TOLERANCE: f64 = 1e-6;

extern "C" {
    fn rust_clap_error(kind: *mut c_int) -> *const c_char;
    fn rust_clap_new(path: *const c_char, id: *const c_char, rate: f64, frames: u32, offline: bool, memory_room: u64) -> *mut c_void;
    fn rust_clap_free(host: *mut c_void);
}

/// The simulated accelerator's driver (oscairn.sim/1): jobs at or after `fail_from` fail, the accelerator with them; jobs in
/// `[late_from, late_until)` miss their deadline; the sine operation renders `gain * sin(phase + i * increment)`.
struct SimulatedDriver {
    fail_from: AtomicI64,
    late_from: AtomicI64,
    late_until: AtomicI64,
    jobs: AtomicU64,
}

impl SimulatedDriver {
    fn new() -> Arc<Self> {
        Arc::new(SimulatedDriver { fail_from: AtomicI64::new(i64::MAX), late_from: AtomicI64::new(i64::MAX), late_until: AtomicI64::new(i64::MAX), jobs: AtomicU64::new(0) })
    }
}

struct SimDriver(Arc<SimulatedDriver>);

impl Driver for SimDriver {
    fn abi(&self) -> String {
        SIM_ABI.into()
    }
    fn open(&mut self, a: &Accelerator) -> String {
        if a.firmware.id == "oscairn.sim" {
            String::new()
        } else {
            "firmware oscairn.sim is not installed".into()
        }
    }
    fn run(&self, operation: &str, time: i64, frames: u32, input: &[u8], output: &mut [u8], output_bytes: &mut u32) -> i32 {
        let d = &self.0;
        d.jobs.fetch_add(1, Ordering::SeqCst);
        if time >= d.fail_from.load(Ordering::SeqCst) {
            return OSCAIRN_HARDWARE_FAILED;
        }
        if time >= d.late_from.load(Ordering::SeqCst) && time < d.late_until.load(Ordering::SeqCst) {
            return OSCAIRN_HARDWARE_LATE;
        }
        if operation != SINE_OP || input.len() != 24 || *output_bytes < frames.wrapping_mul(4) {
            return OSCAIRN_HARDWARE_INVALID;
        }
        let phase = f64::from_ne_bytes(input[0..8].try_into().unwrap());
        let increment = f64::from_ne_bytes(input[8..16].try_into().unwrap());
        let gain = f32::from_ne_bytes(input[16..20].try_into().unwrap());
        for i in 0..frames as usize {
            let v = (f64::from(gain) * (phase + i as f64 * increment).sin()) as f32;
            output[i * 4..i * 4 + 4].copy_from_slice(&v.to_ne_bytes());
        }
        *output_bytes = frames * 4;
        OSCAIRN_HARDWARE_OK
    }
}

/// A service held for the process's rest (the host takes it `'static`), with its table set as the process's accelerators.
fn install(capabilities: Capabilities, sim: Option<&Arc<SimulatedDriver>>, cpu_fallback_us: u32) -> &'static Service {
    let drivers: Vec<Box<dyn Driver>> = sim.map(|d| Box::new(SimDriver(Arc::clone(d))) as Box<dyn Driver>).into_iter().collect();
    let service: &'static Service = Box::leak(Box::new(Service::new(capabilities, drivers, cpu_fallback_us)));
    let kept: &'static _ = Box::leak(Box::new(table(service)));
    // SAFETY: the table is leaked, so it outlives every plugin; the service it points to is 'static.
    unsafe { set_hardware(kept) };
    service
}

/// No accelerators for plugins at all: until the next `install`.
fn uninstall() {
    // SAFETY: null clears the table.
    unsafe { set_hardware(std::ptr::null()) };
}

/// The fixture as the engine loads a plugin: rate 48000, 128 frames at most; `Err` with the host's text when it does not load.
fn load(offline: bool) -> Result<*mut c_void, String> {
    let path = CString::new(std::env::var("OSCAIRN_TEST_HARDWARE").expect("OSCAIRN_TEST_HARDWARE, which ctest sets")).unwrap();
    let id = CString::new(ID).unwrap();
    // SAFETY: NUL-terminated strings.
    let host = unsafe { rust_clap_new(path.as_ptr(), id.as_ptr(), 48000.0, FRAMES as u32, offline, 0) };
    if host.is_null() {
        // SAFETY: the host's error text, which lives in this thread's slot until its next failure.
        return Err(unsafe { std::ffi::CStr::from_ptr(rust_clap_error(std::ptr::null_mut())) }.to_string_lossy().into_owned());
    }
    Ok(host)
}

/// Renders the fixture for `BLOCKS` x `FRAMES`, left channel; the right must equal it. Empty when it fails.
fn render_host(host: *mut c_void) -> Vec<f32> {
    let mut out = vec![0f32; BLOCKS * FRAMES];
    let mut right = vec![0f32; FRAMES];
    for b in 0..BLOCKS {
        let left = &mut out[b * FRAMES..(b + 1) * FRAMES];
        let channels = [left.as_mut_ptr(), right.as_mut_ptr()];
        // SAFETY: a live host on this thread; two output channels of FRAMES floats; no inputs, events or transport.
        let played = unsafe { rust_clap_process(host.cast(), std::ptr::null(), 0, channels.as_ptr(), 2, FRAMES as u32, std::ptr::null(), 0, std::ptr::null()) };
        if !played {
            println!("process failed");
            return Vec::new();
        }
        if left != right.as_slice() {
            println!("the channels differ");
            return Vec::new();
        }
    }
    out
}

fn render(offline: bool) -> Vec<f32> {
    match load(offline) {
        Ok(host) => {
            let out = render_host(host);
            // SAFETY: the host just loaded, freed once.
            unsafe { rust_clap_free(host) };
            out
        }
        Err(e) => {
            println!("load failed: {e}");
            Vec::new()
        }
    }
}

fn difference(a: &[f32], b: &[f32], from: usize, to: usize) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return f64::INFINITY;
    }
    (from..to.min(a.len())).map(|i| f64::from((a[i] - b[i]).abs())).fold(0.0, f64::max)
}

fn distance(a: &[f32], b: &[f32]) -> f64 {
    difference(a, b, 0, usize::MAX)
}

/// The longest run of exact zeros: a dropout shows as one (a sine at 440 Hz never has two in a row).
fn silence(a: &[f32]) -> usize {
    let (mut run, mut longest) = (0, 0);
    for &x in a {
        run = if x == 0.0 { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    longest
}

#[test]
fn the_fixture_renders_on_the_accelerator_or_its_cpu_path() {
    if std::env::var_os("OSCAIRN_TEST_HARDWARE").is_none() {
        eprintln!("skipped: OSCAIRN_TEST_HARDWARE names the fixture (ctest hardware-plugin-rust sets it)");
        return;
    }
    let profile = from_profile(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../hardware/tests/simulated-profile.json")).expect("the simulated profile"))
        .expect("the profile parses");
    let mut failures = Vec::new();
    let mut expect = |ok: bool, what: String| {
        println!("{}: {what}", if ok { "ok" } else { "FAIL" });
        if !ok {
            failures.push(what);
        }
    };

    // The CPU path: no service at all, then the CPU-only service.
    uninstall();
    let reference = render(false);
    expect(reference.len() == BLOCKS * FRAMES && silence(&reference) < 2, "the CPU path renders a sine (no service)".into());
    install(Capabilities::default(), None, 0);
    expect(distance(&render(false), &reference) == 0.0, "the CPU-only service: the same output, bit for bit".into());

    // The profile declares the simulated accelerator and the build has its service.
    {
        let sim = SimulatedDriver::new();
        let s = install(profile.clone(), Some(&sim), 100);
        let host = load(false);
        expect(host.is_ok(), "the fixture loads with the simulated accelerator".into());
        let host = host.expect("the fixture loads");
        expect(
            s.json().contains(r#""reserved":{"voices":1,"parts":0,"memory":4096,"regions":["osc"]}"#) && s.json().contains(r#""cpuFallback":{"micros":100,"reserved":20}"#),
            "it reserved a voice, 4 KiB, the region and 20 us of CPU fallback when it activated".into(),
        );
        let out = render_host(host);
        let d = distance(&out, &reference);
        println!("accelerator vs CPU path: {} jobs, largest difference {d:.3e}", sim.jobs.load(Ordering::SeqCst));
        expect(sim.jobs.load(Ordering::SeqCst) == BLOCKS as u64, format!("every block rendered on the accelerator ({} jobs)", sim.jobs.load(Ordering::SeqCst)));
        expect(d <= TOLERANCE, format!("the same output as the CPU path, within {TOLERANCE}"));
        // A second instance wants the same exclusive region: refused, it plays on its CPU path.
        let second = load(false);
        expect(second.is_ok(), "a second instance loads".into());
        let second = second.expect("a second instance loads");
        let jobs = sim.jobs.load(Ordering::SeqCst);
        let out2 = render_host(second);
        expect(
            sim.jobs.load(Ordering::SeqCst) == jobs && distance(&out2, &reference) == 0.0,
            "the second, refused the busy region, renders on its CPU path, identically".into(),
        );
        // SAFETY: both loaded above, freed once; the second first, as the C++ test left the first to the end.
        unsafe { rust_clap_free(second) };
        // SAFETY: as above.
        unsafe { rust_clap_free(host) };
        expect(s.json().contains(r#""reserved":{"voices":0,"parts":0,"memory":0,"regions":[]}"#), "unloading the plugin released its lease".into());
        uninstall();
    }
    // Declared in the profile, but this build has no service for it: the CPU path.
    {
        let s = install(profile.clone(), None, 0);
        expect(
            distance(&render(false), &reference) == 0.0 && s.json().contains("this build has no service for oscairn.sim/1"),
            "without the accelerator's service in the build, the CPU path, and the reason in the status".into(),
        );
        uninstall();
    }
    // The accelerator fails at block 200, with CPU time reserved for the fallback.
    {
        let sim = SimulatedDriver::new();
        sim.fail_from.store((200 * FRAMES) as i64, Ordering::SeqCst);
        let s = install(profile.clone(), Some(&sim), 100);
        let out = render(false);
        let failed = s.failures();
        println!("failure at block 200 with a fallback: largest difference {:.3e}, longest silence {} samples, {} failure(s) reported", distance(&out, &reference), silence(&out), failed.len());
        expect(distance(&out, &reference) <= TOLERANCE && silence(&out) < 2, "the CPU path takes over in the failing block: no dropout".into());
        expect(
            failed.len() == 1 && failed[0].accelerator == "sim0" && failed[0].time == (200 * FRAMES) as i64 && failed[0].cpu_fallback,
            "the failure is reported: accelerator, time and the fallback".into(),
        );
        expect(s.unavailable(0) == "failed" && sim.jobs.load(Ordering::SeqCst) == 201, "the accelerator is marked failed; no job was sent after it".into());
        uninstall();
    }
    // The same failure without CPU time for the fallback: the interruption is reported, and the plugin mutes.
    {
        let sim = SimulatedDriver::new();
        sim.fail_from.store((200 * FRAMES) as i64, Ordering::SeqCst);
        let s = install(profile.clone(), Some(&sim), 0);
        let out = render(false);
        let failed = s.failures();
        let before = difference(&out, &reference, 0, 200 * FRAMES);
        let sounding = out[(200 * FRAMES).min(out.len())..].iter().filter(|&&x| x != 0.0).count();
        println!("failure at block 200 without a fallback: difference before {before:.3e}, {sounding} nonzero samples after");
        expect(before <= TOLERANCE && sounding == 0 && !out.is_empty(), "the accelerator's output until the failure, silence after it".into());
        expect(
            failed.len() == 1 && !failed[0].cpu_fallback && s.json().contains(r#""cpuFallback":false"#),
            "the interruption is reported: no fallback was prepared".into(),
        );
        uninstall();
    }
    // Two late jobs: those blocks on the CPU path, the accelerator for the rest.
    {
        let sim = SimulatedDriver::new();
        sim.late_from.store((50 * FRAMES) as i64, Ordering::SeqCst);
        sim.late_until.store((52 * FRAMES) as i64, Ordering::SeqCst);
        let s = install(profile.clone(), Some(&sim), 100);
        let out = render(false);
        expect(
            distance(&out, &reference) <= TOLERANCE && silence(&out) < 2 && s.failures().is_empty() && s.unavailable(0).is_empty(),
            "late jobs are discarded and rendered on the CPU: no gap, no failure".into(),
        );
        uninstall();
    }
    // Offline rendering: the CPU reference path, even with the accelerator declared and offline-capable.
    {
        let sim = SimulatedDriver::new();
        install(profile, Some(&sim), 100);
        let out = render(true);
        expect(
            out.len() == BLOCKS * FRAMES && distance(&out, &reference) == 0.0 && sim.jobs.load(Ordering::SeqCst) == 0,
            "offline, the plugin renders on its CPU path: identical, no jobs".into(),
        );
        uninstall();
    }
    assert!(failures.is_empty(), "failed: {failures:?}");
}
