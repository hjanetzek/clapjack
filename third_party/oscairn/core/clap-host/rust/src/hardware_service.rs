// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Rust hardware service (core/hardware/rust) as the process's accelerators for plugins: the `oscairn_clap_hardware`
//! table `set_hardware` takes, with the service as its context and each call's `owner` pointer as the lease owner.
use crate::bindings::oscairn_clap_hardware;
use oscairn_clap_sys::{oscairn_hardware_accelerator_t, oscairn_hardware_job_t, oscairn_hardware_lease_t, oscairn_hardware_request_t, oscairn_hardware_result_t};
use oscairn_hardware_timeline::service::{AcceleratorInfo, Job, Lease, Request, ResultBuffer, Service, OSCAIRN_HARDWARE_INVALID};
use std::ffi::{c_char, c_void, CStr};

/// The table for `service`. Its context is the service, so the table stays valid as long as `service` does, which a
/// `'static` borrow makes the process's lifetime; keep the table itself until after the last plugin is unloaded
/// (`set_hardware`).
pub fn table(service: &'static Service) -> oscairn_clap_hardware {
    oscairn_clap_hardware {
        context: std::ptr::from_ref(service).cast_mut().cast(),
        count: Some(count),
        get: Some(get),
        supports: Some(supports),
        reserve: Some(reserve),
        release: Some(release),
        release_all: Some(release_all),
        submit: Some(submit),
        collect: Some(collect),
    }
}

/// The service a table's context holds.
///
/// # Safety
/// `context` is the pointer `table` put there.
unsafe fn service<'a>(context: *mut c_void) -> &'a Service {
    // SAFETY: the caller's: `table` made it from a `&'static Service`.
    unsafe { &*context.cast::<Service>() }
}

/// A C string as UTF-8 text; none when null, `Err` when not UTF-8.
///
/// # Safety
/// `text` null or a C string that outlives `'a`.
unsafe fn text<'a>(text: *const c_char) -> Result<Option<&'a str>, ()> {
    if text.is_null() {
        return Ok(None);
    }
    // SAFETY: the caller's.
    unsafe { CStr::from_ptr(text) }.to_str().map(Some).map_err(|_| ())
}

unsafe extern "C" fn count(context: *mut c_void) -> u32 {
    // SAFETY: the table's context.
    unsafe { service(context) }.count()
}

unsafe extern "C" fn get(context: *mut c_void, index: u32, out: *mut oscairn_hardware_accelerator_t) -> bool {
    let mut info = AcceleratorInfo::default();
    // SAFETY: the table's context.
    if out.is_null() || !unsafe { service(context) }.get(index, &mut info) {
        return false;
    }
    // SAFETY: `out` is the plugin host's record to fill, which the caller keeps for the call.
    let out = unsafe { &mut *out };
    // The record's text fields are C char arrays of the same sizes (a zero-padded copy, as the C++ service filled them).
    let fill = |to: &mut [c_char], from: &[u8]| to.iter_mut().zip(from).for_each(|(t, f)| *t = *f as c_char);
    fill(&mut out.id, &info.id);
    fill(&mut out.kind, &info.kind);
    fill(&mut out.abi, &info.abi);
    fill(&mut out.firmware, &info.firmware);
    fill(&mut out.firmware_version, &info.firmware_version);
    out.voices = info.voices;
    out.parts = info.parts;
    out.memory_bytes = info.memory_bytes;
    out.pipeline_frames = info.pipeline_frames;
    out.offline = info.offline;
    out.available = info.available;
    true
}

unsafe extern "C" fn supports(context: *mut c_void, index: u32, operation: *const c_char) -> bool {
    // SAFETY: the table's context, and the caller's C string.
    unsafe { text(operation).is_ok_and(|op| service(context).supports(index, op)) }
}

unsafe extern "C" fn reserve(context: *mut c_void, owner: *const c_void, index: u32, request: *const oscairn_hardware_request_t, lease: *mut oscairn_hardware_lease_t) -> i32 {
    if request.is_null() || lease.is_null() {
        return OSCAIRN_HARDWARE_INVALID;
    }
    // SAFETY: the caller's request for the call; its strings are null or C strings.
    let (r, texts) = unsafe { (&*request, (text((*request).operation), text((*request).bank), text((*request).region))) };
    let (Ok(operation), Ok(bank), Ok(region)) = texts else { return OSCAIRN_HARDWARE_INVALID };
    let asked = Request {
        operation,
        bank,
        region,
        voices: r.voices,
        parts: r.parts,
        memory_bytes: r.memory_bytes,
        max_input_bytes: r.max_input_bytes,
        max_output_bytes: r.max_output_bytes,
        cpu_fallback_us: r.cpu_fallback_us,
    };
    let mut given = Lease::default();
    // SAFETY: the table's context.
    let status = unsafe { service(context) }.reserve(owner as usize, index, &asked, &mut given);
    // SAFETY: as above.
    let to = unsafe { &mut *lease };
    to.id = given.id;
    to.pipeline_frames = given.pipeline_frames;
    to.cpu_fallback = given.cpu_fallback;
    status
}

unsafe extern "C" fn release(context: *mut c_void, owner: *const c_void, lease: u32) {
    // SAFETY: the table's context.
    unsafe { service(context) }.release(owner as usize, lease);
}

unsafe extern "C" fn release_all(context: *mut c_void, owner: *const c_void) {
    // SAFETY: the table's context.
    unsafe { service(context) }.release_all(owner as usize);
}

unsafe extern "C" fn submit(context: *mut c_void, owner: *const c_void, epoch: u32, lease: u32, job: *const oscairn_hardware_job_t) -> i32 {
    if job.is_null() {
        return OSCAIRN_HARDWARE_INVALID;
    }
    // SAFETY: the caller's job, whose input holds `input_bytes` bytes when not null.
    let (j, input) = unsafe {
        let j = &*job;
        (j, (!j.input.is_null()).then(|| std::slice::from_raw_parts(j.input.cast::<u8>(), j.input_bytes as usize)))
    };
    let job = Job { steady_time: j.steady_time, frames: j.frames, input, input_bytes: j.input_bytes };
    // SAFETY: the table's context.
    unsafe { service(context) }.submit(owner as usize, epoch, lease, &job)
}

unsafe extern "C" fn collect(context: *mut c_void, owner: *const c_void, epoch: u32, lease: u32, result: *mut oscairn_hardware_result_t) -> i32 {
    if result.is_null() {
        return OSCAIRN_HARDWARE_INVALID;
    }
    // SAFETY: the caller's result, whose output has room for `output_bytes` bytes when not null.
    let r = unsafe { &mut *result };
    // SAFETY: as above.
    let output = (!r.output.is_null()).then(|| unsafe { std::slice::from_raw_parts_mut(r.output.cast::<u8>(), r.output_bytes as usize) });
    let mut buffer = ResultBuffer { steady_time: r.steady_time, output, output_bytes: r.output_bytes };
    // SAFETY: the table's context.
    let status = unsafe { service(context) }.collect(owner as usize, epoch, lease, &mut buffer);
    r.steady_time = buffer.steady_time;
    r.output_bytes = buffer.output_bytes;
    status
}
