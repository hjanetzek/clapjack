// SPDX-License-Identifier: AGPL-3.0-or-later
//! One event timeline with explicit device clocks (docs/rfcs/0004-hardware-services.md#one-event-timeline-explicit-device-clocks),
//! ported from `core/hardware/include/oscairn/timeline.h` and `core/hardware/src/timeline.cpp` in #23 stage 9.
//!
//! The timeline is the audio sample counter, which restarts in a new epoch when the device or session timeline resets
//! (an audio-device restart). Each device clock is mapped onto it by an offset and a rate estimated from paired
//! readings, with its drift and uncertainty reported. Inputs keep their device timestamps to graph ingress; outputs
//! carry their deadline, epoch and cancellation generation, and reach the device a lead time ahead. Nothing here
//! allocates, locks or waits: every call may be made on the audio thread.

/// A profile's hardware section (core/hardware/src/capabilities.cpp), read into capability records.
pub mod capabilities;

/// The hardware service (core/hardware/src/service.cpp): discovery, reservations, jobs and failures.
pub mod service;

/// A device clock for tests: its ticks at an audio sample, nominal rate scaled by its drift, plus an offset, and from
/// `jump_at` on a jump (a device's clock reset or stepped).
#[derive(Clone, Copy, Debug)]
pub struct FakeClock {
    pub ticks_per_sample: f64,
    pub drift_ppm: f64,
    pub offset: i64,
    pub jump_at: u64,
    pub jump: i64,
}

impl FakeClock {
    pub fn ticks(&self, sample: u64) -> i64 {
        self.offset
            + (sample as f64 * self.ticks_per_sample * (1.0 + self.drift_ppm * 1e-6)).round() as i64
            + if sample >= self.jump_at { self.jump } else { 0 }
    }
}

/// The mapping from a device clock onto the timeline, fitted to its recent paired readings (both clocks read
/// together, as at a block boundary) by least squares. A reading off the fitted line by more than `jump_samples` is a
/// jump: the fit restarts from it and `generation()` increases.
pub struct ClockMap {
    nominal_: f64,
    jump_: f64,
    samples_: [u64; Self::WINDOW as usize],
    ticks_: [i64; Self::WINDOW as usize],
    count_: u32,
    next_: u32,
    generation_: u32,
    rate_: f64,
    uncertainty_: f64,
    sample0_: u64,
    ticks0_: f64,
}

impl ClockMap {
    pub const WINDOW: u32 = 32;

    pub fn new(nominal_ticks_per_sample: f64, jump_samples: f64) -> Self {
        ClockMap {
            nominal_: nominal_ticks_per_sample,
            jump_: jump_samples,
            samples_: [0; Self::WINDOW as usize],
            ticks_: [0; Self::WINDOW as usize],
            count_: 0,
            next_: 0,
            generation_: 0,
            rate_: nominal_ticks_per_sample,
            uncertainty_: 0.0,
            sample0_: 0,
            ticks0_: 0.0,
        }
    }

    /// False when the reading was a jump.
    pub fn observe(&mut self, sample: u64, ticks: i64) -> bool {
        let mut continuous = true;
        if self.count_ != 0
            && ((ticks as f64 - (self.ticks0_ + (sample.wrapping_sub(self.sample0_) as i64) as f64 * self.rate_)) / self.rate_).abs() > self.jump_
        {
            self.reset();
            continuous = false;
        }
        self.samples_[self.next_ as usize] = sample;
        self.ticks_[self.next_ as usize] = ticks;
        self.next_ = (self.next_ + 1) % Self::WINDOW;
        self.count_ = std::cmp::min(self.count_ + 1, Self::WINDOW);
        self.fit();
        continuous
    }

    pub fn valid(&self) -> bool {
        self.count_ >= 2
    }

    fn fit(&mut self) {
        // Relative to the oldest reading in the window, so the sums keep their precision.
        let oldest = ((self.next_ + Self::WINDOW - self.count_) % Self::WINDOW) as usize;
        let s0 = self.samples_[oldest];
        let t0 = self.ticks_[oldest];
        if self.count_ == 1 {
            self.sample0_ = s0;
            self.ticks0_ = t0 as f64;
            self.rate_ = self.nominal_;
            self.uncertainty_ = 0.0;
            return;
        }
        let mut mx = 0.0;
        let mut my = 0.0;
        for i in 0..self.count_ as usize {
            let k = (oldest + i) % Self::WINDOW as usize;
            mx += (self.samples_[k] - s0) as i64 as f64;
            my += (self.ticks_[k] - t0) as f64;
        }
        mx /= self.count_ as f64;
        my /= self.count_ as f64;
        let mut sxy = 0.0;
        let mut sxx = 0.0;
        for i in 0..self.count_ as usize {
            let k = (oldest + i) % Self::WINDOW as usize;
            let x = (self.samples_[k] - s0) as i64 as f64 - mx;
            let y = (self.ticks_[k] - t0) as f64 - my;
            sxy += x * y;
            sxx += x * x;
        }
        self.rate_ = if sxx > 0.0 { sxy / sxx } else { self.nominal_ };
        if self.rate_ <= 0.0 || self.rate_.is_nan() {
            self.rate_ = self.nominal_;
        }
        self.sample0_ = s0;
        self.ticks0_ = t0 as f64 + my - self.rate_ * mx;
        self.uncertainty_ = 0.0;
        for i in 0..self.count_ as usize {
            let k = (oldest + i) % Self::WINDOW as usize;
            let predicted = self.ticks0_ + (self.samples_[k] - s0) as i64 as f64 * self.rate_;
            self.uncertainty_ = self.uncertainty_.max((self.ticks_[k] as f64 - predicted).abs() / self.rate_);
        }
    }

    /// A device time on the timeline.
    pub fn sample(&self, ticks: i64) -> f64 {
        self.sample0_ as f64 + (ticks as f64 - self.ticks0_) / self.rate_
    }

    /// A timeline position in device ticks.
    pub fn ticks(&self, sample: f64) -> i64 {
        (self.ticks0_ + (sample - self.sample0_ as f64) * self.rate_).round() as i64
    }

    /// The fitted rate's departure from nominal.
    pub fn drift_ppm(&self) -> f64 {
        (self.rate_ / self.nominal_ - 1.0) * 1e6
    }

    /// Samples: the largest residual in the window.
    pub fn uncertainty(&self) -> f64 {
        self.uncertainty_
    }

    pub fn generation(&self) -> u32 {
        self.generation_
    }

    /// Forget every reading (a reconnect); generation increases.
    pub fn reset(&mut self) {
        self.count_ = 0;
        self.next_ = 0;
        self.rate_ = self.nominal_;
        self.uncertainty_ = 0.0;
        self.generation_ = self.generation_.wrapping_add(1);
    }
}

/// An input's time: a capture timestamp from the device, or, where it gives none, the earliest time it was received,
/// never presented as a capture time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Capture,
    Receive,
}

#[derive(Clone, Copy, Debug)]
pub struct Input {
    pub source: u32,
    pub sequence: u32,
    pub ticks: i64,
    pub origin: Origin,
}

/// Where an input lands in the block `[start, start + frames)`: delay samples after its time on the timeline (the
/// latency policy). Late inputs cannot change audio already played: the caller applies them at offset 0 or discards
/// them by their type, and reports `late_by`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlacementKind {
    InBlock,
    Late,
    Future,
}

#[derive(Clone, Copy, Debug)]
pub struct Placement {
    pub kind: PlacementKind,
    pub offset: u32,
    pub late_by: u64,
    pub uncertainty: f64, // samples: the clock map's, and the input's origin says what it is of
    pub origin: Origin,
}

pub fn place(inp: &Input, map: &ClockMap, start: u64, frames: u32, delay: u32) -> Placement {
    let mut p = Placement { kind: PlacementKind::InBlock, offset: 0, late_by: 0, uncertainty: map.uncertainty(), origin: inp.origin };
    let at = map.sample(inp.ticks) + delay as f64;
    if at < start as f64 {
        p.kind = PlacementKind::Late;
        p.late_by = (start as f64 - at).ceil() as u64;
    } else if at >= (start + frames as u64) as f64 {
        p.kind = PlacementKind::Future;
    } else {
        p.offset = ((at - start as f64) as u32).min(frames - 1);
    }
    p
}

/// An event for a device, at its presentation deadline on the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputKind {
    NoteOn,
    NoteOff,
    GateOn,
    GateOff,
    Data,
}

#[derive(Clone, Copy, Debug)]
pub struct Output {
    pub endpoint: u32, // < OutputQueue::MAX_ENDPOINTS
    pub deadline: u64,
    pub epoch: u32,
    pub generation: u32,
    pub kind: OutputKind,
    pub channel: u8,
    pub key: u8,
    pub value: u8,
    pub order: u64, // set by the queue: equal deadlines go in the order they were queued
}

impl Default for Output {
    fn default() -> Self {
        Output { endpoint: 0, deadline: 0, epoch: 0, generation: 0, kind: OutputKind::Data, channel: 0, key: 0, value: 0, order: 0 }
    }
}

impl Output {
    pub fn release(&self) -> bool {
        self.kind == OutputKind::NoteOff || self.kind == OutputKind::GateOff
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Queued {
    Ok,
    Full,
    Late,
    StaleEpoch,
    Canceled,
    Invalid,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub queued: u64,
    pub sent: u64,
    pub full: u64,
    pub late: u64,
    pub stale: u64,
    pub canceled: u64,
    pub occupancy: u32,
    pub peak: u32,
}

/// The bounded queue of a device's scheduled outputs, ordered by deadline and then by the order they were queued. A
/// slice of it is kept for releases (note and gate offs), so a full queue still takes them; a late release is sent as
/// soon as it can be, never dropped. It mirrors which notes and gates the device holds, for cancellation and for the
/// releases a lost link needs.
pub struct OutputQueue {
    events_: [Output; Self::CAPACITY as usize],
    size_: u32,
    lead_: u32,
    reserve_: u32,
    epoch_: u32,
    generation_: u32,
    order_: u64,
    held_: [[bool; 16 * 128]; Self::MAX_ENDPOINTS as usize],
    gates_: [[bool; 16 * 128]; Self::MAX_ENDPOINTS as usize],
    stats_: Stats,
}

impl OutputQueue {
    pub const CAPACITY: u32 = 256;
    pub const MAX_ENDPOINTS: u32 = 8;

    /// `lead`: how far ahead of its deadline an event must reach the device; `reserve`: slots kept for releases.
    pub fn new(lead: u32) -> Self {
        Self::with_reserve(lead, 16)
    }

    pub fn with_reserve(lead: u32, reserve: u32) -> Self {
        OutputQueue {
            events_: std::array::from_fn(|_| Output::default()),
            size_: 0,
            lead_: lead,
            reserve_: reserve,
            epoch_: 0,
            generation_: 0,
            order_: 0,
            held_: [[false; 16 * 128]; Self::MAX_ENDPOINTS as usize],
            gates_: [[false; 16 * 128]; Self::MAX_ENDPOINTS as usize],
            stats_: Stats::default(),
        }
    }

    /// `now`: the timeline position the device has been sent up to. A late release is queued at `now + lead`.
    pub fn push(&mut self, mut e: Output, now: u64) -> Queued {
        if e.endpoint >= Self::MAX_ENDPOINTS {
            return Queued::Invalid;
        }
        if e.epoch != self.epoch_ {
            self.stats_.stale += 1;
            return Queued::StaleEpoch;
        }
        if e.generation < self.generation_ {
            self.stats_.canceled += 1;
            return Queued::Canceled;
        }
        if e.deadline < now + self.lead_ as u64 {
            self.stats_.late += 1;
            if !e.release() {
                return Queued::Late;
            }
            e.deadline = now + self.lead_ as u64;
        }
        let free = Self::CAPACITY - self.size_;
        if free == 0 || (!e.release() && free <= self.reserve_) {
            self.stats_.full += 1;
            return Queued::Full;
        }
        e.order = self.order_;
        self.order_ = self.order_.wrapping_add(1);
        self.insert(e);
        self.stats_.queued += 1;
        Queued::Ok
    }

    /// Stop, seek, a tempo change or an edit: events not yet sent with a generation below `generation` and a deadline
    /// at or after the boundary are dropped. The boundary is at least `now + lead`, since what is sent cannot be
    /// recalled. A note or gate already on keeps its release, moved to the boundary. Returns the boundary used.
    /// Later events must carry the new generation.
    pub fn cancel(&mut self, generation: u32, boundary: u64, now: u64) -> u64 {
        let b = std::cmp::max(boundary, now + self.lead_ as u64);
        self.generation_ = std::cmp::max(self.generation_, generation);
        let same_key = |a: &Output, b: &Output| a.endpoint == b.endpoint && a.channel == b.channel && a.key == b.key;
        let mut kept = 0;
        for i in 0..self.size_ as usize {
            let mut e = self.events_[i];
            if e.generation < generation && e.deadline >= b {
                // A release whose note is on at the boundary (sent, or still queued before it) stays, at the boundary.
                let mut on = e.release() && self.held(e.endpoint, e.channel, e.key);
                let mut j = 0;
                while e.release() && !on && j < self.size_ as usize {
                    on = self.events_[j].deadline < b
                        && (self.events_[j].kind == OutputKind::NoteOn || self.events_[j].kind == OutputKind::GateOn)
                        && same_key(&self.events_[j], &e);
                    j += 1;
                }
                if !on {
                    self.stats_.canceled += 1;
                    continue;
                }
                e.deadline = b;
                e.generation = generation;
            }
            self.events_[kept] = e;
            kept += 1;
        }
        // Insertion again in order (std::stable_sort may allocate).
        self.size_ = 0;
        for i in 0..kept {
            let e = self.events_[i];
            self.insert(e);
        }
        b
    }

    /// Hands over every event due by `until` (`now + lead`), in order, to `send`.
    pub fn send<F: FnMut(&Output)>(&mut self, until: u64, mut send: F) -> u32 {
        let mut n = 0;
        while self.size_ != 0 && self.events_[0].deadline <= until {
            let e = self.events_[0];
            self.erase(0);
            self.hold(&e);
            send(&e);
            self.stats_.sent += 1;
            n += 1;
        }
        self.stats_.occupancy = self.size_;
        n
    }

    /// The link to the device is lost: drops every queued event and hands over a release for each note and gate the
    /// device was sent and not released, for the link's return (the device's own watchdog releases them meanwhile).
    /// Later events must carry `epoch`, the new one.
    pub fn disconnect<F: FnMut(&Output)>(&mut self, epoch: u32, mut release: F) -> u32 {
        self.size_ = 0;
        self.stats_.occupancy = 0;
        self.epoch_ = epoch;
        let mut n = 0;
        for e in 0..Self::MAX_ENDPOINTS as usize {
            for i in 0..16 * 128 {
                if self.held_[e][i] {
                    let mut r = Output {
                        endpoint: e as u32,
                        channel: (i / 128) as u8,
                        key: (i % 128) as u8,
                        epoch,
                        kind: if self.gates_[e][i] { OutputKind::GateOff } else { OutputKind::NoteOff },
                        ..Output::default()
                    };
                    r.kind = if self.gates_[e][i] { OutputKind::GateOff } else { OutputKind::NoteOff };
                    self.held_[e][i] = false;
                    self.gates_[e][i] = false;
                    release(&r);
                    n += 1;
                }
            }
        }
        n
    }

    pub fn size(&self) -> u32 {
        self.size_
    }

    pub fn epoch(&self) -> u32 {
        self.epoch_
    }

    pub fn generation(&self) -> u32 {
        self.generation_
    }

    pub fn stats(&self) -> &Stats {
        &self.stats_
    }

    pub fn held(&self, endpoint: u32, channel: u8, key: u8) -> bool {
        endpoint < Self::MAX_ENDPOINTS && self.held_[endpoint as usize][(channel & 15) as usize * 128 + (key & 127) as usize]
    }

    fn insert(&mut self, e: Output) {
        let mut i = self.size_ as usize;
        while i != 0 && (self.events_[i - 1].deadline > e.deadline || (self.events_[i - 1].deadline == e.deadline && self.events_[i - 1].order > e.order)) {
            self.events_[i] = self.events_[i - 1];
            i -= 1;
        }
        self.events_[i] = e;
        self.size_ += 1;
        self.stats_.occupancy = self.size_;
        self.stats_.peak = std::cmp::max(self.stats_.peak, self.size_);
    }

    fn erase(&mut self, index: u32) {
        for i in index + 1..self.size_ {
            self.events_[i as usize - 1] = self.events_[i as usize];
        }
        self.size_ -= 1;
    }

    fn hold(&mut self, e: &Output) {
        if e.kind == OutputKind::Data {
            return;
        }
        let k = (e.channel & 15) as usize * 128 + (e.key & 127) as usize;
        self.held_[e.endpoint as usize][k] = e.kind == OutputKind::NoteOn || e.kind == OutputKind::GateOn;
        self.gates_[e.endpoint as usize][k] = e.kind == OutputKind::GateOn;
    }
}
