// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: AGPL-3.0-or-later

#ifndef JALV_CLAP_NOTES_H
#define JALV_CLAP_NOTES_H

// clapjack: the note ring (zynring.h, zynthian's frame-stamped MIDI records with note ids), read by one of its cursors.
// While a ring is attached the plugin's notes come from it, under the ring's note ids, and JACK MIDI's note ons and
// offs are skipped (the JACK edge from the producer stays, for the graph's order). Its other messages (controllers,
// pitch bend, pressure) still come from JACK MIDI.

#include "attributes.h"
#include "clap_plugin.h"

#include <stdbool.h>
#include <stdint.h>

JALV_BEGIN_DECLS

typedef struct JalvClapNotesImpl JalvClapNotes;

/// A reader of no ring yet (main thread)
JalvClapNotes*
jalv_clap_notes_new(ClapjackPlugin* plugin);

/// Detached, freed (main thread, the process thread stopped or not reading it)
void
jalv_clap_notes_free(JalvClapNotes* notes);

/// Attach the ring in an inherited fd (fd > 0) or a POSIX shared memory object (name): prints
/// "#NOTE> ring attached CAPACITY" or "#NOTE> ring error WHY". A ring attached before is detached first. Main thread.
void
jalv_clap_notes_attach(JalvClapNotes* notes, int fd, const char* name);

/// Detach it: the process thread done with it, its cursor given back, unmapped; JACK MIDI's notes play again. Prints
/// "#NOTE> ring detached". Main thread.
void
jalv_clap_notes_detach(JalvClapNotes* notes);

/// The command line's "notes attach NAME", "notes detach", "notes stats"; false: not one of them. Main thread.
bool
jalv_clap_notes_command(JalvClapNotes* notes, const char* cmd);

/// The process thread, each cycle: the ring's note records due in this cycle (frame time f0, nframes frames) inserted
/// into events (n of them, in frame order; at most max): in the ring's order, before JACK MIDI's events of the same
/// frame. The count after.
uint32_t
jalv_clap_notes_read(JalvClapNotes* notes,
                     uint32_t       f0,
                     uint32_t       nframes,
                     ClapjackEvent* events,
                     uint32_t       n,
                     uint32_t       max);

JALV_END_DECLS

#endif // JALV_CLAP_NOTES_H
