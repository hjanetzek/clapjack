/* ******************************************************************************
 * ZYNTHIAN PROJECT: zynring, a lock-free single-producer / multi-reader record ring
 *
 * A ring of fixed-size records between JACK clients in one process (or any threads): one producer
 * writes records, up to ZYNRING_READERS readers read them, each in its own callback and at its own
 * pace. One blob (a header and the records right after it), so a library can hand out the ring by one
 * address and Python passes it on.
 *
 * - The header says what is in the ring (magic, version, record size, capacity): a reader checks it
 *   before it claims a cursor (zynring_check).
 * - Readers: each claims a cursor (zynring_claim: a bit in `claimed`), which makes it live (a bit in
 *   `live`) at the current write index: it sees only what is written from then on. It reads
 *   [its read index, written) and releases what it is done with (zynring_release); it may keep some
 *   for a later cycle (zynring_at). It gives the cursor back with zynring_unclaim.
 * - The producer writes only while some cursor is live: without a reader nothing is written. Its free
 *   space is the capacity less what the slowest live cursor hasn't released. Full: it drops the NEWEST
 *   record and counts it (dropped).
 * - The watchdog: a reader that stops running (its client hangs, or went away without unclaiming)
 *   would keep the ring full for every other reader. The producer calls zynring_watchdog() once per
 *   cycle: a live cursor that holds unread records and released none for `stall_cycles` calls is
 *   evicted (its live bit cleared, counted in `evicted`), and the producer goes on without it. The
 *   cursor stays claimed: its reader notices with zynring_resume() at the start of its next cycle (it
 *   returns 1: records were lost; the cursor is live again at the current write index). A reader that
 *   stalls inside its read loop for that long may read records the producer overwrites meanwhile;
 *   one that must not can check zynring_cursor_live() after the loop and drop what it read.
 * - The indexes are 32-bit counters (wrapping), the position in the ring is index & (capacity - 1).
 *
 * Header only, C and C++: the indexes use the GCC/Clang __atomic builtins (no C11 _Atomic, which C++
 * can't use before C++23). No locks, no allocation, no system calls.
 *
 * zynring_midi: a frame-stamped MIDI record (32 bytes): the JACK frame time, the note id and its parent
 * (the note-ids design, zynthian-stuff research/2026-12-22-note-ids-design.md §2, §3), the source
 * input (zmip) and the router output (zmop), flags, the channel and key at the source (before the
 * router's channel translation and transposition) and up to 8 data bytes (a MIDI 1.0 message without
 * SysEx; one MIDI 2.0 UMP message, a note's expression: flag _UMP; a per-note parameter modulation: flag _PARAM;
 * "Per-note expression" below). The users: ZynMidiRouter's step_out
 * tap for zynseq (zmop_get_step_ring()) and its chain zmops' output rings (zmop_get_out_ring(),
 * zynsmf's recording).
 *
 * The master copy is zyncoder's zynring.h; zynthian-ui keeps an identical copy in zynlibs/zynring.h
 * (a test compares them): keep the two the same, a layout change bumps ZYNRING_VERSION. No reader of an
 * older version is kept: both sides change together.
 *
 * Copyright (C) 2026 Hannes Janetzek
 *
 * ******************************************************************************
 *
 * This program is free software; you can redistribute it and/or
 * modify it under the terms of the GNU General Public License as
 * published by the Free Software Foundation; either version 2 of
 * the License, or any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
 * GNU General Public License for more details.
 *
 * For a full copy of the GNU General Public License see the LICENSE.txt file.
 *
 * ******************************************************************************/

#ifndef ZYNRING_H
#define ZYNRING_H

#include <stdint.h>
#include <string.h>

#define ZYNRING_MAGIC 0x474E525Au   /* "ZRNG" in memory (little endian) */
#define ZYNRING_VERSION 2u
#define ZYNRING_READERS 4           /* cursors per ring */
#define ZYNRING_STALL_CYCLES 256u   /* the watchdog's default limit (zynring_init): ~1.4 s at 48 kHz / 256 frames */

/* The header (128 bytes: the producer's cache line, then the readers'); the records follow it
   (zynring_records) */
typedef struct {
    /* Set by zynring_init */
    uint32_t magic;             /* ZYNRING_MAGIC */
    uint32_t version;           /* ZYNRING_VERSION */
    uint32_t record_size;       /* bytes per record */
    uint32_t capacity;          /* records (a power of 2) */
    /* The producer's */
    uint32_t write;             /* records written (wraps) */
    uint32_t pushed;            /* records written so far */
    uint32_t dropped;           /* records dropped, the ring was full */
    uint32_t evicted;           /* cursors the watchdog evicted */
    uint32_t stall_cycles;      /* the watchdog's limit: calls a live cursor may hold records without releasing any (0: off) */
    uint32_t wd_read[ZYNRING_READERS];  /* the watchdog: each cursor's read index at its last call */
    uint16_t wd_count[ZYNRING_READERS]; /* the watchdog: calls since that index last moved while it held records */
    uint32_t reserved_p;
    /* The readers' (live: also cleared by the producer's watchdog) */
    uint32_t claimed;           /* bit c: cursor c belongs to a reader (zynring_claim .. zynring_unclaim) */
    uint32_t live;              /* bit c: cursor c is read; the producer writes only while live != 0 */
    uint32_t read[ZYNRING_READERS]; /* cursor c: records released (wraps) */
    uint32_t reserved_r[10];
} zynring;

/* A frame-stamped MIDI record (32 bytes) */
typedef struct {
    uint32_t frame;             /* JACK frame time: jack_last_frame_time() of the producer's cycle + the event's offset (wraps) */
    uint32_t id;                /* the note's id (origin << 28 | counter, zynring_id_make), 0: none (channel messages, stray note-offs) */
    uint32_t parent;            /* the id this note was made from (a stand-in for a MIDI tool's note), 0: none */
    uint8_t zmip;               /* the source: ZynMidiRouter's input (zmip) index, ZYNRING_MIDI_NO_ZMIP if none */
    uint8_t zmop;               /* the router output it went to, ZYNRING_MIDI_NO_ZMOP if not a router output */
    uint8_t flags;              /* ZYNRING_MIDI_* */
    uint8_t size;               /* data bytes, 1..8 */
    uint8_t src_chan;           /* the channel at the source, before channel translation (ZYNRING_MIDI_NONE: not a channel message) */
    uint8_t src_key;            /* the key at the source, before transposition (ZYNRING_MIDI_NONE: not a note on/off or poly pressure) */
    uint8_t reserved[2];
    uint8_t data[8];            /* the message as it goes out */
    uint32_t reserved2;
} zynring_midi;

#define ZYNRING_MIDI_NO_ZMIP 0xFF   /* not from an input (e.g. a direct send) */
#define ZYNRING_MIDI_NO_ZMOP 0xFF   /* not a router output */
#define ZYNRING_MIDI_NONE 0xFF      /* src_chan / src_key: none */
#define ZYNRING_MIDI_MPE 0x01       /* the source is an MPE device (one member channel per note) */
#define ZYNRING_MIDI_MASTER 0x02    /* an MPE device's event on a zone's master channel (it applies to all its notes) */
#define ZYNRING_MIDI_DERIVED 0x04   /* made by the producer for the note `id` (e.g. the router's tuning bend): consumers that count notes skip it */
#define ZYNRING_MIDI_STANDIN 0x08   /* `id` is a stand-in, given where an event arrived without one */
#define ZYNRING_MIDI_UMP 0x10       /* data is one MIDI 2.0 UMP message: a note's expression (below, "Per-note expression") */
#define ZYNRING_MIDI_REPLAY 0x20    /* a derived note (it has a `parent`) takes the parent's modulation from the parent's start,
                                       shifted to its own start (e.g. a delay's echo); without it: during the parent's life (an arp) */
#define ZYNRING_MIDI_PARAM 0x40     /* data is a per-note parameter modulation (CLAP PARAM_MOD; below, "Per-note parameter
                                       modulation"): u32 param id + f32 amount; size 8; exclusive with _UMP */

/* Note ids (note-ids design §2.3): origin << 28 | counter, bit 31 = 0 (a valid CLAP note_id), counter != 0 */
#define ZYNRING_ID_ORIGIN_SHIFT 28
#define ZYNRING_ID_COUNTER_MASK 0x0FFFFFFFu
#define ZYNRING_ID_ZYNSEQ 1u        /* the origins */
#define ZYNRING_ID_ROUTER 2u
#define ZYNRING_ID_EXPANDER 3u
#define ZYNRING_ID_ANTON 4u
#define ZYNRING_ID_ZYNMOD 5u        /* zynmod's MIDI tools (ZM Arp): a note it makes, its parent the input note it came from */

#if defined(__cplusplus)
static_assert(sizeof(zynring) == 128, "zynring layout");
static_assert(sizeof(zynring_midi) == 32, "zynring_midi layout");
#else
_Static_assert(sizeof(zynring) == 128, "zynring layout");
_Static_assert(sizeof(zynring_midi) == 32, "zynring_midi layout");
#endif

static inline uint32_t zynring_id_make(uint32_t origin, uint32_t counter) {
    return (origin & 7u) << ZYNRING_ID_ORIGIN_SHIFT | (counter & ZYNRING_ID_COUNTER_MASK);
}

static inline uint32_t zynring_id_origin(uint32_t id) {
    return (id >> ZYNRING_ID_ORIGIN_SHIFT) & 7u;
}

/* A producer's id after `id` (its own counter, in one thread): the counter wraps and skips 0 */
static inline uint32_t zynring_id_next(uint32_t origin, uint32_t id) {
    uint32_t counter = (id + 1u) & ZYNRING_ID_COUNTER_MASK;
    return zynring_id_make(origin, counter ? counter : 1u);
}

/* The records, right after the header */
static inline void* zynring_records(zynring* r) {
    return (void*)(r + 1);
}

/* Initialise a ring (before any side runs). capacity: a power of 2; the storage for the records must
   follow the header (e.g. struct { zynring hdr; record rec[capacity]; }) */
static inline void zynring_init(zynring* r, uint32_t capacity, uint32_t record_size) {
    memset(r, 0, sizeof(*r));
    r->magic = ZYNRING_MAGIC;
    r->version = ZYNRING_VERSION;
    r->record_size = record_size;
    r->capacity = capacity;
    r->stall_cycles = ZYNRING_STALL_CYCLES;
}

/* 0 if r is a ring of this version and record size (and a usable capacity), else -1 */
static inline int zynring_check(const zynring* r, uint32_t version, uint32_t record_size) {
    if (!r || r->magic != ZYNRING_MAGIC || r->version != version || r->record_size != record_size)
        return -1;
    if (r->capacity == 0 || (r->capacity & (r->capacity - 1)))
        return -1;
    return 0;
}

static inline const void* zynring_at(const zynring* r, uint32_t index) {
    return (const uint8_t*)(r + 1) + (size_t)(index & (r->capacity - 1)) * r->record_size;
}

/* Records written so far (the end of a reader's range [its read index, written)) */
static inline uint32_t zynring_written(const zynring* r) {
    return __atomic_load_n(&r->write, __ATOMIC_ACQUIRE);
}

/* ---- The producer ---- */

/* True while some reader is live */
static inline int zynring_has_reader(const zynring* r) {
    return __atomic_load_n(&r->live, __ATOMIC_ACQUIRE) != 0;
}

/* The watchdog's limit, in zynring_watchdog() calls (0: off) */
static inline void zynring_set_stall_cycles(zynring* r, uint32_t cycles) {
    __atomic_store_n(&r->stall_cycles, cycles, __ATOMIC_RELAXED);
}

/* The next record to fill, NULL if the ring is full for the slowest live cursor (counted as dropped).
   Fill it, then zynring_commit */
static inline void* zynring_reserve(zynring* r) {
    uint32_t w = __atomic_load_n(&r->write, __ATOMIC_RELAXED);
    uint32_t live = __atomic_load_n(&r->live, __ATOMIC_ACQUIRE);
    uint32_t used = 0;
    for (int c = 0; live; ++c, live >>= 1) {
        if (live & 1u) {
            uint32_t u = w - __atomic_load_n(&r->read[c], __ATOMIC_ACQUIRE);
            if (u > used)
                used = u;
        }
    }
    if (used >= r->capacity) {
        __atomic_store_n(&r->dropped, __atomic_load_n(&r->dropped, __ATOMIC_RELAXED) + 1, __ATOMIC_RELAXED);
        return 0;
    }
    return (uint8_t*)zynring_records(r) + (size_t)(w & (r->capacity - 1)) * r->record_size;
}

static inline void zynring_commit(zynring* r) {
    __atomic_store_n(&r->pushed, __atomic_load_n(&r->pushed, __ATOMIC_RELAXED) + 1, __ATOMIC_RELAXED);
    __atomic_store_n(&r->write, __atomic_load_n(&r->write, __ATOMIC_RELAXED) + 1, __ATOMIC_RELEASE);
}

/* Reserve, copy, commit: 1 if written, 0 if dropped */
static inline int zynring_push(zynring* r, const void* rec) {
    void* p = zynring_reserve(r);
    if (!p)
        return 0;
    memcpy(p, rec, r->record_size);
    zynring_commit(r);
    return 1;
}

/* Once per producer cycle: evict the live cursors that held unread records and released none for
   stall_cycles calls. Returns the cursors evicted now (a bit mask, 0: none) */
static inline uint32_t zynring_watchdog(zynring* r) {
    uint32_t limit = __atomic_load_n(&r->stall_cycles, __ATOMIC_RELAXED);
    uint32_t live = __atomic_load_n(&r->live, __ATOMIC_ACQUIRE);
    uint32_t w = __atomic_load_n(&r->write, __ATOMIC_RELAXED);
    uint32_t out = 0;
    for (int c = 0; c < ZYNRING_READERS; ++c) {
        uint32_t rd = __atomic_load_n(&r->read[c], __ATOMIC_ACQUIRE);
        /* Not live, it moved, or nothing waits for it: no stall */
        if (!(live & (1u << c)) || rd != r->wd_read[c] || rd == w) {
            r->wd_read[c] = rd;
            r->wd_count[c] = 0;
            continue;
        }
        if (r->wd_count[c] < 0xFFFF)
            ++r->wd_count[c];
        if (limit && r->wd_count[c] >= limit) {
            __atomic_fetch_and(&r->live, ~(1u << c), __ATOMIC_ACQ_REL);
            __atomic_store_n(&r->evicted, __atomic_load_n(&r->evicted, __ATOMIC_RELAXED) + 1, __ATOMIC_RELAXED);
            r->wd_count[c] = 0;
            out |= 1u << c;
        }
    }
    return out;
}

/* ---- A reader (its cursor c) ---- */

/* Cursor c live at the current write index: it gets what is written from now on. The index is stored
   again once the producer can see the live bit, so it doesn't start behind records written meanwhile */
static inline void zynring_rearm(zynring* r, int c) {
    __atomic_store_n(&r->read[c], zynring_written(r), __ATOMIC_RELEASE);
    __atomic_fetch_or(&r->live, 1u << c, __ATOMIC_ACQ_REL);
    __atomic_store_n(&r->read[c], zynring_written(r), __ATOMIC_RELEASE);
}

/* Claim a free cursor (any thread, best the reader's own): its index 0..ZYNRING_READERS-1, live from
   now on; -1 if all are claimed */
static inline int zynring_claim(zynring* r) {
    uint32_t claimed = __atomic_load_n(&r->claimed, __ATOMIC_ACQUIRE);
    for (;;) {
        int c = 0;
        while (c < ZYNRING_READERS && (claimed & (1u << c)))
            ++c;
        if (c == ZYNRING_READERS)
            return -1;
        if (__atomic_compare_exchange_n(&r->claimed, &claimed, claimed | (1u << c), 0, __ATOMIC_ACQ_REL,
                                        __ATOMIC_ACQUIRE)) {
            zynring_rearm(r, c);
            return c;
        }
    }
}

/* Give cursor c back (the producer stops waiting for it at once); c < 0 is ignored */
static inline void zynring_unclaim(zynring* r, int c) {
    if (c < 0 || c >= ZYNRING_READERS)
        return;
    __atomic_fetch_and(&r->live, ~(1u << c), __ATOMIC_ACQ_REL);
    __atomic_fetch_and(&r->claimed, ~(1u << c), __ATOMIC_RELEASE);
}

/* True while cursor c is live (not evicted by the watchdog) */
static inline int zynring_cursor_live(const zynring* r, int c) {
    return (__atomic_load_n(&r->live, __ATOMIC_ACQUIRE) >> c) & 1u;
}

/* At the start of a reader's cycle: 0 if cursor c is live; 1 if the watchdog had evicted it (records
   were lost): it is live again now, at the current write index */
static inline int zynring_resume(zynring* r, int c) {
    if (zynring_cursor_live(r, c))
        return 0;
    zynring_rearm(r, c);
    return 1;
}

/* The first record cursor c hasn't released */
static inline uint32_t zynring_read_index(const zynring* r, int c) {
    return __atomic_load_n(&r->read[c], __ATOMIC_RELAXED);
}

/* Release cursor c's records before index (the producer may write there again) */
static inline void zynring_release(zynring* r, int c, uint32_t index) {
    __atomic_store_n(&r->read[c], index, __ATOMIC_RELEASE);
}

/* ---- Frame-stamped MIDI records ---- */

/* A record's fields other than the payload (the producer's, for zynring_midi_push) */
typedef struct {
    uint32_t frame;
    uint32_t id;
    uint32_t parent;
    uint8_t zmip;
    uint8_t zmop;
    uint8_t flags;
    uint8_t src_chan;
    uint8_t src_key;
} zynring_midi_meta;

/* Write a MIDI message (1..8 bytes; longer ones are cut, it is meant for short messages): 1 if
   written, 0 if dropped (full) */
static inline int zynring_midi_push(zynring* r, const zynring_midi_meta* meta, const uint8_t* data, uint32_t size) {
    zynring_midi* m = (zynring_midi*)zynring_reserve(r);
    if (!m)
        return 0;
    if (size > sizeof(m->data))
        size = sizeof(m->data);
    m->frame = meta->frame;
    m->id = meta->id;
    m->parent = meta->parent;
    m->zmip = meta->zmip;
    m->zmop = meta->zmop;
    m->flags = meta->flags;
    m->size = (uint8_t)size;
    m->src_chan = meta->src_chan;
    m->src_key = meta->src_key;
    m->reserved[0] = m->reserved[1] = 0;
    memset(m->data, 0, sizeof(m->data));
    memcpy(m->data, data, size);
    m->reserved2 = 0;
    zynring_commit(r);
    return 1;
}

/* ---- Per-note expression (N3: zynthian-stuff research/2026-12-22-note-ids-design.md "N3") ----

   A note's expression travels as its own record next to its note on and off: flag ZYNRING_MIDI_UMP, data one 64-bit
   MIDI 2.0 Channel Voice message (UMP message type 0x4), size 8. The layouts (Universal MIDI Packet (UMP) Format
   and MIDI 2.0 Protocol, M2-104-UM v1.1.1, §7.4 "MIDI 2.0 Channel Voice Messages", the controller numbers in its
   Appendix A "MIDI 2.0 Registered Per-Note Controllers"; the bit fields as alsa-lib's ump_msg.h has them):

     word 0 = mt (4 bits, 0x4) | group (4) | status (4) | channel (4) | note number (8) | index (8)
     word 1 = the 32-bit data

     §7.4.3  Poly Pressure                    status 0xA, index 0 (reserved)  data: 0..0xFFFFFFFF
     §7.4.4  Registered Per-Note Controller   status 0x0, index the controller data: 0..0xFFFFFFFF
     §7.4.12 Per-Note Pitch Bend              status 0x6, index 0 (reserved)  data: 0x80000000 the centre

   In the record: word 0 at data[0..4], word 1 at data[4..8], each a uint32_t in native byte order (as UMP words are
   kept in memory; little endian on every zynthian target). Consumers ignore the group and channel (0 when written).

   What the ring carries (one form per kind; JACK ports keep MIDI 1.0):
   - pitch: Per-Note Pitch Bend, linear over +-ZYNRING_UMP_BEND_SEMITONES: semitones = (v - 2^31) / 2^31 * 48. It is
     the offset from the note's own key (0 at its note on), absolute (each record replaces the last); producers clamp
     to +-48. The range is fixed for the ring: no Per-Note Pitch Bend Sensitivity (§7.4.13, RPN #00/07) is sent or
     read. (CLAP: NOTE_EXPRESSION tuning.)
   - pressure: Poly Pressure, v / 2^32 -> 0..1. (CLAP: pressure.)
   - timbre: Registered Per-Note Controller 74 (ZYNRING_UMP_RPNC_TIMBRE; Appendix A: Sound Controller 5,
     Brightness), v / 2^32 -> 0..1. (CLAP: brightness.)
   - reserved (no producer writes them yet; a consumer maps them once one does): Registered Per-Note Controllers
     #1 modulation (CLAP vibrato), #7 volume, #10 pan, #11 expression.
   - a zone master's expression stays a channel message (MIDI 1.0 bytes, flag ZYNRING_MIDI_MASTER), as before.

   The rules (producers and consumers):
   - an expression or PARAM record is addressed by its `id` (never 0) and follows that id's note on in the ring;
     a record for an id the consumer doesn't know (no note on yet, or the note ended) is skipped and counted;
   - records of one frame keep the ring's order (a consumer must not reorder them, e.g. by sorting on the frame);
   - `src_key` and the UMP note number are the sounding key (for consumers without ids); src_chan as for any record.

   ---- Per-note parameter modulation (CLAP PARAM_MOD) ----

   Flag ZYNRING_MIDI_PARAM (never with _UMP), size 8: data[0..4] the parameter id (uint32_t), data[4..8] the amount
   (float, the parameter's own units), native order. The note's offset around the parameter's value, absolute (each
   record replaces the last); it ends with the note's voice. The id (the note's) is never 0. */
#define ZYNRING_UMP_BEND_SEMITONES 48
#define ZYNRING_UMP_MT_CV2 0x4u              /* UMP message type: MIDI 2.0 Channel Voice (64 bits) */
#define ZYNRING_UMP_RPNC 0x0u                /* the statuses: Registered Per-Note Controller */
#define ZYNRING_UMP_PN_BEND 0x6u             /*   Per-Note Pitch Bend */
#define ZYNRING_UMP_POLY_PRESSURE 0xAu       /*   Poly Pressure */
#define ZYNRING_UMP_RPNC_TIMBRE 74u          /* the registered per-note controllers: 74 timbre (written) */
#define ZYNRING_UMP_RPNC_MODULATION 1u       /*   reserved (not written yet): modulation, volume, pan, expression */
#define ZYNRING_UMP_RPNC_VOLUME 7u
#define ZYNRING_UMP_RPNC_PAN 10u
#define ZYNRING_UMP_RPNC_EXPRESSION 11u

/* The expression kinds of the helpers */
enum { ZYNRING_EXPR_NONE = -1, ZYNRING_EXPR_PITCH = 0, ZYNRING_EXPR_PRESSURE = 1, ZYNRING_EXPR_TIMBRE = 2 };

static inline uint32_t zynring_ump_word0(uint32_t status, uint8_t note, uint8_t index) {
    return ZYNRING_UMP_MT_CV2 << 28 | (status & 0xFu) << 20 | (uint32_t)(note & 0x7F) << 8 | index;
}

/* Semitones (the offset from the note's key) as the 32-bit per-note bend, clamped to +-48 (*clamped: 1 if it was;
   may be NULL) */
static inline uint32_t zynring_ump_bend_from_semitones(double semitones, int* clamped) {
    double v = semitones / ZYNRING_UMP_BEND_SEMITONES;
    int c = 0;
    if (v != v)
        v = 0.0;    /* NaN */
    if (v > 1.0) {
        v = 1.0;
        c = 1;
    } else if (v < -1.0) {
        v = -1.0;
        c = 1;
    }
    if (clamped)
        *clamped = c;
    double u = 2147483648.0 + v * 2147483648.0 + 0.5;
    return u >= 4294967295.0 ? 0xFFFFFFFFu : (uint32_t)u;
}

static inline double zynring_ump_bend_to_semitones(uint32_t v) {
    return ((double)v - 2147483648.0) / 2147483648.0 * ZYNRING_UMP_BEND_SEMITONES;
}

/* 0..1 as a 32-bit unipolar value (clamped) and back */
static inline uint32_t zynring_ump_unit_from(double value) {
    if (!(value > 0.0))
        return 0;   /* also NaN */
    if (value >= 1.0)
        return 0xFFFFFFFFu;
    double u = value * 4294967296.0 + 0.5;
    return u >= 4294967295.0 ? 0xFFFFFFFFu : (uint32_t)u;
}

static inline double zynring_ump_unit_to(uint32_t v) {
    return (double)v / 4294967296.0;
}

/* A note's expression of kind ZYNRING_EXPR_* (pitch: semitones from the note's key; pressure, timbre: 0..1) for the
   sounding key `note` as UMP data (8 bytes: two native words); 1 if the value was clamped, -1 for an unknown kind */
static inline int zynring_ump_expr_encode(int kind, uint8_t note, double value, uint8_t* data) {
    uint32_t w[2];
    int clamped = 0;
    switch (kind) {
    case ZYNRING_EXPR_PITCH:
        w[0] = zynring_ump_word0(ZYNRING_UMP_PN_BEND, note, 0);
        w[1] = zynring_ump_bend_from_semitones(value, &clamped);
        break;
    case ZYNRING_EXPR_PRESSURE:
        w[0] = zynring_ump_word0(ZYNRING_UMP_POLY_PRESSURE, note, 0);
        clamped = !(value >= 0.0 && value <= 1.0);
        w[1] = zynring_ump_unit_from(value);
        break;
    case ZYNRING_EXPR_TIMBRE:
        w[0] = zynring_ump_word0(ZYNRING_UMP_RPNC, note, ZYNRING_UMP_RPNC_TIMBRE);
        clamped = !(value >= 0.0 && value <= 1.0);
        w[1] = zynring_ump_unit_from(value);
        break;
    default:
        return -1;
    }
    memcpy(data, w, 8);
    return clamped;
}

/* UMP data (8 bytes) as a note's expression: its kind (ZYNRING_EXPR_*; ZYNRING_EXPR_NONE: not one of the three: a
   reserved controller, another message), *note the UMP's note number, *value as zynring_ump_expr_encode's */
static inline int zynring_ump_expr_decode(const uint8_t* data, uint8_t* note, double* value) {
    uint32_t w[2];
    memcpy(w, data, 8);
    if (w[0] >> 28 != ZYNRING_UMP_MT_CV2)
        return ZYNRING_EXPR_NONE;
    uint32_t status = (w[0] >> 20) & 0xFu;
    uint8_t n = (uint8_t)((w[0] >> 8) & 0x7F);
    uint8_t index = (uint8_t)(w[0] & 0xFF);
    int kind;
    double v;
    if (status == ZYNRING_UMP_PN_BEND) {
        kind = ZYNRING_EXPR_PITCH;
        v = zynring_ump_bend_to_semitones(w[1]);
    } else if (status == ZYNRING_UMP_POLY_PRESSURE) {
        kind = ZYNRING_EXPR_PRESSURE;
        v = zynring_ump_unit_to(w[1]);
    } else if (status == ZYNRING_UMP_RPNC && index == ZYNRING_UMP_RPNC_TIMBRE) {
        kind = ZYNRING_EXPR_TIMBRE;
        v = zynring_ump_unit_to(w[1]);
    } else {
        return ZYNRING_EXPR_NONE;
    }
    if (note)
        *note = n;
    if (value)
        *value = v;
    return kind;
}

/* A PARAM record's data (8 bytes) and back */
static inline void zynring_param_encode(uint32_t param_id, float amount, uint8_t* data) {
    memcpy(data, &param_id, 4);
    memcpy(data + 4, &amount, 4);
}

static inline void zynring_param_decode(const uint8_t* data, uint32_t* param_id, float* amount) {
    memcpy(param_id, data, 4);
    memcpy(amount, data + 4, 4);
}

/* A frame relative to a cycle's start (signed: < 0 is before it; the 32-bit frame time wraps) */
static inline int32_t zynring_frame_offset(uint32_t frame, uint32_t cycle_start) {
    return (int32_t)(frame - cycle_start);
}

#endif
