// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: AGPL-3.0-or-later

#include "clap_notes.h"

#include "clap_plugin.h"
#include "zynring.h"

#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

/// Most records read per cycle (bounds the process thread's time; the rest wait for the next cycle)
#define MAX_RECORDS_PER_CYCLE 1024U

/// A record due this many frames or more after the cycle is taken as garbage (a producer on another clock), not
/// kept: it would hold the ring until the watchdog evicts the cursor (about 22 s at 48 kHz)
#define FAR_FRAMES (1 << 20)

/// The largest ring taken (records): the area's size bounds it too
#define MAX_CAPACITY (1U << 20)

struct JalvClapNotesImpl {
  ClapjackPlugin* plugin;
  zynring*        ring;   ///< The process thread's (atomic): NULL when none is attached
  uint32_t        busy;   ///< The process thread reads the ring (atomic): the detach waits for it
  int             cursor; ///< The ring's cursor ours, -1: none
  void*           mem;    ///< The mapping
  size_t          size;

  // The process thread's counts (read by the main thread: relaxed)
  uint64_t notes;   ///< Note ons and offs given to the plugin
  uint64_t exprs;   ///< Per-note expressions given (UMP records)
  uint64_t mods;    ///< Per-note parameter modulations given (PARAM records)
  uint64_t late;    ///< Records read after their frame (at the cycle's start)
  uint64_t resumed; ///< Times the producer's watchdog had evicted the cursor, or its index ran past ours (records lost)
  uint64_t behind;  ///< Cycles the producer's index was behind ours (a confused producer): nothing read
  uint64_t other;   ///< Records clapjack doesn't take: not a note on or off, an expression or a modulation (those
                    ///< come by JACK MIDI), a UMP message of another kind, no id
  uint64_t far;     ///< Records due far later: dropped
  uint64_t full;    ///< Notes with no room in the cycle's events: dropped
};

static void
count(uint64_t* const n)
{
  __atomic_store_n(n, __atomic_load_n(n, __ATOMIC_RELAXED) + 1U, __ATOMIC_RELAXED);
}

JalvClapNotes*
jalv_clap_notes_new(ClapjackPlugin* const plugin)
{
  JalvClapNotes* const notes = (JalvClapNotes*)calloc(1U, sizeof(JalvClapNotes));
  if (notes) {
    notes->plugin = plugin;
    notes->cursor = -1;
  }
  return notes;
}

void
jalv_clap_notes_free(JalvClapNotes* const notes)
{
  if (notes) {
    if (notes->mem) {
      jalv_clap_notes_detach(notes);
    }
    free(notes);
  }
}

static void
say(const char* const fmt, const char* const what)
{
  fprintf(stdout, fmt, what);
  fflush(stdout);
}

/// The ring in a mapping of size bytes, if it is one (the producer's data is hostile: its header is checked against
/// the mapping before anything reads a record)
static zynring*
check_ring(void* const mem, const size_t size, const char** const why)
{
  zynring* const r = (zynring*)mem;
  if (size < sizeof(zynring)) {
    *why = "too small for a ring";
    return NULL;
  }
  if (zynring_check(r, ZYNRING_VERSION, (uint32_t)sizeof(zynring_midi))) {
    *why = "not a zynring v2 of MIDI records";
    return NULL;
  }
  if (r->capacity > MAX_CAPACITY ||
      (size - sizeof(zynring)) / sizeof(zynring_midi) < (size_t)r->capacity) {
    *why = "its records don't fit the area";
    return NULL;
  }
  return r;
}

void
jalv_clap_notes_attach(JalvClapNotes* const notes, const int fd, const char* const name)
{
  if (notes->mem) {
    jalv_clap_notes_detach(notes);
  }

  // A name with a slash after its first character is a file's path (another process's memfd: /proc/PID/fd/N),
  // else a POSIX shared memory object's name
  const int map_fd = fd > 0                    ? fd
                     : strchr(name + 1, '/') ? open(name, O_RDWR | O_CLOEXEC)
                                               : shm_open(name, O_RDWR, 0);
  const char* why    = NULL;
  struct stat st;
  void*       mem = MAP_FAILED;
  if (map_fd < 0) {
    why = "can't open it";
  } else if (fstat(map_fd, &st) || st.st_size <= 0) {
    why = "can't stat the area";
  } else {
    mem = mmap(NULL, (size_t)st.st_size, PROT_READ | PROT_WRITE, MAP_SHARED, map_fd, 0);
    if (mem == MAP_FAILED) {
      why = "can't map the area";
    }
  }
  if (map_fd >= 0) {
    close(map_fd); // the mapping stays
  }
  if (mem == MAP_FAILED) {
    say("#NOTE> ring error %s\n", why);
    return;
  }

  const size_t   size = (size_t)st.st_size;
  zynring* const r    = check_ring(mem, size, &why);
  const int      c    = r ? zynring_claim(r) : -1;
  if (!r || c < 0) {
    munmap(mem, size);
    say("#NOTE> ring error %s\n", r ? "all its cursors are taken" : why);
    return;
  }

  notes->mem    = mem;
  notes->size   = size;
  notes->cursor = c;
  clapjack_set_ring_notes(notes->plugin, true);
  __atomic_store_n(&notes->ring, r, __ATOMIC_SEQ_CST);
  fprintf(stdout, "#NOTE> ring attached %u\n", r->capacity);
  fflush(stdout);
}

void
jalv_clap_notes_detach(JalvClapNotes* const notes)
{
  zynring* const r = (zynring*)notes->mem;
  if (!r) {
    say("#NOTE> ring %s\n", "detached");
    return;
  }
  // The process thread marks itself busy before it loads the ring: once it is not busy after this store, it can't
  // hold the old ring any more
  __atomic_store_n(&notes->ring, NULL, __ATOMIC_SEQ_CST);
  while (__atomic_load_n(&notes->busy, __ATOMIC_SEQ_CST)) {
    const struct timespec ms = {0, 1000000};
    nanosleep(&ms, NULL);
  }
  zynring_unclaim(r, notes->cursor);
  clapjack_set_ring_notes(notes->plugin, false);
  munmap(notes->mem, notes->size);
  notes->mem    = NULL;
  notes->size   = 0U;
  notes->cursor = -1;
  say("#NOTE> ring %s\n", "detached");
}

bool
jalv_clap_notes_command(JalvClapNotes* const notes, const char* const cmd)
{
  if (!strncmp(cmd, "notes attach ", 13)) {
    const char* name = cmd + 13;
    while (*name == ' ') {
      ++name;
    }
    char   buf[256];
    size_t len = strcspn(name, " \r\n");
    if (!len || len >= sizeof(buf)) {
      say("#NOTE> ring error %s\n", "bad name");
      return true;
    }
    memcpy(buf, name, len);
    buf[len] = '\0';
    jalv_clap_notes_attach(notes, 0, buf);
    return true;
  }
  if (!strncmp(cmd, "notes detach", 12)) {
    jalv_clap_notes_detach(notes);
    return true;
  }
  if (!strncmp(cmd, "notes stats", 11)) {
    fprintf(stdout,
            "#NOTE> ring stats attached=%d notes=%llu exprs=%llu mods=%llu late=%llu resumed=%llu behind=%llu "
            "other=%llu far=%llu full=%llu ignored=%llu unknown=%llu\n",
            notes->mem != NULL,
            (unsigned long long)__atomic_load_n(&notes->notes, __ATOMIC_RELAXED),
            (unsigned long long)__atomic_load_n(&notes->exprs, __ATOMIC_RELAXED),
            (unsigned long long)__atomic_load_n(&notes->mods, __ATOMIC_RELAXED),
            (unsigned long long)__atomic_load_n(&notes->late, __ATOMIC_RELAXED),
            (unsigned long long)__atomic_load_n(&notes->resumed, __ATOMIC_RELAXED),
            (unsigned long long)__atomic_load_n(&notes->behind, __ATOMIC_RELAXED),
            (unsigned long long)__atomic_load_n(&notes->other, __ATOMIC_RELAXED),
            (unsigned long long)__atomic_load_n(&notes->far, __ATOMIC_RELAXED),
            (unsigned long long)__atomic_load_n(&notes->full, __ATOMIC_RELAXED),
            (unsigned long long)clapjack_ring_ignored(notes->plugin),
            (unsigned long long)clapjack_ring_unknown(notes->plugin));
    fflush(stdout);
    return true;
  }
  return false;
}

static bool
is_ring(const ClapjackEvent* const e)
{
  return e->kind == CLAPJACK_RING_NOTE || e->kind == CLAPJACK_RING_EXPRESSION ||
         e->kind == CLAPJACK_RING_PARAM_MOD;
}

/// Insert e into events (n, frame order) after the ring's of its frame (the ring's order), before JACK MIDI's
static uint32_t
insert(ClapjackEvent* const events, const uint32_t n, const ClapjackEvent* const e)
{
  uint32_t j = n;
  for (; j > 0U && (events[j - 1U].frame > e->frame ||
                    (events[j - 1U].frame == e->frame && !is_ring(&events[j - 1U])));
       --j) {
    events[j] = events[j - 1U];
  }
  events[j] = *e;
  return n + 1U;
}

uint32_t
jalv_clap_notes_read(JalvClapNotes* const notes,
                     const uint32_t       f0,
                     const uint32_t       nframes,
                     ClapjackEvent* const events,
                     uint32_t             n,
                     const uint32_t       max)
{
  if (!notes) {
    return n;
  }
  __atomic_store_n(&notes->busy, 1U, __ATOMIC_SEQ_CST);
  zynring* const r = __atomic_load_n(&notes->ring, __ATOMIC_SEQ_CST);
  if (r) {
    const int c = notes->cursor;
    if (zynring_resume(r, c)) {
      count(&notes->resumed);
    }
    const uint32_t capacity = r->capacity; // checked at the attach; the producer may scribble on it later
    uint32_t       written  = zynring_written(r);
    uint32_t       i        = zynring_read_index(r, c);
    if ((int32_t)(written - i) < 0) {
      // The producer's index behind ours: a confused producer (or a torn write of it). Nothing read, and our index
      // never moves back (that would play its records again)
      count(&notes->behind);
      i = written = zynring_read_index(r, c);
    } else if (written - i > capacity) {
      i = written; // more than the ring holds: records lost (overwritten)
      count(&notes->resumed);
    }
    for (uint32_t k = 0U; i != written && k < MAX_RECORDS_PER_CYCLE; ++i, ++k) {
      zynring_midi m;
      memcpy(&m,
             (const uint8_t*)(r + 1) + (size_t)(i & (capacity - 1U)) * sizeof(zynring_midi),
             sizeof(m));
      const int32_t at = zynring_frame_offset(m.frame, f0);
      if (at >= FAR_FRAMES) {
        count(&notes->far);
        continue;
      }
      if (at >= (int32_t)nframes) {
        break; // due in a later cycle: kept
      }
      if (at < 0) {
        count(&notes->late);
      }
      ClapjackEvent e = {0};
      e.frame         = at < 0 ? 0U : (uint32_t)at;
      e.id            = m.id & 0x7FFFFFFFU; // CLAP's note ids are int32 (zynthian's: bit 31 clear)
      uint64_t* given = &notes->notes;
      const uint8_t kinds = m.flags & (ZYNRING_MIDI_UMP | ZYNRING_MIDI_PARAM);
      if (kinds == ZYNRING_MIDI_UMP && m.size == 8U && e.id) {
        // A note's expression: one MIDI 2.0 per-note message (zynring.h, "Per-note expression")
        double    value = 0.0;
        const int kind  = zynring_ump_expr_decode(m.data, NULL, &value);
        if (kind == ZYNRING_EXPR_NONE) {
          count(&notes->other);
          continue;
        }
        e.kind    = CLAPJACK_RING_EXPRESSION;
        e.data[0] = (uint8_t)kind; // as ClapjackEvent's: 0 tuning, 1 pressure, 2 brightness
        e.value   = value;
        given     = &notes->exprs;
      } else if (kinds == ZYNRING_MIDI_PARAM && m.size == 8U && e.id) {
        // A note's modulation of a parameter (zynring.h, "Per-note parameter modulation")
        uint32_t param  = 0U;
        float    amount = 0.0f;
        zynring_param_decode(m.data, &param, &amount);
        e.kind  = CLAPJACK_RING_PARAM_MOD;
        memcpy(e.data, &param, 4U);
        e.value = (double)amount;
        given   = &notes->mods;
      } else if (!kinds && m.size == 3U && (m.data[0] & 0xE0U) == 0x80U) {
        e.kind = CLAPJACK_RING_NOTE;
        e.size = 3U;
        memcpy(e.data, m.data, 3U);
      } else {
        count(&notes->other);
        continue;
      }
      if (n >= max) {
        count(&notes->full);
        continue;
      }
      n = insert(events, n, &e);
      count(given);
    }
    zynring_release(r, c, i);
  }
  __atomic_store_n(&notes->busy, 0U, __ATOMIC_SEQ_CST);
  return n;
}
