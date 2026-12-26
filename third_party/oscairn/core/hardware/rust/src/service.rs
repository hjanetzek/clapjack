// SPDX-License-Identifier: AGPL-3.0-or-later
//! The host side of `oscairn.hardware`: discovery, capability query, reservations counted across every
//! plugin, jobs, and failures. The Rust port of `core/hardware/src/service.cpp` (#23 stage 9), matching
//! every status code, limit and edge case. Main-thread calls lock; audio-thread calls (`submit` and
//! `collect`) use only atomics and the buffers `reserve` allocated, and never allocate or lock.

use crate::capabilities::{Accelerator, Capabilities, Evidence};
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};

pub const OSCAIRN_HARDWARE_OK: i32 = 0;
pub const OSCAIRN_HARDWARE_PENDING: i32 = 1;
pub const OSCAIRN_HARDWARE_LATE: i32 = 2;
pub const OSCAIRN_HARDWARE_FAILED: i32 = 3;
pub const OSCAIRN_HARDWARE_STALE_EPOCH: i32 = 4;
pub const OSCAIRN_HARDWARE_INVALID: i32 = 5;
pub const OSCAIRN_HARDWARE_BUSY: i32 = 6;
pub const OSCAIRN_HARDWARE_NOTHING: i32 = 7;
pub const OSCAIRN_HARDWARE_UNAVAILABLE: i32 = 16;
pub const OSCAIRN_HARDWARE_UNSUPPORTED: i32 = 17;
pub const OSCAIRN_HARDWARE_OVER_CAPACITY: i32 = 18;
pub const OSCAIRN_HARDWARE_REGION_BUSY: i32 = 19;
pub const OSCAIRN_HARDWARE_UNKNOWN_CAPACITY: i32 = 20;

pub const OSCAIRN_HARDWARE_UNKNOWN: u32 = u32::MAX;
pub const OSCAIRN_HARDWARE_UNKNOWN_BYTES: u64 = u64::MAX;

/// A capacity value the capability record does not state.
pub const MAX_LEASES: u32 = 64;
const MAX_TRANSFER_BYTES: u32 = 16 << 20;
const SLOT_SPAN: u32 = 128;

/// One accelerator as `get` reports it (`oscairn_hardware_accelerator_t`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceleratorInfo {
    pub id: [u8; 64],
    pub kind: [u8; 32],
    pub abi: [u8; 64],
    pub firmware: [u8; 64],
    pub firmware_version: [u8; 32],
    pub voices: u32,
    pub parts: u32,
    pub memory_bytes: u64,
    pub pipeline_frames: u32,
    pub offline: bool,
    pub available: bool,
}

impl Default for AcceleratorInfo {
    fn default() -> Self {
        AcceleratorInfo {
            id: [0; 64],
            kind: [0; 32],
            abi: [0; 64],
            firmware: [0; 64],
            firmware_version: [0; 32],
            voices: 0,
            parts: 0,
            memory_bytes: 0,
            pipeline_frames: 0,
            offline: false,
            available: false,
        }
    }
}

/// A reservation request (`oscairn_hardware_request_t`). `operation` is required; `bank` and `region`
/// are optional.
#[derive(Clone, Debug, Default)]
pub struct Request<'a> {
    pub operation: Option<&'a str>,
    pub bank: Option<&'a str>,
    pub region: Option<&'a str>,
    pub voices: u32,
    pub parts: u32,
    pub memory_bytes: u64,
    pub max_input_bytes: u32,
    pub max_output_bytes: u32,
    pub cpu_fallback_us: u32,
}

/// A lease handed out by `reserve` (`oscairn_hardware_lease_t`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lease {
    pub id: u32,
    pub pipeline_frames: u32,
    pub cpu_fallback: bool,
}

/// A job handed to `submit` (`oscairn_hardware_job_t`). `input_bytes` bytes of `input` are copied;
/// a null `input` with zero bytes is allowed.
#[derive(Clone, Copy, Debug)]
pub struct Job<'a> {
    pub steady_time: i64,
    pub frames: u32,
    pub input: Option<&'a [u8]>,
    pub input_bytes: u32,
}

/// The result buffer of `collect` (`oscairn_hardware_result_t`). `output_bytes` is the room in
/// `output` on entry and the bytes written on return.
pub struct ResultBuffer<'a> {
    pub steady_time: i64,
    pub output: Option<&'a mut [u8]>,
    pub output_bytes: u32,
}

/// One failure the service recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub accelerator: String,
    pub lease: u32,
    pub time: i64,
    pub cpu_fallback: bool,
}

/// An accelerator's service: the board adapter beneath `Service`, for one service ABI.
pub trait Driver: Send + Sync {
    fn abi(&self) -> String;
    /// Main thread, at start: empty when the accelerator is usable, else why not.
    fn open(&mut self, accelerator: &Accelerator) -> String;
    /// Audio thread: runs one job. Bounded; never allocates.
    fn run(&self, operation: &str, time: i64, frames: u32, input: &[u8], output: &mut [u8], output_bytes: &mut u32) -> i32;
}

struct Device {
    record: usize,
    driver: Option<usize>,
    reason: String,
    failed: AtomicBool,
}

struct Usage {
    voices: u32,
    parts: u32,
    memory: u64,
    regions: Vec<String>,
}

struct MainState {
    usage: Vec<Usage>,
    cpu_fallback_reserved: u32,
    history: Vec<Failure>,
}

struct LeaseData {
    owner: usize,
    device: u32,
    generation: u32,
    operation: String,
    region: String,
    voices: u32,
    parts: u32,
    cpu_micros: u32,
    memory: u64,
    cpu_fallback: bool,
    input: Vec<u8>,
    output: Vec<u8>,
    pending: bool,
    status: i32,
    time: i64,
    epoch: u32,
    output_bytes: u32,
}

struct LeaseSlot {
    id: AtomicU32,
    in_use: AtomicBool,
    releasing: AtomicBool,
    failed_at: AtomicI64,
    data: UnsafeCell<LeaseData>,
}

impl LeaseSlot {
    fn new() -> Self {
        LeaseSlot {
            id: AtomicU32::new(0),
            in_use: AtomicBool::new(false),
            releasing: AtomicBool::new(false),
            failed_at: AtomicI64::new(i64::MIN),
            data: UnsafeCell::new(LeaseData {
                owner: 0,
                device: 0,
                generation: 0,
                operation: String::new(),
                region: String::new(),
                voices: 0,
                parts: 0,
                cpu_micros: 0,
                memory: 0,
                cpu_fallback: false,
                input: Vec::new(),
                output: Vec::new(),
                pending: false,
                status: OSCAIRN_HARDWARE_OK,
                time: 0,
                epoch: 0,
                output_bytes: 0,
            }),
        }
    }
}

/// Exclusive audio-thread guard on a lease slot, which `release` waits out. Sequentially consistent
/// with `releasing` (either the call sees the lease releasing, or release sees `in_use`) and
/// mutually exclusive across concurrent callers (so `LeaseData` never aliases `&mut`).
struct Using<'a> {
    in_use: &'a AtomicBool,
}

impl<'a> Using<'a> {
    fn try_enter(in_use: &'a AtomicBool) -> Option<Self> {
        in_use.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).ok().map(|_| Using { in_use })
    }
}

impl Drop for Using<'_> {
    fn drop(&mut self) {
        self.in_use.store(false, Ordering::SeqCst);
    }
}

/// The host side of `oscairn.hardware`: discovery, capability query, reservations counted across every
/// plugin, jobs, and failures. Main-thread calls lock; audio-thread calls use only atomics and the
/// buffers `reserve` allocated.
pub struct Service {
    capabilities: Capabilities,
    drivers: Vec<Box<dyn Driver>>,
    devices: Vec<Device>,
    leases: Vec<LeaseSlot>,
    cpu_fallback_micros: u32,
    main: Mutex<MainState>,
}

// SAFETY: the audio-thread calls access a lease's data only after claiming `in_use` exclusively via
// `Using::try_enter` and confirming via atomics that the lease is active and not releasing (while a
// releasing main thread waits for `in_use` to clear). Main-thread mutations happen under `main`,
// with no audio-thread call inside, and `failures` reads only immutable lease fields while active.
unsafe impl Sync for Service {}

impl Service {
    pub fn new(capabilities: Capabilities, mut drivers: Vec<Box<dyn Driver>>, cpu_fallback_micros: u32) -> Self {
        let mut devices = Vec::with_capacity(capabilities.accelerators.len());
        for (record, a) in capabilities.accelerators.iter().enumerate() {
            let mut driver = None;
            for (i, d) in drivers.iter().enumerate() {
                if d.abi() == a.abi {
                    driver = Some(i);
                    break;
                }
            }
            let reason = match driver {
                Some(i) => drivers[i].open(a),
                None => format!("this build has no service for {}", a.abi),
            };
            devices.push(Device { record, driver, reason, failed: AtomicBool::new(false) });
        }
        let usage = (0..devices.len()).map(|_| Usage { voices: 0, parts: 0, memory: 0, regions: Vec::new() }).collect();
        let leases = (0..MAX_LEASES).map(|_| LeaseSlot::new()).collect();
        Service {
            capabilities,
            drivers,
            devices,
            leases,
            cpu_fallback_micros,
            main: Mutex::new(MainState { usage, cpu_fallback_reserved: 0, history: Vec::new() }),
        }
    }

    pub fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    /// Why accelerator index cannot be used; empty when it can.
    pub fn unavailable(&self, index: u32) -> String {
        let Some(d) = self.devices.get(index as usize) else { return "no such accelerator".into() };
        if !d.reason.is_empty() {
            return d.reason.clone();
        }
        if d.failed.load(Ordering::SeqCst) {
            return "failed".into();
        }
        String::new()
    }

    pub fn count(&self) -> u32 {
        self.devices.len() as u32
    }

    pub fn get(&self, index: u32, out: &mut AcceleratorInfo) -> bool {
        let Some(d) = self.devices.get(index as usize) else { return false };
        let a = &self.capabilities.accelerators[d.record];
        *out = AcceleratorInfo::default();
        copy(&mut out.id, a.id.as_bytes());
        copy(&mut out.kind, a.kind.as_bytes());
        copy(&mut out.abi, a.abi.as_bytes());
        copy(&mut out.firmware, a.firmware.id.as_bytes());
        copy(&mut out.firmware_version, a.firmware.version.as_bytes());
        out.voices = a.voices.unwrap_or(OSCAIRN_HARDWARE_UNKNOWN);
        out.parts = a.parts.unwrap_or(OSCAIRN_HARDWARE_UNKNOWN);
        out.memory_bytes = a.memory.unwrap_or(OSCAIRN_HARDWARE_UNKNOWN_BYTES);
        out.pipeline_frames = a.pipeline_frames;
        out.offline = a.offline;
        out.available = d.reason.is_empty() && !d.failed.load(Ordering::SeqCst);
        true
    }

    pub fn supports(&self, index: u32, operation: Option<&str>) -> bool {
        let Some(d) = self.devices.get(index as usize) else { return false };
        let Some(op) = operation else { return false };
        listed(&self.capabilities.accelerators[d.record].operations, op)
    }

    pub fn reserve(&self, owner: usize, index: u32, r: &Request<'_>, out: &mut Lease) -> i32 {
        if index >= self.devices.len() as u32 || r.operation.is_none() || r.max_input_bytes > MAX_TRANSFER_BYTES || r.max_output_bytes > MAX_TRANSFER_BYTES {
            return OSCAIRN_HARDWARE_INVALID;
        }
        let mut main = self.main.lock().unwrap_or_else(|e| e.into_inner());
        let d = &self.devices[index as usize];
        let a = &self.capabilities.accelerators[d.record];
        if !d.reason.is_empty() || d.failed.load(Ordering::SeqCst) {
            return OSCAIRN_HARDWARE_UNAVAILABLE;
        }
        let operation = r.operation.unwrap();
        if !listed(&a.operations, operation) || r.bank.is_some_and(|b| !listed(&a.banks, b)) || r.region.is_some_and(|x| !listed(&a.regions, x)) {
            return OSCAIRN_HARDWARE_UNSUPPORTED;
        }
        if r.region.is_some_and(|x| listed(&main.usage[index as usize].regions, x)) {
            return OSCAIRN_HARDWARE_REGION_BUSY;
        }
        // Capacity a record does not state is not promised: asking for any of it is refused.
        if (r.voices != 0 && a.voices.is_none()) || (r.parts != 0 && a.parts.is_none()) || (r.memory_bytes != 0 && a.memory.is_none()) {
            return OSCAIRN_HARDWARE_UNKNOWN_CAPACITY;
        }
        let usage = &main.usage[index as usize];
        if (r.voices != 0 && u64::from(usage.voices) + u64::from(r.voices) > u64::from(a.voices.unwrap()))
            || (r.parts != 0 && u64::from(usage.parts) + u64::from(r.parts) > u64::from(a.parts.unwrap()))
            || (r.memory_bytes != 0 && (r.memory_bytes > a.memory.unwrap() || usage.memory > a.memory.unwrap() - r.memory_bytes))
        {
            return OSCAIRN_HARDWARE_OVER_CAPACITY;
        }
        let Some(slot_index) = self.leases.iter().position(|l| l.id.load(Ordering::SeqCst) == 0) else {
            return OSCAIRN_HARDWARE_OVER_CAPACITY;
        };
        let slot = &self.leases[slot_index];
        // SAFETY: this slot's id is zero and `main` is locked, so no audio-thread call can use its data.
        let data = unsafe { &mut *slot.data.get() };
        if copy_string(&mut data.operation, operation).is_err()
            || copy_string(&mut data.region, r.region.unwrap_or("")).is_err()
            || zero_vec(&mut data.input, r.max_input_bytes as usize).is_err()
            || zero_vec(&mut data.output, r.max_output_bytes as usize).is_err()
        {
            return OSCAIRN_HARDWARE_OVER_CAPACITY;
        }
        if let Some(region) = r.region {
            if main.usage[index as usize].regions.try_reserve(1).is_err() {
                return OSCAIRN_HARDWARE_OVER_CAPACITY;
            }
            main.usage[index as usize].regions.push(region.to_string());
        }
        data.owner = owner;
        data.device = index;
        data.voices = r.voices;
        data.parts = r.parts;
        data.memory = r.memory_bytes;
        let usage = &mut main.usage[index as usize];
        usage.voices += r.voices;
        usage.parts += r.parts;
        usage.memory += r.memory_bytes;
        data.cpu_fallback =
            r.cpu_fallback_us != 0 && u64::from(main.cpu_fallback_reserved) + u64::from(r.cpu_fallback_us) <= u64::from(self.cpu_fallback_micros);
        data.cpu_micros = if data.cpu_fallback { r.cpu_fallback_us } else { 0 };
        main.cpu_fallback_reserved += data.cpu_micros;
        data.pending = false;
        slot.failed_at.store(i64::MIN, Ordering::SeqCst);
        data.generation = data.generation.wrapping_add(1);
        let id = (data.generation % (u32::MAX / SLOT_SPAN - 1)) * SLOT_SPAN + slot_index as u32 + 1;
        slot.id.store(id, Ordering::Release);
        *out = Lease { id, pipeline_frames: a.pipeline_frames, cpu_fallback: data.cpu_fallback };
        OSCAIRN_HARDWARE_OK
    }

    fn release_slot(&self, slot: &LeaseSlot, main: &mut MainState) {
        slot.releasing.store(true, Ordering::SeqCst);
        while slot.in_use.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        // SAFETY: no audio-thread call is inside the lease (users reached zero), and `main` is locked.
        let data = unsafe { &mut *slot.data.get() };
        let d = &self.devices[data.device as usize];
        let usage = &mut main.usage[data.device as usize];
        usage.voices -= data.voices;
        usage.parts -= data.parts;
        usage.memory -= data.memory;
        if !data.region.is_empty() {
            if let Some(pos) = usage.regions.iter().position(|r| r == &data.region) {
                usage.regions.remove(pos);
            }
        }
        main.cpu_fallback_reserved -= data.cpu_micros;
        let at = slot.failed_at.load(Ordering::SeqCst);
        if at != i64::MIN {
            main.history.push(Failure {
                accelerator: self.capabilities.accelerators[d.record].id.clone(),
                lease: slot.id.load(Ordering::SeqCst),
                time: at,
                cpu_fallback: data.cpu_fallback,
            });
        }
        data.input.clear();
        data.input.shrink_to_fit();
        data.output.clear();
        data.output.shrink_to_fit();
        data.owner = 0;
        slot.id.store(0, Ordering::SeqCst);
        slot.releasing.store(false, Ordering::SeqCst);
    }

    fn find(&self, owner: usize, id: u32) -> Option<usize> {
        let slot_index = lease_slot(id)?;
        let slot = &self.leases[slot_index];
        if slot.id.load(Ordering::Acquire) != id {
            return None;
        }
        // SAFETY: the id matches an active lease and `main` is locked; its owner is stable.
        if unsafe { (*slot.data.get()).owner } != owner {
            return None;
        }
        Some(slot_index)
    }

    pub fn release(&self, owner: usize, id: u32) {
        let mut main = self.main.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = self.find(owner, id) {
            self.release_slot(&self.leases[slot], &mut main);
        }
    }

    pub fn release_all(&self, owner: usize) {
        let mut main = self.main.lock().unwrap_or_else(|e| e.into_inner());
        for i in 0..MAX_LEASES as usize {
            let slot = &self.leases[i];
            if slot.id.load(Ordering::SeqCst) != 0 && self.find(owner, slot.id.load(Ordering::SeqCst)) == Some(i) {
                self.release_slot(slot, &mut main);
            }
        }
    }

    pub fn submit(&self, owner: usize, epoch: u32, id: u32, job: &Job<'_>) -> i32 {
        let Some(slot_index) = lease_slot(id) else { return OSCAIRN_HARDWARE_INVALID };
        let slot = &self.leases[slot_index];
        let Some(_inside) = Using::try_enter(&slot.in_use) else { return OSCAIRN_HARDWARE_BUSY };
        if slot.releasing.load(Ordering::SeqCst) || slot.id.load(Ordering::Acquire) != id {
            return OSCAIRN_HARDWARE_INVALID;
        }
        let p = slot.data.get();
        // SAFETY: the lease is active (id matches) and this call holds `users`, so release waits.
        if unsafe { (*p).owner } != owner {
            return OSCAIRN_HARDWARE_INVALID;
        }
        // SAFETY: as above; the lease's buffers are stable until release waits out `users`.
        let input_capacity = {
            // SAFETY: the lease is active (id matches) and this call holds `users`, so release waits.
            let input = unsafe { &(*p).input };
            input.len()
        };
        if job.input_bytes as usize > input_capacity || (job.input_bytes != 0 && job.input.is_none()) {
            return OSCAIRN_HARDWARE_INVALID;
        }
        if let Some(input) = job.input {
            if input.len() < job.input_bytes as usize {
                return OSCAIRN_HARDWARE_INVALID;
            }
        }
        // SAFETY: as above.
        if unsafe { (*p).pending } {
            return OSCAIRN_HARDWARE_BUSY;
        }
        // SAFETY: as above.
        let device = unsafe { (*p).device } as usize;
        let d = &self.devices[device];
        if slot.failed_at.load(Ordering::Relaxed) != i64::MIN {
            return OSCAIRN_HARDWARE_FAILED;
        }
        // SAFETY: as above.
        unsafe {
            (*p).pending = true;
            (*p).time = job.steady_time;
            (*p).epoch = epoch;
            (*p).output_bytes = 0;
        }
        let status;
        if d.failed.load(Ordering::Acquire) {
            status = OSCAIRN_HARDWARE_FAILED;
        } else {
            let n = job.input_bytes as usize;
            if n != 0 {
                let input = job.input.expect("checked input_bytes");
                // SAFETY: n <= input_capacity and input holds at least n bytes.
                unsafe {
                    (&mut (*p).input)[..n].copy_from_slice(&input[..n]);
                }
            }
            // SAFETY: the lease is active and this call holds `users`; no other audio call is inside.
            let output_len = {
                // SAFETY: the lease is active and this call holds `users`; no other audio call is inside.
                let output = unsafe { &(*p).output };
                output.len()
            };
            let mut bytes = output_len as u32;
            let Some(driver) = d.driver else { return OSCAIRN_HARDWARE_UNAVAILABLE };
            // SAFETY: the lease's operation, input and output are stable while `users` is held.
            let (operation, input_slice, output_slice) = unsafe {
                let operation = &(*p).operation;
                let input = &(&(*p).input)[..n];
                let output = &mut (*p).output;
                (operation, input, output)
            };
            status = self.drivers[driver].run(operation, job.steady_time, job.frames, input_slice, output_slice, &mut bytes);
            // SAFETY: as above.
            unsafe {
                (*p).output_bytes = bytes.min(output_len as u32);
            }
            if status == OSCAIRN_HARDWARE_FAILED {
                d.failed.store(true, Ordering::Release);
            }
        }
        // SAFETY: as above.
        unsafe {
            (*p).status = status;
            if status == OSCAIRN_HARDWARE_FAILED {
                slot.failed_at.store(job.steady_time, Ordering::Relaxed);
            }
        }
        OSCAIRN_HARDWARE_OK
    }

    pub fn collect(&self, owner: usize, epoch: u32, id: u32, result: &mut ResultBuffer<'_>) -> i32 {
        let Some(slot_index) = lease_slot(id) else { return OSCAIRN_HARDWARE_INVALID };
        let slot = &self.leases[slot_index];
        let Some(_inside) = Using::try_enter(&slot.in_use) else { return OSCAIRN_HARDWARE_BUSY };
        if slot.releasing.load(Ordering::SeqCst) || slot.id.load(Ordering::Acquire) != id {
            return OSCAIRN_HARDWARE_INVALID;
        }
        let p = slot.data.get();
        // SAFETY: the lease is active (id matches) and this call holds `users`, so release waits.
        if unsafe { (*p).owner } != owner {
            return OSCAIRN_HARDWARE_INVALID;
        }
        // SAFETY: as above.
        if !unsafe { (*p).pending } {
            return OSCAIRN_HARDWARE_NOTHING;
        }
        // SAFETY: as above.
        unsafe {
            (*p).pending = false;
            result.steady_time = (*p).time;
        }
        // SAFETY: as above.
        if unsafe { (*p).epoch } != epoch {
            result.output_bytes = 0;
            return OSCAIRN_HARDWARE_STALE_EPOCH;
        }
        // SAFETY: as above.
        let status = unsafe { (*p).status };
        if status != OSCAIRN_HARDWARE_OK {
            result.output_bytes = 0;
            return status;
        }
        // SAFETY: as above.
        let n = unsafe { (*p).output_bytes };
        if result.output.is_none() || result.output_bytes < n {
            result.output_bytes = 0;
            return OSCAIRN_HARDWARE_INVALID;
        }
        let out = result.output.as_deref_mut().expect("checked output");
        if out.len() < n as usize {
            result.output_bytes = 0;
            return OSCAIRN_HARDWARE_INVALID;
        }
        // SAFETY: as above; n <= output capacity and out has room for n bytes.
        unsafe {
            out[..n as usize].copy_from_slice(&(&(*p).output)[..n as usize]);
        }
        result.output_bytes = n;
        OSCAIRN_HARDWARE_OK
    }

    pub fn failures(&self) -> Vec<Failure> {
        let main = self.main.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = main.history.clone();
        for slot in &self.leases {
            let at = slot.failed_at.load(Ordering::SeqCst);
            let id = slot.id.load(Ordering::SeqCst);
            if id != 0 && at != i64::MIN {
                // SAFETY: `main` is locked and the slot is active; its device/cpuFallback are stable.
                let (device, cpu_fallback) = unsafe { ((*slot.data.get()).device, (*slot.data.get()).cpu_fallback) };
                let record = self.devices[device as usize].record;
                out.push(Failure { accelerator: self.capabilities.accelerators[record].id.clone(), lease: id, time: at, cpu_fallback });
            }
        }
        out
    }

    pub fn json(&self) -> String {
        let failed = self.failures();
        let main = self.main.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = String::from("{\"accelerators\":[");
        for (i, d) in self.devices.iter().enumerate() {
            let a = &self.capabilities.accelerators[d.record];
            let reason = if !d.reason.is_empty() {
                d.reason.clone()
            } else if d.failed.load(Ordering::SeqCst) {
                "failed".into()
            } else {
                String::new()
            };
            if i != 0 {
                s.push(',');
            }
            s.push_str("{\"id\":");
            s.push_str(&quote(&a.id));
            s.push_str(",\"kind\":");
            s.push_str(&quote(&a.kind));
            s.push_str(",\"abi\":");
            s.push_str(&quote(&a.abi));
            s.push_str(",\"device\":");
            s.push_str(&quote(&a.device));
            s.push_str(",\"firmware\":");
            if a.firmware.id.is_empty() {
                s.push_str("null");
            } else {
                s.push_str("{\"id\":");
                s.push_str(&quote(&a.firmware.id));
                s.push_str(",\"version\":");
                s.push_str(&quote(&a.firmware.version));
                s.push('}');
            }
            s.push_str(",\"operations\":");
            s.push_str(&list(&a.operations));
            s.push_str(",\"banks\":");
            s.push_str(&list(&a.banks));
            s.push_str(",\"regions\":");
            s.push_str(&list(&a.regions));
            s.push_str(",\"voices\":");
            s.push_str(&optional_u32(a.voices));
            s.push_str(",\"parts\":");
            s.push_str(&optional_u32(a.parts));
            s.push_str(",\"memory\":");
            s.push_str(&optional_u64(a.memory));
            s.push_str(",\"clock\":");
            if a.clock.is_empty() {
                s.push_str("null");
            } else {
                s.push_str(&quote(&a.clock));
            }
            s.push_str(",\"pipelineFrames\":");
            s.push_str(&a.pipeline_frames.to_string());
            s.push_str(",\"offline\":");
            s.push_str(if a.offline { "true" } else { "false" });
            s.push_str(",\"evidence\":");
            s.push_str(evidence(a.evidence));
            s.push_str(",\"available\":");
            s.push_str(if reason.is_empty() { "true" } else { "false" });
            s.push_str(",\"reason\":");
            if reason.is_empty() {
                s.push_str("null");
            } else {
                s.push_str(&quote(&reason));
            }
            let usage = &main.usage[i];
            s.push_str(",\"reserved\":{\"voices\":");
            s.push_str(&usage.voices.to_string());
            s.push_str(",\"parts\":");
            s.push_str(&usage.parts.to_string());
            s.push_str(",\"memory\":");
            s.push_str(&usage.memory.to_string());
            s.push_str(",\"regions\":");
            s.push_str(&list(&usage.regions));
            s.push_str("}}");
        }
        s.push_str("],\"clocks\":[");
        for (i, c) in self.capabilities.clocks.iter().enumerate() {
            if i != 0 {
                s.push(',');
            }
            s.push_str("{\"id\":");
            s.push_str(&quote(&c.id));
            s.push_str(",\"rate\":");
            s.push_str(&g17(c.rate));
            s.push_str(",\"driftPpm\":");
            s.push_str(&optional_f64(c.drift_ppm));
            s.push_str(",\"leadMicros\":");
            s.push_str(&optional_u32(c.lead_micros));
            s.push_str(",\"queue\":");
            s.push_str(&optional_u32(c.queue));
            s.push_str(",\"cancel\":");
            s.push_str(if c.cancel { "true" } else { "false" });
            s.push_str(",\"evidence\":");
            s.push_str(evidence(c.evidence));
            s.push('}');
        }
        s.push_str("],\"cpuFallback\":{\"micros\":");
        s.push_str(&self.cpu_fallback_micros.to_string());
        s.push_str(",\"reserved\":");
        s.push_str(&main.cpu_fallback_reserved.to_string());
        s.push_str("},\"failures\":[");
        for (i, f) in failed.iter().enumerate() {
            if i != 0 {
                s.push(',');
            }
            s.push_str("{\"accelerator\":");
            s.push_str(&quote(&f.accelerator));
            s.push_str(",\"time\":");
            s.push_str(&f.time.to_string());
            s.push_str(",\"cpuFallback\":");
            s.push_str(if f.cpu_fallback { "true" } else { "false" });
            s.push('}');
        }
        s.push_str("]}");
        // Keep the lock alive until the end, as the C++ holds it across the whole build.
        drop(main);
        s
    }
}

fn lease_slot(id: u32) -> Option<usize> {
    if id == 0 || (id - 1) % SLOT_SPAN >= MAX_LEASES {
        return None;
    }
    Some(((id - 1) % SLOT_SPAN) as usize)
}

fn copy(to: &mut [u8], from: &[u8]) {
    to.fill(0);
    let n = from.len().min(to.len().saturating_sub(1));
    to[..n].copy_from_slice(&from[..n]);
}

fn listed(list: &[String], name: &str) -> bool {
    list.iter().any(|item| item == name)
}

fn copy_string(to: &mut String, from: &str) -> Result<(), ()> {
    to.clear();
    to.try_reserve_exact(from.len()).map_err(|_| ())?;
    to.push_str(from);
    Ok(())
}

fn zero_vec(to: &mut Vec<u8>, len: usize) -> Result<(), ()> {
    to.clear();
    to.try_reserve_exact(len).map_err(|_| ())?;
    to.resize(len, 0);
    Ok(())
}

fn quote(s: &str) -> String {
    let mut r: Vec<u8> = Vec::with_capacity(s.len() + 2);
    r.push(b'"');
    for &c in s.as_bytes() {
        if c == b'"' || c == b'\\' {
            r.push(b'\\');
            r.push(c);
        } else if c < 32 {
            r.extend_from_slice(format!("\\u{c:04x}").as_bytes());
        } else {
            r.push(c);
        }
    }
    r.push(b'"');
    String::from_utf8(r).expect("escaped UTF-8")
}

fn list(v: &[String]) -> String {
    let mut r = String::from("[");
    for (i, item) in v.iter().enumerate() {
        if i != 0 {
            r.push(',');
        }
        r.push_str(&quote(item));
    }
    r.push(']');
    r
}

fn optional_u32(v: Option<u32>) -> String {
    match v {
        Some(v) => v.to_string(),
        None => "null".into(),
    }
}

fn optional_u64(v: Option<u64>) -> String {
    match v {
        Some(v) => v.to_string(),
        None => "null".into(),
    }
}

fn optional_f64(v: Option<f64>) -> String {
    match v {
        Some(v) => g17(v),
        None => "null".into(),
    }
}

fn evidence(e: Evidence) -> &'static str {
    match e {
        Evidence::Measured => "\"measured\"",
        Evidence::Documented => "\"documented\"",
    }
}

/// C's `%.17g`: 17 significant digits, `%f` when the exponent is -4 or more and less than 17, else
/// `%e`, with trailing zeros removed.
pub fn g17(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x.is_sign_negative() { "-inf".into() } else { "inf".into() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let sci = format!("{:.16e}", x);
    let (mantissa, exponent) = sci.split_once('e').expect("the scientific form has an exponent");
    let exponent: i32 = exponent.parse().expect("the exponent is a number");
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if (-4..17).contains(&exponent) {
        let decimals = (16 - exponent).max(0) as usize;
        let mut fixed = format!("{:.*}", decimals, x.abs());
        if fixed.contains('.') {
            while fixed.ends_with('0') {
                fixed.pop();
            }
            if fixed.ends_with('.') {
                fixed.pop();
            }
        }
        out.push_str(&fixed);
    } else {
        let mut mantissa = format!("{}.{}", &digits[..1], &digits[1..]);
        while mantissa.ends_with('0') {
            mantissa.pop();
        }
        if mantissa.ends_with('.') {
            mantissa.pop();
        }
        out.push_str(&mantissa);
        out.push('e');
        out.push(if exponent < 0 { '-' } else { '+' });
        let magnitude = exponent.unsigned_abs();
        if magnitude < 10 {
            out.push('0');
        }
        out.push_str(&magnitude.to_string());
    }
    out
}

static CPU: LazyLock<Service> = LazyLock::new(|| Service::new(Capabilities::default(), Vec::new(), 0));
static CURRENT: AtomicPtr<Service> = AtomicPtr::new(std::ptr::null_mut());

/// The process's service: CPU-only (no accelerators) until set.
pub fn current() -> &'static Service {
    let s = CURRENT.load(Ordering::SeqCst);
    if s.is_null() {
        &CPU
    } else {
        // SAFETY: every non-null pointer comes from a `&'static Service` passed to `set_current`.
        unsafe { &*s }
    }
}

/// Set the process's service for Rust callers. The reference is static, so replacing or clearing the
/// process-wide pointer cannot invalidate a service another thread is using. The host offering the
/// service to plugins remains the caller's; this crate has no host dependency.
pub fn set_current(service: &'static Service) {
    CURRENT.store(service as *const Service as *mut Service, Ordering::SeqCst);
}

/// Restore the CPU-only service.
pub fn clear_current() {
    CURRENT.store(std::ptr::null_mut(), Ordering::SeqCst);
}
