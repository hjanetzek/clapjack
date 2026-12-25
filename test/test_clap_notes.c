// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: AGPL-3.0-or-later

// clapjack's note ring reader (src/clap_notes.c) against zynring.h's own producer and encoders: a ring in a memfd,
// attached by its fd; records pushed with zynring_midi_push, their data made by zynring_ump_expr_encode and
// zynring_param_encode; what jalv_clap_notes_read makes of them, kind by kind, value by value, in the ring's order.

#include "clap_notes.h"
#include "clap_plugin.h"
#include "zynring.h"

#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

static int failures = 0;

#define CHECK(cond)                                                    \
  do {                                                                 \
    if (!(cond)) {                                                     \
      fprintf(stderr, "%s:%d: FAIL %s\n", __FILE__, __LINE__, #cond); \
      ++failures;                                                      \
    }                                                                  \
  } while (0)

enum { CAPACITY = 64, NFRAMES = 256 };
static const uint32_t F0 = 0xFFFFFF00U; // the cycle's frame time, about to wrap
static const uint32_t A  = 1U << 28 | 5U;

static void
push(zynring* const r, const uint32_t frame, const uint32_t id, const uint8_t flags, const uint8_t* const data,
     const uint32_t size)
{
  const zynring_midi_meta meta = {frame, id, 0U, 0xFF, 0xFF, flags, 0U, 60U};
  CHECK(zynring_midi_push(r, &meta, data, size) == 1);
}

static void
push_expr(zynring* const r, const uint32_t frame, const uint32_t id, const int kind, const double value)
{
  uint8_t data[8];
  CHECK(zynring_ump_expr_encode(kind, 60U, value, data) == 0);
  push(r, frame, id, ZYNRING_MIDI_UMP, data, 8U);
}

int
main(void)
{
  // The ring, as zynthian makes it: a memfd, a header, CAPACITY records
  const size_t size = sizeof(zynring) + CAPACITY * sizeof(zynring_midi);
  const int    fd   = memfd_create("clapjack-test-notes", MFD_CLOEXEC);
  CHECK(fd > 0 && !ftruncate(fd, (off_t)size));
  zynring* const r = (zynring*)mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  CHECK(r != MAP_FAILED);
  zynring_init(r, CAPACITY, sizeof(zynring_midi));

  JalvClapNotes* const notes = jalv_clap_notes_new(NULL);
  jalv_clap_notes_attach(notes, fd, NULL); // takes the fd
  CHECK(__atomic_load_n(&r->live, __ATOMIC_ACQUIRE) != 0);

  // One frame's records, in the order zynthian writes them: the note on first, then its expressions and modulation
  const uint8_t on[3]  = {0x91, 60, 100};
  const uint8_t off[3] = {0x81, 60, 0};
  uint8_t       mod[8];
  zynring_param_encode(1026U, -0.4f, mod);
  push(r, F0 + 10U, A, 0U, on, 3U);
  push_expr(r, F0 + 10U, A, ZYNRING_EXPR_PITCH, 12.0);
  push_expr(r, F0 + 10U, A, ZYNRING_EXPR_PRESSURE, 0.5);
  push_expr(r, F0 + 10U, A, ZYNRING_EXPR_TIMBRE, 0.25);
  push(r, F0 + 10U, A, ZYNRING_MIDI_PARAM, mod, 8U);

  // Records it skips: a reserved controller (volume), an expression without an id, both kinds at once, a 1.0 note
  // message that isn't a note on or off
  uint8_t volume[8];
  const uint32_t words[2] = {zynring_ump_word0(ZYNRING_UMP_RPNC, 60U, ZYNRING_UMP_RPNC_VOLUME), 0x80000000U};
  memcpy(volume, words, 8U);
  push(r, F0 + 20U, A, ZYNRING_MIDI_UMP, volume, 8U);
  push_expr(r, F0 + 20U, 0U, ZYNRING_EXPR_PRESSURE, 0.1);
  push(r, F0 + 20U, A, ZYNRING_MIDI_UMP | ZYNRING_MIDI_PARAM, mod, 8U);
  const uint8_t cc[3] = {0xB1, 74, 10};
  push(r, F0 + 20U, A, 0U, cc, 3U);

  // A JACK MIDI event already in the block at frame 10: the ring's records go before it, in their order
  ClapjackEvent events[16] = {{0}};
  events[0].frame          = 10U;
  events[0].kind           = CLAPJACK_MIDI;
  events[0].size           = 3U;

  // The note off in the next cycle (its frame wraps the 32-bit frame time)
  push(r, F0 + NFRAMES + 5U, A, 0U, off, 3U);

  uint32_t n = jalv_clap_notes_read(notes, F0, NFRAMES, events, 1U, 16U);
  CHECK(n == 6U);
  CHECK(events[0].kind == CLAPJACK_RING_NOTE && events[0].frame == 10U && events[0].id == A &&
        !memcmp(events[0].data, on, 3U));
  CHECK(events[1].kind == CLAPJACK_RING_EXPRESSION && events[1].data[0] == 0U && events[1].id == A &&
        fabs(events[1].value - 12.0) < 1e-6);
  CHECK(events[2].kind == CLAPJACK_RING_EXPRESSION && events[2].data[0] == 1U && fabs(events[2].value - 0.5) < 1e-9);
  CHECK(events[3].kind == CLAPJACK_RING_EXPRESSION && events[3].data[0] == 2U && fabs(events[3].value - 0.25) < 1e-9);
  uint32_t param = 0U;
  memcpy(&param, events[4].data, 4U);
  CHECK(events[4].kind == CLAPJACK_RING_PARAM_MOD && param == 1026U && events[4].id == A &&
        events[4].value == (double)-0.4f);
  CHECK(events[5].kind == CLAPJACK_MIDI && events[5].frame == 10U); // JACK MIDI's after the ring's of its frame

  // The next cycle: the note off, at its frame (5 after the wrap)
  n = jalv_clap_notes_read(notes, F0 + NFRAMES, NFRAMES, events, 0U, 16U);
  CHECK(n == 1U && events[0].kind == CLAPJACK_RING_NOTE && events[0].frame == 5U && !memcmp(events[0].data, off, 3U));
  CHECK(zynring_read_index(r, 0) == zynring_written(r)); // all released

  // Each bend value through the encoder and the reader: the ends of the fixed range, the centre
  const double bends[] = {-48.0, -0.5, 0.0, 0.01, 48.0};
  for (size_t i = 0U; i < sizeof(bends) / sizeof(bends[0]); ++i) {
    push_expr(r, F0 + 2U * NFRAMES, A, ZYNRING_EXPR_PITCH, bends[i]);
  }
  n = jalv_clap_notes_read(notes, F0 + 2U * NFRAMES, NFRAMES, events, 0U, 16U);
  CHECK(n == 5U);
  for (size_t i = 0U; i < 5U && i < n; ++i) {
    CHECK(fabs(events[i].value - bends[i]) < 48.0 / 2147483648.0 * 2.0); // within the 32-bit step
  }

  // A confused producer: its index behind ours for a cycle (a torn write of it), then right again. Nothing is read
  // in that cycle, and nothing again after it: our index never moves back
  const uint32_t at = zynring_written(r);
  __atomic_store_n(&r->write, 0U, __ATOMIC_RELEASE);
  n = jalv_clap_notes_read(notes, F0 + 3U * NFRAMES, NFRAMES, events, 0U, 16U);
  CHECK(n == 0U && zynring_read_index(r, 0) == at);
  __atomic_store_n(&r->write, at, __ATOMIC_RELEASE);
  n = jalv_clap_notes_read(notes, F0 + 4U * NFRAMES, NFRAMES, events, 0U, 16U);
  CHECK(n == 0U && zynring_read_index(r, 0) == at);

  jalv_clap_notes_detach(notes);
  CHECK(__atomic_load_n(&r->live, __ATOMIC_ACQUIRE) == 0);

  // Attached at run time by a memfd's path (another process's: /proc/PID/fd/N; here our own)
  const int again = memfd_create("clapjack-test-notes-2", MFD_CLOEXEC);
  CHECK(again > 0 && !ftruncate(again, (off_t)size));
  zynring* const r2 = (zynring*)mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, again, 0);
  CHECK(r2 != MAP_FAILED);
  zynring_init(r2, CAPACITY, sizeof(zynring_midi));
  char cmd[64];
  snprintf(cmd, sizeof(cmd), "notes attach /proc/self/fd/%d", again);
  CHECK(jalv_clap_notes_command(notes, cmd));
  CHECK(__atomic_load_n(&r2->live, __ATOMIC_ACQUIRE) != 0);
  jalv_clap_notes_detach(notes);
  close(again);
  munmap(r2, size);
  jalv_clap_notes_free(notes);
  munmap(r, size);

  if (failures) {
    fprintf(stderr, "%d failures\n", failures);
  }
  return failures ? 1 : 0;
}
