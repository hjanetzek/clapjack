// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: AGPL-3.0-or-later

//! JACK MIDI to a plugin's note input, in the dialect its port prefers. A port that prefers CLAP notes gets them with
//! note ids, and MPE as note expressions: the zones from MPE's configuration message, the bend ranges from RPN 0, a
//! member channel's pitch bend, channel pressure and controller 74 as the expressions of the note sounding there, a
//! master channel's as those of every note of its zone (and of the notes that start in it later). A port that prefers
//! MIDI (or MPE as MIDI) gets the bytes as they are, and reads the zones itself.
//!
//! The rules follow zynthian-omx's CLAP stage (omx-clap-core `clap_stage.h`, `omx_clap_note_in_ids`), so a plugin
//! behaves the same in both hosts. Besides those: a channel outside the zones has its own bend range (RPN 0, default
//! 2 semitones), where the stage keeps 2.
//!
//! The audio thread's: fixed arrays, nothing allocated, no lock.

use clap_sys::events::*;
use clap_sys::ext::note_ports::*;
use oscairn_clap_host::event::Event;
use std::mem::size_of;

/// Note ids at once (sounding, or ended and waiting for the plugin's NOTE_END)
pub const NOTE_IDS: usize = 256;
/// How long an id waits for its NOTE_END after its note off, for a plugin that never sends one
pub const NOTE_ID_HOLD_SECONDS: f64 = 2.0;
/// MPE's default bend ranges, in semitones: a zone's member channels, its master channel
pub const MPE_MEMBER_BEND: f64 = 48.0;
pub const MPE_MASTER_BEND: f64 = 2.0;
/// MIDI's default bend range of a channel outside the zones
pub const BEND: f64 = 2.0;

const NONE: i32 = -1;
/// key_id of a key whose note on found no free id: its note off is dropped
const SKIPPED: i32 = -2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Free,
    Held,
    Released,
}

#[derive(Clone, Copy)]
struct Slot {
    state: State,
    /// The plugin sent its NOTE_END while the key was held: free at the note off
    ended: bool,
    channel: u8,
    key: u8,
    released_at: i64,
    /// The note's id from the note ring (zynthian's, > NOTE_IDS), the one its events carry; NONE: clapjack's own (the
    /// slot's index)
    ext: i32,
}

#[derive(Clone, Copy, Default)]
struct Zone {
    /// Member channels, 0: no zone
    members: u32,
    master_bend: f64,
    member_bend: f64,
    /// The master's last bend (semitones), pressure, brightness, when it sent one since the zone was set
    master: [Option<f64>; 3],
}

const EXPRESSIONS: [clap_note_expression; 3] = [CLAP_NOTE_EXPRESSION_TUNING, CLAP_NOTE_EXPRESSION_PRESSURE, CLAP_NOTE_EXPRESSION_BRIGHTNESS];

/// A voice the plugin ended (its NOTE_END), or one whose NOTE_END never came within NOTE_ID_HOLD_SECONDS of its note
/// off: the note's id (clapjack's; -1 for a plugin given MIDI), and the channel and key it was played on
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct End {
    pub id: i32,
    pub channel: i16,
    pub key: i16,
    /// The hold ran out (no NOTE_END): the voice may still sound
    pub timeout: bool,
}

/// Ends one block may report, at most (more: counted in `lost`)
pub const ENDS_PER_BLOCK: usize = 512;

/// What a port's dialects make of MIDI
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// As it is: the port prefers MIDI or MPE, or takes no CLAP notes (or there is no note port)
    Raw,
    /// CLAP notes and expressions; with `also_midi`, what has no CLAP form goes on as MIDI
    Clap { also_midi: bool },
}

impl Mode {
    /// The mode for a port's (supported, preferred) dialects: its preferred one when that is CLAP, MIDI or MPE and
    /// supported, else CLAP when supported, else raw.
    pub fn of(dialects: Option<(u32, u32)>) -> Mode {
        let Some((supported, preferred)) = dialects else { return Mode::Raw };
        let usable = CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI | CLAP_NOTE_DIALECT_MIDI_MPE;
        let chosen = if preferred & supported & usable != 0 && preferred.count_ones() == 1 {
            preferred
        } else if supported & CLAP_NOTE_DIALECT_CLAP != 0 {
            CLAP_NOTE_DIALECT_CLAP
        } else {
            CLAP_NOTE_DIALECT_MIDI
        };
        if chosen == CLAP_NOTE_DIALECT_CLAP {
            Mode::Clap { also_midi: supported & CLAP_NOTE_DIALECT_MIDI != 0 }
        } else {
            Mode::Raw
        }
    }
}

/// One note input's notes, ids and MPE zones
pub struct NoteIn {
    mode: Mode,
    key_id: [[i32; 128]; 16],
    /// The id of the newest note held on each channel: the one an MPE member channel's expressions address
    chan_id: [i32; 16],
    slots: [Slot; NOTE_IDS],
    free: [u16; NOTE_IDS],
    n_free: usize,
    /// The selected RPN of each channel (MSB, LSB); 127, 127 none
    rpn: [[u8; 2]; 16],
    /// The lower zone (master channel 1), the upper (master channel 16)
    zones: [Zone; 2],
    /// The bend range of each channel outside the zones
    bend: [f64; 16],
    /// Frames since the start, at the start of this block
    now: i64,
    hold: i64,
    /// Note ons without a free id, and messages with no form in the port's dialect, or no room in the block
    pub skipped: u64,
    pub unmappable: u64,
    pub dropped: u64,
    /// This block's ends (take_ends), and the ends there was no room for
    ends: [End; ENDS_PER_BLOCK],
    n_ends: usize,
    pub lost: u64,
    /// Notes come from the note ring (ring_note): JACK MIDI's note ons and offs are skipped
    ring: bool,
    /// JACK MIDI note ons and offs skipped while the ring gives the notes
    pub ignored: u64,
    /// The ring's expression and modulation records for an id with no note here (none yet, or ended), or for a
    /// parameter that takes no per-note modulation, or for a port that takes MIDI
    pub unknown: u64,
}

impl NoteIn {
    pub fn new(mode: Mode, rate: f64) -> Box<NoteIn> {
        let free_slot = Slot { state: State::Free, ended: false, channel: 0, key: 0, released_at: 0, ext: NONE };
        let mut n = Box::new(NoteIn {
            mode,
            key_id: [[NONE; 128]; 16],
            chan_id: [NONE; 16],
            slots: [free_slot; NOTE_IDS],
            free: [0; NOTE_IDS],
            n_free: NOTE_IDS,
            rpn: [[127; 2]; 16],
            zones: [Zone::default(); 2],
            bend: [BEND; 16],
            now: 0,
            hold: (rate * NOTE_ID_HOLD_SECONDS) as i64,
            skipped: 0,
            unmappable: 0,
            dropped: 0,
            ends: [End::default(); ENDS_PER_BLOCK],
            n_ends: 0,
            lost: 0,
            ring: false,
            ignored: 0,
            unknown: 0,
        });
        // Taken from the top: id 0 first
        for (i, f) in n.free.iter_mut().enumerate() {
            *f = (NOTE_IDS - 1 - i) as u16;
        }
        n
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Whether the notes come from the note ring (ring_note) and JACK MIDI's note ons and offs are skipped. Its other
    /// messages still count: expressions of an MPE member channel address the ring's note sounding there.
    pub fn set_ring(&mut self, ring: bool) {
        self.ring = ring;
    }

    /// The id the plugin knows a slot's note by: the ring's, else the slot's index (NONE and SKIPPED as they are)
    fn public(&self, id: i32) -> i32 {
        match usize::try_from(id) {
            Ok(i) if i < NOTE_IDS && self.slots[i].ext >= 0 => self.slots[i].ext,
            _ => id,
        }
    }

    /// The slot of a note the plugin knows by `id`: its own index, or the one holding the ring's id
    fn slot_of(&self, id: i32) -> Option<usize> {
        let i = usize::try_from(id).ok()?;
        if i < NOTE_IDS {
            return (self.slots[i].ext < 0).then_some(i);
        }
        (0..NOTE_IDS).find(|&j| self.slots[j].ext == id && self.slots[j].state != State::Free)
    }

    /// The ids sounding or waiting for their NOTE_END
    pub fn ids_in_use(&self) -> usize {
        NOTE_IDS - self.n_free
    }

    /// Before a block's MIDI: ids whose NOTE_END didn't come within NOTE_ID_HOLD_SECONDS are free again (reported as
    /// timeouts); the last block's ends are gone
    pub fn begin_block(&mut self) {
        self.n_ends = 0;
        for i in 0..NOTE_IDS {
            if self.slots[i].state == State::Released && self.now - self.slots[i].released_at >= self.hold {
                let s = self.slots[i];
                self.report(End { id: self.public(i as i32), channel: s.channel.into(), key: s.key.into(), timeout: true });
                self.free_id(i);
            }
        }
    }

    /// The ends of this block so far: the plugin's NOTE_END events, and the holds that ran out
    pub fn take_ends(&self) -> &[End] {
        &self.ends[..self.n_ends]
    }

    /// The ends lost for want of room since the last call
    pub fn take_lost(&mut self) -> u64 {
        std::mem::take(&mut self.lost)
    }

    fn report(&mut self, end: End) {
        if self.n_ends == ENDS_PER_BLOCK {
            self.lost += 1;
        } else {
            self.ends[self.n_ends] = end;
            self.n_ends += 1;
        }
    }

    /// After the block: its frames, and the plugin's NOTE_END events (from its output events)
    pub fn end_block(&mut self, frames: u32, output: &[Event]) {
        for e in output {
            let h = e.header();
            if h.space_id == CLAP_CORE_EVENT_SPACE_ID && h.type_ == CLAP_EVENT_NOTE_END && h.size as usize >= size_of::<clap_event_note>() {
                let n = e.get::<clap_event_note>();
                self.note_end_at(n.note_id, n.channel, n.key);
            }
        }
        self.now += i64::from(frames);
    }

    /// The plugin ended the voice of `id`
    pub fn note_end(&mut self, id: i32) {
        self.note_end_at(id, -1, -1);
    }

    /// The plugin ended the voice of `id` (NOTE_END), played on `channel` and `key`: reported once, with the channel
    /// and key of clapjack's own note for an id of its own; as it came for -1 (a plugin given MIDI, or a note without
    /// an id); an id with no note (ended already) changes nothing
    pub fn note_end_at(&mut self, id: i32, channel: i16, key: i16) {
        if id < 0 {
            self.report(End { id: NONE, channel, key, timeout: false });
            return;
        }
        let Some(i) = self.slot_of(id) else { return };
        let s = self.slots[i];
        let end = End { id, channel: s.channel.into(), key: s.key.into(), timeout: false };
        match s.state {
            State::Released => {
                self.report(end);
                self.free_id(i);
            }
            State::Held if !s.ended => {
                self.report(end); // the sound ended while the key is held: its note off frees the id
                self.slots[i].ended = true;
            }
            State::Held | State::Free => {}
        }
    }

    fn free_id(&mut self, i: usize) {
        self.slots[i].state = State::Free;
        self.free[self.n_free] = i as u16;
        self.n_free += 1;
    }

    fn take_id(&mut self, channel: u8, key: u8) -> i32 {
        if self.n_free == 0 {
            return NONE;
        }
        self.n_free -= 1;
        let i = self.free[self.n_free] as usize;
        self.slots[i] = Slot { state: State::Held, ended: false, channel, key, released_at: 0, ext: NONE };
        i as i32
    }

    /// The note of `id` is off at `frame`: it waits for its NOTE_END, or is free at once when that came already
    fn release_id(&mut self, id: i32, frame: u32) {
        let i = id as usize;
        let (channel, key) = (self.slots[i].channel as usize, self.slots[i].key as usize);
        if self.key_id[channel][key] == id {
            self.key_id[channel][key] = NONE;
        }
        if self.chan_id[channel] == id {
            self.chan_id[channel] = NONE;
        }
        if self.slots[i].ended {
            self.free_id(i);
        } else {
            self.slots[i].state = State::Released;
            self.slots[i].released_at = self.now + i64::from(frame);
        }
    }

    /// One MIDI message at `frame` of the block, as the events the port takes, handed to `out` (false: the block is
    /// full). `port`: the note port's index.
    pub fn midi(&mut self, frame: u32, data: &[u8], port: u16, out: &mut impl FnMut(Event) -> bool) {
        if data.is_empty() || data[0] < 0x80 || data[0] >= 0xf0 || data.len() > 3 {
            return; // system messages and sysex are not this one's (to_event passes them on as before)
        }
        let raw = |out: &mut dyn FnMut(Event) -> bool| out(Event::midi(data[0], *data.get(1).unwrap_or(&0), *data.get(2).unwrap_or(&0), frame, port));
        let Mode::Clap { also_midi } = self.mode else {
            if self.ring && (data[0] & 0xe0) == 0x80 {
                self.ignored += 1; // a note on or off: the ring gives them
                return;
            }
            if !raw(out) {
                self.dropped += 1;
            }
            return;
        };
        let (kind, channel) = (data[0] & 0xf0, data[0] & 0x0f);
        let byte = |i: usize| data.get(i).copied().unwrap_or(0) & 0x7f;
        let port = i32::from(port);

        if (kind == 0x80 || kind == 0x90) && data.len() == 3 {
            if self.ring {
                self.ignored += 1; // the ring gives the notes (JACK MIDI's are their copies)
                return;
            }
            let on = kind == 0x90 && byte(2) != 0;
            self.note(frame, channel, byte(1), byte(2), on, port, out);
            return;
        }
        if kind == 0xb0 && data.len() == 3 {
            if self.rpn(channel, byte(1), byte(2)) && !also_midi {
                return; // the host read it, and the port takes no MIDI
            }
            if byte(1) == 120 || byte(1) >= 123 {
                self.release_channel(frame, channel);
            }
        }
        if self.mpe(frame, kind, channel, data, port, out) {
            return;
        }
        if also_midi {
            if !raw(out) {
                self.dropped += 1;
            }
            return;
        }
        let sent = match kind {
            // All sound off, all notes off (and 124 to 127, which imply it): every key of the channel
            0xb0 if data.len() == 3 && (byte(1) == 120 || byte(1) >= 123) => {
                let kind = if byte(1) == 120 { CLAP_EVENT_NOTE_CHOKE } else { CLAP_EVENT_NOTE_OFF };
                out(note_event(kind, frame, NONE, port, channel.into(), -1, 0.0))
            }
            0xe0 if data.len() == 3 => {
                let value = bend(data) * self.bend[channel as usize];
                out(expression(CLAP_NOTE_EXPRESSION_TUNING, frame, NONE, port, channel.into(), -1, value))
            }
            0xd0 if data.len() == 2 => out(expression(CLAP_NOTE_EXPRESSION_PRESSURE, frame, NONE, port, channel.into(), -1, f64::from(byte(1)) / 127.0)),
            0xa0 if data.len() == 3 => {
                // Poly pressure: one key, under its note's id
                let id = self.public(self.key_id[channel as usize][byte(1) as usize].max(NONE));
                out(expression(CLAP_NOTE_EXPRESSION_PRESSURE, frame, id, port, channel.into(), byte(1).into(), f64::from(byte(2)) / 127.0))
            }
            _ => {
                self.unmappable += 1; // a controller, a program change: no CLAP note event carries it
                return;
            }
        };
        if !sent {
            self.dropped += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn note(&mut self, frame: u32, channel: u8, key: u8, velocity: u8, on: bool, port: i32, out: &mut impl FnMut(Event) -> bool) {
        let (c, k) = (channel as usize, key as usize);
        let v = f64::from(velocity) / 127.0;
        let id = self.key_id[c][k];
        if !on {
            if id == SKIPPED {
                self.key_id[c][k] = NONE; // its note on never reached the plugin
                return;
            }
            // A note off with no room keeps its key held, so a later one still ends it
            if out(note_event(CLAP_EVENT_NOTE_OFF, frame, self.public(id), port, channel.into(), key.into(), v)) {
                if id >= 0 {
                    self.release_id(id, frame);
                }
            } else {
                self.dropped += 1;
            }
            return;
        }
        if id >= 0 {
            // The key again while it sounds: the old note ends first, so no voice is left without its note off
            if !out(note_event(CLAP_EVENT_NOTE_OFF, frame, self.public(id), port, channel.into(), key.into(), 0.0)) {
                self.dropped += 1;
                return;
            }
            self.release_id(id, frame);
        }
        let id = self.take_id(channel, key);
        if id < 0 {
            self.key_id[c][k] = SKIPPED;
            self.skipped += 1;
            return;
        }
        if !out(note_event(CLAP_EVENT_NOTE_ON, frame, id, port, channel.into(), key.into(), v)) {
            self.free_id(id as usize);
            self.dropped += 1;
            return;
        }
        self.key_id[c][k] = id;
        self.chan_id[c] = id;
        self.master_to(frame, id, channel, key, port, out);
    }

    /// A note of a zone's member channel starts with what the master sent
    fn master_to(&mut self, frame: u32, id: i32, channel: u8, key: u8, port: i32, out: &mut impl FnMut(Event) -> bool) {
        if let Some((zi, true)) = self.role(channel) {
            let public = self.public(id);
            for (x, value) in self.zones[zi].master.into_iter().enumerate() {
                if let Some(value) = value {
                    if !out(expression(EXPRESSIONS[x], frame, public, port, channel.into(), key.into(), value)) {
                        self.dropped += 1;
                    }
                }
            }
        }
    }

    /// The slot of the ring's note `id` while it sounds (held, or released and waiting for its NOTE_END)
    fn ring_slot(&self, id: i32) -> Option<usize> {
        (id > 0).then(|| (0..NOTE_IDS).find(|&j| self.slots[j].ext == id && self.slots[j].state != State::Free)).flatten()
    }

    /// The ring's note `id`'s expression (`kind` 0 tuning in semitones, 1 pressure, 2 brightness, as zynring's
    /// ZYNRING_EXPR_*) at `frame`, addressed by its id, channel and key; skipped (counted) for an id with no note here
    pub fn ring_expression(&mut self, frame: u32, id: i32, kind: usize, value: f64, port: u16, out: &mut impl FnMut(Event) -> bool) {
        let (Some(i), Some(&x), Mode::Clap { .. }) = (self.ring_slot(id), EXPRESSIONS.get(kind), self.mode) else {
            self.unknown += 1;
            return;
        };
        let s = self.slots[i];
        if !out(expression(x, frame, id, i32::from(port), s.channel.into(), s.key.into(), value)) {
            self.dropped += 1;
        }
    }

    /// The ring's note `id`'s modulation of parameter `param` (the note's offset, in the parameter's units) at
    /// `frame`: CLAP's PARAM_MOD with the note's id, channel and key; skipped (counted) for an id with no note here
    #[allow(clippy::too_many_arguments)]
    pub fn ring_param_mod(&mut self, frame: u32, id: i32, param: u32, amount: f64, port: u16, out: &mut impl FnMut(Event) -> bool) {
        let (Some(i), Mode::Clap { .. }) = (self.ring_slot(id), self.mode) else {
            self.unknown += 1;
            return;
        };
        let s = self.slots[i];
        let e = Event::from(&clap_event_param_mod {
            header: clap_event_header {
                size: size_of::<clap_event_param_mod>() as u32,
                time: frame,
                space_id: CLAP_CORE_EVENT_SPACE_ID,
                type_: CLAP_EVENT_PARAM_MOD,
                flags: 0,
            },
            param_id: param,
            cookie: std::ptr::null_mut(),
            note_id: id,
            port_index: port as i16,
            channel: s.channel.into(),
            key: s.key.into(),
            amount,
        });
        if !out(e) {
            self.dropped += 1;
        }
    }

    /// A note on or off from the note ring at `frame`, as the port takes it: its `id` (the ring's, zynthian's; 0 or
    /// less: none) is the CLAP note id its events carry and the plugin's NOTE_END comes back with, and two notes of one
    /// key are two notes. A note off finds its note by the id, not by the key. Without an id, or for a port that takes
    /// MIDI, it is a note as JACK MIDI's are.
    pub fn ring_note(&mut self, frame: u32, data: &[u8], id: i32, port: u16, out: &mut impl FnMut(Event) -> bool) {
        if data.len() != 3 || !matches!(data[0] & 0xf0, 0x80 | 0x90) {
            return;
        }
        let (channel, key, velocity) = (data[0] & 0x0f, data[1] & 0x7f, data[2] & 0x7f);
        let on = data[0] & 0xf0 == 0x90 && velocity != 0;
        if self.mode == Mode::Raw {
            if !out(Event::midi(data[0], key, velocity, frame, port)) {
                self.dropped += 1;
            }
            return;
        }
        let port = i32::from(port);
        if id <= 0 {
            self.note(frame, channel, key, velocity, on, port, out);
            return;
        }
        let v = f64::from(velocity) / 127.0;
        if !on {
            let Some(i) = (0..NOTE_IDS).find(|&j| self.slots[j].ext == id && self.slots[j].state == State::Held) else {
                return; // its note on never reached the plugin (no free id, no room), or it is off already
            };
            if out(note_event(CLAP_EVENT_NOTE_OFF, frame, id, port, channel.into(), key.into(), v)) {
                self.release_id(i as i32, frame);
            } else {
                self.dropped += 1;
            }
            return;
        }
        let slot = self.take_id(channel, key);
        if slot < 0 {
            self.skipped += 1;
            return;
        }
        self.slots[slot as usize].ext = id;
        if !out(note_event(CLAP_EVENT_NOTE_ON, frame, id, port, channel.into(), key.into(), v)) {
            self.free_id(slot as usize);
            self.dropped += 1;
            return;
        }
        let (c, k) = (channel as usize, key as usize);
        self.key_id[c][k] = slot; // poly pressure and member channel expressions address the newest
        self.chan_id[c] = slot;
        self.master_to(frame, slot, channel, key, port, out);
    }

    /// Every note of `channel` is off (all notes off, all sound off): the plugin ends them itself
    fn release_channel(&mut self, frame: u32, channel: u8) {
        for i in 0..NOTE_IDS {
            if self.slots[i].state == State::Held && self.slots[i].channel == channel {
                self.release_id(i as i32, frame);
            }
        }
        for id in self.key_id[channel as usize].iter_mut() {
            if *id == SKIPPED {
                *id = NONE;
            }
        }
    }

    /// The zone `channel` is in, and whether it is a member (else the master); None outside the zones
    fn role(&self, channel: u8) -> Option<(usize, bool)> {
        for (zi, zone) in self.zones.iter().enumerate() {
            let m = zone.members;
            if m == 0 {
                continue;
            }
            if channel == if zi == 0 { 0 } else { 15 } {
                return Some((zi, false));
            }
            if is_member(zi, m, channel) {
                return Some((zi, true));
            }
        }
        None
    }

    /// Zone `zi` with `members` member channels (0: none). Its ranges are MPE's defaults again and the master's
    /// values are forgotten; the other zone keeps the channels this one leaves (both share channels 2 to 15).
    fn take_zone(&mut self, zi: usize, members: u32) {
        let members = members.min(15);
        self.zones[zi] = Zone::default();
        if members == 0 {
            return;
        }
        self.zones[zi] = Zone { members, master_bend: MPE_MASTER_BEND, member_bend: MPE_MEMBER_BEND, master: [None; 3] };
        let room = if members >= 15 { 0 } else { 14 - members };
        let other = &mut self.zones[1 - zi];
        if other.members > room {
            if room == 0 {
                *other = Zone::default();
            } else {
                other.members = room;
            }
        }
    }

    /// A controller of the RPN protocol (101 and 100 select, 6 and 38 set): RPN 0 (bend range: semitones from 6,
    /// cents from 38) of a zone's master, its members or a channel outside the zones; RPN 6 on channel 1 or 16, MPE's
    /// configuration message (its value the member channels of the lower or upper zone). True when it was read.
    fn rpn(&mut self, channel: u8, cc: u8, value: u8) -> bool {
        let c = channel as usize;
        if cc == 101 || cc == 100 {
            self.rpn[c][usize::from(cc == 100)] = value;
            return true;
        }
        if (cc != 6 && cc != 38) || self.rpn[c][0] != 0 {
            return false;
        }
        if self.rpn[c][1] == 6 && cc == 6 && (channel == 0 || channel == 15) {
            self.take_zone(usize::from(channel == 15), value.into());
            return true;
        }
        if self.rpn[c][1] != 0 {
            return false;
        }
        let range = match self.role(channel) {
            Some((zi, false)) => &mut self.zones[zi].master_bend,
            Some((zi, true)) => &mut self.zones[zi].member_bend,
            None => &mut self.bend[c],
        };
        *range = if cc == 6 { f64::from(value) } else { range.floor() + f64::from(value) / 100.0 };
        true
    }

    /// A zone channel's pitch bend, channel pressure or controller 74 as note expressions; true when it was one
    fn mpe(&mut self, frame: u32, kind: u8, channel: u8, data: &[u8], port: i32, out: &mut impl FnMut(Event) -> bool) -> bool {
        let Some((zi, member)) = self.role(channel) else { return false };
        let zone = self.zones[zi];
        let (x, value) = match kind {
            0xe0 if data.len() == 3 => (0, bend(data) * if member { zone.member_bend } else { zone.master_bend }),
            0xd0 if data.len() == 2 => (1, f64::from(data[1] & 0x7f) / 127.0),
            0xb0 if data.len() == 3 && data[1] == 74 => (2, f64::from(data[2] & 0x7f) / 127.0),
            _ => return false,
        };
        if member {
            // The note sounding on the member channel (the whole channel when none does)
            let id = self.chan_id[channel as usize];
            let key = if id >= 0 { i32::from(self.slots[id as usize].key) } else { -1 };
            if !out(expression(EXPRESSIONS[x], frame, self.public(id), port, channel.into(), key, value)) {
                self.dropped += 1;
            }
            return true;
        }
        // The master: every note of its zone, now and when they start
        self.zones[zi].master[x] = Some(value);
        for i in 0..NOTE_IDS {
            let s = self.slots[i];
            if s.state == State::Held && is_member(zi, zone.members, s.channel) && !out(expression(EXPRESSIONS[x], frame, self.public(i as i32), port, s.channel.into(), s.key.into(), value)) {
                self.dropped += 1;
            }
        }
        true
    }
}

/// Whether `channel` is a member of zone `zi` (0 lower: from channel 2 up; 1 upper: from 15 down) of `members`
fn is_member(zi: usize, members: u32, channel: u8) -> bool {
    if zi == 0 {
        channel >= 1 && u32::from(channel) <= members
    } else {
        channel <= 14 && u32::from(channel) + members >= 15
    }
}

/// A pitch bend message's value, -1 to just under 1
fn bend(data: &[u8]) -> f64 {
    f64::from((i32::from(data[2] & 0x7f) << 7 | i32::from(data[1] & 0x7f)) - 8192) / 8192.0
}

fn note_event(kind: u16, frame: u32, id: i32, port: i32, channel: i32, key: i32, velocity: f64) -> Event {
    let mut e = Event::note(true, key, velocity, frame, channel, port, id);
    e.header_mut().type_ = kind;
    e
}

fn expression(id: clap_note_expression, frame: u32, note_id: i32, port: i32, channel: i32, key: i32, value: f64) -> Event {
    Event::from(&clap_event_note_expression {
        header: clap_event_header {
            size: size_of::<clap_event_note_expression>() as u32,
            time: frame,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            type_: CLAP_EVENT_NOTE_EXPRESSION,
            flags: 0,
        },
        expression_id: id,
        note_id,
        port_index: port as i16,
        channel: channel as i16,
        key: key as i16,
        value,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAP_ONLY: Mode = Mode::Clap { also_midi: false };

    /// What `midi` made of the messages, as (type, note id, channel, key, value) per event
    fn run(n: &mut NoteIn, messages: &[&[u8]]) -> Vec<(u16, i32, i16, i16, f64)> {
        let mut got = Vec::new();
        for m in messages {
            n.midi(0, m, 0, &mut |e: Event| {
                got.push(describe(&e));
                true
            });
        }
        got
    }

    fn describe(e: &Event) -> (u16, i32, i16, i16, f64) {
        let h = *e.header();
        match h.type_ {
            CLAP_EVENT_NOTE_EXPRESSION => {
                let x: clap_event_note_expression = e.get();
                (h.type_ | (x.expression_id as u16) << 8, x.note_id, x.channel, x.key, x.value)
            }
            CLAP_EVENT_MIDI => {
                let m: clap_event_midi = e.get();
                (h.type_, -1, -1, -1, f64::from(m.data[0]))
            }
            _ => {
                let x: clap_event_note = e.get();
                (h.type_, x.note_id, x.channel, x.key, x.velocity)
            }
        }
    }

    const fn expr(x: clap_note_expression) -> u16 {
        CLAP_EVENT_NOTE_EXPRESSION | (x as u16) << 8
    }
    const TUNING: u16 = expr(CLAP_NOTE_EXPRESSION_TUNING);
    const PRESSURE: u16 = expr(CLAP_NOTE_EXPRESSION_PRESSURE);
    const BRIGHTNESS: u16 = expr(CLAP_NOTE_EXPRESSION_BRIGHTNESS);
    /// MPE's configuration message: `members` member channels of the lower zone (master channel 1)
    const LOWER_15: [&[u8]; 3] = [&[0xb0, 101, 0], &[0xb0, 100, 6], &[0xb0, 6, 15]];

    /// What `ring_note` made of the ring's notes (message, id)
    fn ring(n: &mut NoteIn, notes: &[(&[u8], i32)]) -> Vec<(u16, i32, i16, i16, f64)> {
        let mut got = Vec::new();
        for (m, id) in notes {
            n.ring_note(0, m, *id, 0, &mut |e: Event| {
                got.push(describe(&e));
                true
            });
        }
        got
    }

    /// Two of zynthian's note ids (origin 1 and 2, in bits 28 to 30)
    const A: i32 = 1 << 28 | 5;
    const B: i32 = 2 << 28 | 9;

    #[test]
    fn ring_notes_carry_their_own_ids() {
        let mut n = NoteIn::new(CLAP_ONLY, 1000.0);
        let v = 100.0 / 127.0;
        // Two notes of one key are two notes; each note off finds its own by the id
        assert_eq!(ring(&mut n, &[(&[0x90, 60, 100], A), (&[0x90, 60, 100], B), (&[0x80, 60, 0], A)]), [
            (CLAP_EVENT_NOTE_ON, A, 0, 60, v),
            (CLAP_EVENT_NOTE_ON, B, 0, 60, v),
            (CLAP_EVENT_NOTE_OFF, A, 0, 60, 0.0),
        ]);
        assert_eq!(n.ids_in_use(), 2, "A waits for its NOTE_END, B sounds");
        // The plugin's NOTE_END comes back with the ring's id, its channel and key
        n.begin_block();
        n.end_block(64, &[end_of(A, 0, 60)]);
        assert_eq!(n.take_ends(), [End { id: A, channel: 0, key: 60, timeout: false }]);
        assert_eq!(n.ids_in_use(), 1);
        // A note off whose note is off already, or never was, sends nothing
        assert!(ring(&mut n, &[(&[0x80, 60, 0], A), (&[0x80, 61, 0], 1 << 28 | 77)]).is_empty());
        // No NOTE_END: the hold runs out, reported with the ring's id
        ring(&mut n, &[(&[0x90, 60, 0], B)]); // velocity 0: a note off
        n.end_block(2000, &[]);
        n.begin_block();
        assert_eq!(n.take_ends(), [End { id: B, channel: 0, key: 60, timeout: true }]);
        assert_eq!(n.ids_in_use(), 0);
        // Without an id: a note as JACK MIDI's, under clapjack's own id
        let own = ring(&mut n, &[(&[0x91, 62, 100], 0)]);
        assert!(matches!(own[..], [(CLAP_EVENT_NOTE_ON, id, 1, 62, _)] if (0..NOTE_IDS as i32).contains(&id)), "{own:?}");
    }

    #[test]
    fn ring_expressions_and_modulation_address_their_note() {
        let mut n = NoteIn::new(CLAP_ONLY, 1000.0);
        let mut got = Vec::new();
        ring(&mut n, &[(&[0x93, 60, 100], A)]);
        n.ring_expression(5, A, 0, 12.0, 0, &mut |e: Event| {
            got.push(describe(&e));
            true
        });
        n.ring_expression(6, A, 2, 0.25, 0, &mut |e: Event| {
            got.push(describe(&e));
            true
        });
        assert_eq!(got, [(TUNING, A, 3, 60, 12.0), (BRIGHTNESS, A, 3, 60, 0.25)], "its id, channel and key");
        let mut m = None;
        n.ring_param_mod(7, A, 1026, -0.4, 0, &mut |e: Event| {
            m = Some(e.get::<clap_event_param_mod>());
            true
        });
        let m = m.expect("a PARAM_MOD");
        assert_eq!((m.header.type_, m.header.time, m.param_id, m.note_id, m.channel, m.key, m.amount), (CLAP_EVENT_PARAM_MOD, 7, 1026, A, 3, 60, -0.4));
        // Released and waiting for its NOTE_END: still addressed (its release may still move)
        ring(&mut n, &[(&[0x83, 60, 0], A)]);
        let mut sent = 0;
        n.ring_expression(8, A, 1, 0.5, 0, &mut |_| {
            sent += 1;
            true
        });
        assert_eq!((sent, n.unknown), (1, 0));
        // An id with no note here (none, or ended): skipped and counted
        n.end_block(64, &[end_of(A, 3, 60)]);
        n.ring_expression(9, A, 1, 0.5, 0, &mut |_| panic!("ended"));
        n.ring_param_mod(9, B, 1026, 0.1, 0, &mut |_| panic!("never played"));
        n.ring_expression(9, 0, 1, 0.5, 0, &mut |_| panic!("no id"));
        assert_eq!(n.unknown, 3);
        // A port that takes MIDI has no per-note form for them
        let mut raw = NoteIn::new(Mode::Raw, 1000.0);
        ring(&mut raw, &[(&[0x90, 60, 100], A)]);
        raw.ring_expression(0, A, 0, 1.0, 0, &mut |_| panic!("MIDI port"));
        assert_eq!(raw.unknown, 1);
    }

    #[test]
    fn with_the_ring_jack_notes_are_skipped_and_expressions_address_the_rings() {
        let mut n = NoteIn::new(CLAP_ONLY, 48000.0);
        n.set_ring(true);
        assert!(run(&mut n, &LOWER_15).is_empty());
        assert!(run(&mut n, &[&[0x91, 60, 100], &[0x81, 60, 0]]).is_empty(), "JACK's copies of the ring's notes");
        assert_eq!(n.ignored, 2);
        ring(&mut n, &[(&[0x91, 60, 100], A)]);
        assert_eq!(run(&mut n, &[&[0xe1, 0, 0x50], &[0xa1, 60, 127]]), [
            (TUNING, A, 1, 60, 0.25 * MPE_MEMBER_BEND), // the member channel's note: the ring's
            (PRESSURE, A, 1, 60, 1.0),                  // poly pressure on its key
        ]);
        n.set_ring(false);
        assert_eq!(run(&mut n, &[&[0x92, 64, 100]]).len(), 1, "without the ring JACK's notes play again");
        // A port that takes MIDI: the ring's notes as MIDI, JACK's skipped
        let mut raw = NoteIn::new(Mode::Raw, 48000.0);
        raw.set_ring(true);
        assert!(run(&mut raw, &[&[0x90, 60, 100]]).is_empty());
        assert_eq!(ring(&mut raw, &[(&[0x90, 60, 100], A)]), [(CLAP_EVENT_MIDI, -1, -1, -1, f64::from(0x90))]);
        assert_eq!(run(&mut raw, &[&[0xb0, 7, 100]]).len(), 1, "other MIDI still goes");
    }

    #[test]
    fn dialects_choose_the_mode() {
        let (clap, midi, mpe) = (CLAP_NOTE_DIALECT_CLAP, CLAP_NOTE_DIALECT_MIDI, CLAP_NOTE_DIALECT_MIDI_MPE);
        assert_eq!(Mode::of(None), Mode::Raw);
        assert_eq!(Mode::of(Some((clap, clap))), CLAP_ONLY);
        assert_eq!(Mode::of(Some((clap | midi, clap))), Mode::Clap { also_midi: true });
        assert_eq!(Mode::of(Some((clap | midi, midi))), Mode::Raw);
        assert_eq!(Mode::of(Some((clap | mpe, mpe))), Mode::Raw);
        assert_eq!(Mode::of(Some((midi, midi))), Mode::Raw);
        // A preferred dialect it doesn't support (or MIDI 2.0, which this host doesn't speak): CLAP when it can
        assert_eq!(Mode::of(Some((clap | CLAP_NOTE_DIALECT_MIDI2, CLAP_NOTE_DIALECT_MIDI2))), CLAP_ONLY);
        assert_eq!(Mode::of(Some((clap, midi))), CLAP_ONLY);
    }

    #[test]
    fn raw_passes_the_bytes() {
        let mut n = NoteIn::new(Mode::Raw, 48000.0);
        let got = run(&mut n, &[&[0x90, 60, 100], &[0xe1, 0, 64], &[0xb0, 1, 2]]);
        assert_eq!(got.iter().map(|e| (e.0, e.4)).collect::<Vec<_>>(), [(CLAP_EVENT_MIDI, 144.0), (CLAP_EVENT_MIDI, 225.0), (CLAP_EVENT_MIDI, 176.0)]);
    }

    #[test]
    fn notes_carry_ids_and_their_note_off_the_same() {
        let mut n = NoteIn::new(CLAP_ONLY, 48000.0);
        let got = run(&mut n, &[&[0x90, 60, 127], &[0x90, 64, 64], &[0x80, 60, 0], &[0x90, 64, 0]]);
        assert_eq!(got, [
            (CLAP_EVENT_NOTE_ON, 0, 0, 60, 1.0),
            (CLAP_EVENT_NOTE_ON, 1, 0, 64, 64.0 / 127.0),
            (CLAP_EVENT_NOTE_OFF, 0, 0, 60, 0.0),
            (CLAP_EVENT_NOTE_OFF, 1, 0, 64, 0.0), // a note on of velocity 0 is a note off
        ]);
        assert_eq!(n.ids_in_use(), 2, "released ids wait for their NOTE_END");
    }

    #[test]
    fn a_key_again_ends_its_old_note_first() {
        let mut n = NoteIn::new(CLAP_ONLY, 48000.0);
        let got = run(&mut n, &[&[0x90, 60, 100], &[0x90, 60, 100]]);
        assert_eq!(got.iter().map(|e| (e.0, e.1)).collect::<Vec<_>>(), [(CLAP_EVENT_NOTE_ON, 0), (CLAP_EVENT_NOTE_OFF, 0), (CLAP_EVENT_NOTE_ON, 1)]);
    }

    #[test]
    fn ends_are_reported_once_with_their_channel_and_key() {
        let mut n = NoteIn::new(CLAP_ONLY, 1000.0); // hold: 2000 frames
        run(&mut n, &[&[0x92, 60, 100], &[0x82, 60, 0]]);
        let mut end = note_event(CLAP_EVENT_NOTE_END, 0, 0, 0, 2, 60, 0.0);
        end.header_mut().type_ = CLAP_EVENT_NOTE_END;
        n.begin_block();
        n.end_block(64, &[end, end]);
        assert_eq!(n.take_ends(), [End { id: 0, channel: 2, key: 60, timeout: false }], "once, for a NOTE_END twice");
        // The sound ending while the key is held: reported then, not again at the note off
        n.begin_block();
        run(&mut n, &[&[0x93, 61, 100]]);
        n.end_block(64, &[end_of(0, 3, 61)]);
        assert_eq!(n.take_ends(), [End { id: 0, channel: 3, key: 61, timeout: false }]);
        n.begin_block();
        run(&mut n, &[&[0x83, 61, 0]]);
        n.end_block(64, &[]);
        assert!(n.take_ends().is_empty());
        assert_eq!(n.ids_in_use(), 0);
        // No NOTE_END: the hold's end, as a timeout
        run(&mut n, &[&[0x94, 62, 100], &[0x84, 62, 0]]);
        n.end_block(2000, &[]);
        n.begin_block();
        assert_eq!(n.take_ends(), [End { id: 0, channel: 4, key: 62, timeout: true }]);
        // A plugin given MIDI: as it came
        let mut raw = NoteIn::new(Mode::Raw, 1000.0);
        raw.begin_block();
        raw.end_block(64, &[end_of(-1, 5, 63)]);
        assert_eq!(raw.take_ends(), [End { id: -1, channel: 5, key: 63, timeout: false }]);
    }

    fn end_of(id: i32, channel: i32, key: i32) -> Event {
        let mut e = note_event(CLAP_EVENT_NOTE_END, 0, id, 0, channel, key, 0.0);
        e.header_mut().type_ = CLAP_EVENT_NOTE_END;
        e
    }

    #[test]
    fn ids_come_back_by_note_end_or_after_the_hold() {
        let mut n = NoteIn::new(CLAP_ONLY, 1000.0); // hold: 2000 frames
        run(&mut n, &[&[0x90, 60, 100], &[0x80, 60, 0], &[0x90, 61, 100], &[0x80, 61, 0]]);
        assert_eq!(n.ids_in_use(), 2);
        n.note_end(0);
        assert_eq!(n.ids_in_use(), 1, "NOTE_END frees a released id");
        n.note_end(0);
        n.note_end(-1);
        n.note_end(9999);
        assert_eq!(n.ids_in_use(), 1, "a NOTE_END for no id changes nothing");
        n.end_block(1999, &[]);
        n.begin_block();
        assert_eq!(n.ids_in_use(), 1, "still within the hold");
        n.end_block(1, &[]);
        n.begin_block();
        assert_eq!(n.ids_in_use(), 0, "the hold is over");
        // A NOTE_END while the key is held frees the id at its note off
        run(&mut n, &[&[0x90, 62, 100]]);
        let id = n.key_id[0][62];
        n.note_end(id);
        assert_eq!(n.ids_in_use(), 1);
        run(&mut n, &[&[0x80, 62, 0]]);
        assert_eq!(n.ids_in_use(), 0);
    }

    #[test]
    fn note_end_from_the_output_events() {
        let mut n = NoteIn::new(CLAP_ONLY, 48000.0);
        run(&mut n, &[&[0x90, 60, 100], &[0x80, 60, 0]]);
        let mut end = note_event(CLAP_EVENT_NOTE_END, 0, 0, 0, 0, 60, 0.0);
        end.header_mut().type_ = CLAP_EVENT_NOTE_END;
        n.end_block(128, &[end]);
        assert_eq!(n.ids_in_use(), 0);
    }

    #[test]
    fn no_free_id_skips_the_note_and_its_note_off() {
        let mut n = NoteIn::new(CLAP_ONLY, 48000.0);
        for k in 0..NOTE_IDS {
            run(&mut n, &[&[0x90 | (k / 128) as u8, (k % 128) as u8, 100]]);
        }
        let got = run(&mut n, &[&[0x92, 5, 100], &[0x82, 5, 0]]);
        assert!(got.is_empty(), "{got:?}");
        assert_eq!(n.skipped, 1);
        // The next note off of that key (it was skipped) is not dropped again
        let got = run(&mut n, &[&[0x82, 5, 0]]);
        assert_eq!(got, [(CLAP_EVENT_NOTE_OFF, -1, 2, 5, 0.0)]);
    }

    #[test]
    fn a_full_block_keeps_the_key_held() {
        let mut n = NoteIn::new(CLAP_ONLY, 48000.0);
        run(&mut n, &[&[0x90, 60, 100]]);
        n.midi(0, &[0x80, 60, 0], 0, &mut |_| false);
        assert_eq!(n.dropped, 1);
        assert_eq!(run(&mut n, &[&[0x80, 60, 0]]), [(CLAP_EVENT_NOTE_OFF, 0, 0, 60, 0.0)]);
        // A note on that finds no room gives its id back
        n.midi(0, &[0x90, 61, 100], 0, &mut |_| false);
        assert_eq!(n.ids_in_use(), 1, "only the released note 60's id");
    }

    #[test]
    fn channel_messages_without_zones() {
        let mut n = NoteIn::new(CLAP_ONLY, 48000.0);
        run(&mut n, &[&[0x93, 60, 100]]);
        let got = run(&mut n, &[&[0xe3, 0, 0x60], &[0xd3, 127], &[0xa3, 60, 64], &[0xb3, 1, 64], &[0xc3, 5]]);
        assert_eq!(got, [
            (TUNING, -1, 3, -1, 1.0), // 0x60 << 7: half up, of 2 semitones
            (PRESSURE, -1, 3, -1, 1.0),
            (PRESSURE, 0, 3, 60, 64.0 / 127.0), // poly pressure: its key's note
        ]);
        assert_eq!(n.unmappable, 2, "a controller and a program change");
        // RPN 0 sets the channel's own bend range: 12 semitones 50 cents
        let got = run(&mut n, &[&[0xb3, 101, 0], &[0xb3, 100, 0], &[0xb3, 6, 12], &[0xb3, 38, 50], &[0xe3, 0, 0]]);
        assert_eq!(got, [(TUNING, -1, 3, -1, -12.5)]);
        assert_eq!(n.unmappable, 2, "the RPN controllers were read");
    }

    #[test]
    fn all_notes_off_and_all_sound_off() {
        let mut n = NoteIn::new(CLAP_ONLY, 48000.0);
        run(&mut n, &[&[0x90, 60, 100], &[0x90, 61, 100]]);
        let got = run(&mut n, &[&[0xb0, 123, 0], &[0xb0, 120, 0]]);
        assert_eq!(got, [(CLAP_EVENT_NOTE_OFF, -1, 0, -1, 0.0), (CLAP_EVENT_NOTE_CHOKE, -1, 0, -1, 0.0)]);
        assert!(n.key_id[0].iter().all(|&id| id == NONE));
        assert_eq!(n.ids_in_use(), 2, "released, waiting for their NOTE_END");
    }

    #[test]
    fn also_midi_passes_what_has_no_clap_form() {
        let mut n = NoteIn::new(Mode::Clap { also_midi: true }, 48000.0);
        let got = run(&mut n, &[&[0x90, 60, 100], &[0xe0, 0, 64], &[0xb0, 1, 64], &[0xb0, 101, 0]]);
        assert_eq!(got.iter().map(|e| e.0).collect::<Vec<_>>(), [CLAP_EVENT_NOTE_ON, CLAP_EVENT_MIDI, CLAP_EVENT_MIDI, CLAP_EVENT_MIDI]);
        // In a zone its expressions are the host's
        run(&mut n, &LOWER_15);
        let got = run(&mut n, &[&[0x91, 62, 100], &[0xe1, 0, 0x50]]);
        assert_eq!(got.iter().map(|e| e.0).collect::<Vec<_>>(), [CLAP_EVENT_NOTE_ON, TUNING]);
    }

    #[test]
    fn mpe_member_channels_address_their_note() {
        let mut n = NoteIn::new(CLAP_ONLY, 48000.0);
        assert!(run(&mut n, &LOWER_15).is_empty());
        let got = run(&mut n, &[&[0x91, 60, 100], &[0x92, 60, 100], &[0xe1, 0, 0x50], &[0xd2, 127], &[0xb2, 74, 0], &[0xb2, 7, 0]]);
        assert_eq!(got, [
            (CLAP_EVENT_NOTE_ON, 0, 1, 60, 100.0 / 127.0),
            (CLAP_EVENT_NOTE_ON, 1, 2, 60, 100.0 / 127.0),
            (TUNING, 0, 1, 60, 0.25 * MPE_MEMBER_BEND), // 0x50 << 7: a quarter up, of 48 semitones
            (PRESSURE, 1, 2, 60, 1.0),
            (BRIGHTNESS, 1, 2, 60, 0.0),
        ]);
        assert_eq!(n.unmappable, 1, "controller 7 on a member channel");
        // A member channel with no note: the whole channel
        assert_eq!(run(&mut n, &[&[0xd5, 10]]), [(PRESSURE, -1, 5, -1, 10.0 / 127.0)]);
    }

    #[test]
    fn mpe_master_reaches_its_zone_and_later_notes() {
        let mut n = NoteIn::new(CLAP_ONLY, 48000.0);
        run(&mut n, &LOWER_15);
        run(&mut n, &[&[0x91, 60, 100], &[0x92, 64, 100]]);
        let got = run(&mut n, &[&[0xe0, 0, 0x60]]);
        assert_eq!(got, [(TUNING, 0, 1, 60, 1.0), (TUNING, 1, 2, 64, 1.0)], "the master's 2 semitones, to each note of the zone");
        let got = run(&mut n, &[&[0xb0, 74, 127], &[0x93, 67, 100]]);
        assert_eq!(got, [
            (BRIGHTNESS, 0, 1, 60, 1.0),
            (BRIGHTNESS, 1, 2, 64, 1.0),
            (CLAP_EVENT_NOTE_ON, 2, 3, 67, 100.0 / 127.0),
            (TUNING, 2, 3, 67, 1.0), // a later note starts with what the master sent
            (BRIGHTNESS, 2, 3, 67, 1.0),
        ]);
        // A new configuration forgets the master's values
        run(&mut n, &LOWER_15);
        assert_eq!(run(&mut n, &[&[0x94, 70, 100]]).len(), 1);
    }

    #[test]
    fn mpe_bend_ranges_per_zone() {
        let mut n = NoteIn::new(CLAP_ONLY, 48000.0);
        run(&mut n, &LOWER_15);
        // RPN 0 on a member: every member's range; on the master: the master's
        run(&mut n, &[&[0xb3, 101, 0], &[0xb3, 100, 0], &[0xb3, 6, 24], &[0xb0, 100, 0], &[0xb0, 6, 7]]);
        run(&mut n, &[&[0x91, 60, 100]]);
        let got = run(&mut n, &[&[0xe1, 0, 0], &[0xe0, 0, 0]]);
        assert_eq!(got, [(TUNING, 0, 1, 60, -24.0), (TUNING, 0, 1, 60, -7.0)]);
    }

    #[test]
    fn mpe_two_zones_share_the_channels() {
        let mut n = NoteIn::new(CLAP_ONLY, 48000.0);
        run(&mut n, &[&[0xb0, 101, 0], &[0xb0, 100, 6], &[0xb0, 6, 7], &[0xbf, 101, 0], &[0xbf, 100, 6], &[0xbf, 6, 7]]);
        assert_eq!((n.zones[0].members, n.zones[1].members), (7, 7));
        assert_eq!(n.role(7), Some((0, true)));
        assert_eq!(n.role(8), Some((1, true)));
        assert_eq!(n.role(15), Some((1, false)));
        // The upper zone's master reaches the upper zone's notes alone
        run(&mut n, &[&[0x91, 60, 100], &[0x9e, 60, 100]]);
        let got = run(&mut n, &[&[0xdf, 127]]);
        assert_eq!(got, [(PRESSURE, 1, 14, 60, 1.0)]);
        // The lower zone taking 10 leaves the upper 4; taking 15 ends it
        run(&mut n, &[&[0xb0, 6, 10]]);
        assert_eq!((n.zones[0].members, n.zones[1].members), (10, 4));
        run(&mut n, &[&[0xb0, 6, 15]]);
        assert_eq!((n.zones[0].members, n.zones[1].members), (15, 0));
        // Members 0 ends the zone: channel 2 is a plain channel again
        run(&mut n, &[&[0xb0, 6, 0]]);
        assert_eq!(n.role(1), None);
    }
}
