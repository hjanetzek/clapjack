// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: ISC

#ifndef JALV_AUTOMATION_H
#define JALV_AUTOMATION_H

#include "attributes.h"
#include "control.h"
#include "process.h"
#include "types.h"

#include "lv2/atom/forge.h"
#include "lv2/urid/urid.h"

#include <zix/status.h>

#include <stdbool.h>
#include <stdint.h>

JALV_BEGIN_DECLS

/**
   @defgroup automation Timed automation

   Timed and ramped control values from a TPI area (tpi.h): a memfd or POSIX
   shared memory object given on the command line (--automation-fd,
   --automation-shm), or a private area made on the first command line
   "at", "ramp" or "release". The process callback reads the area's rings
   every cycle and applies their records:
   - control ports: per block, ramps evaluated at the block start;
   - properties (patch:writable): a patch:Set on the control input at the
     record's frame (ramps: one per block, at its start).
   Automated controls get no #CTR> echo: the process thread marks the
   plugin's echoes of automated values as it forwards them (also those of the
   block a RELEASE comes in, and the next one). The command line writes ring
   TPI_SLOT_CLI.
   @{
*/


/// A patch:Set for the control input, at a frame of the current cycle (clapjack: a CLAP
/// parameter's value, or with mod its modulation: the offset, CLAP's PARAM_MOD)
typedef struct {
  uint32_t frame;
  uint32_t control;
  float    value;
  bool     mod;
} JalvAutomationEvent;

/**
   Map the area given with --automation-fd or --automation-shm and attach to
   it (the controls must exist). Prints "#AUT> ready v1 N" (N controls), or
   "#AUT> error ..." and runs without automation.
*/
void
jalv_automation_open(Jalv* jalv);

/// Unmap the area (after the process thread is stopped)
void
jalv_automation_close(Jalv* jalv);

/**
   Read and apply the records due in this cycle (process thread).

   Sets automated control ports to their values at the cycle start and
   collects the properties' patch:Set events (jalv_automation_events()).

   @param f0 Frame time of the cycle's first frame.
   @param t0_us CLOCK_MONOTONIC us of the cycle's first frame.
   @param nframes Frames in the cycle.
*/
void
jalv_automation_run(JalvProcess* proc, uint32_t f0, int64_t t0_us, uint32_t nframes);

/**
   The patch:Set events of the current cycle, by frame (process thread,
   after jalv_automation_run()).

   @param n Set to the number of events.
*/
const JalvAutomationEvent*
jalv_automation_events(const JalvProcess* proc, uint32_t* n);

/**
   The plugin didn't run in this cycle (soft bypass): the properties' patch:Set
   events of jalv_automation_events() are lost. The automated properties' values,
   and the values properties released while bypassed keep, are sent again in
   the first cycle the plugin runs (process thread).
*/
void
jalv_automation_bypassed(JalvProcess* proc);

/**
   Write an event of jalv_automation_events() as a patch:Set atom.

   @param buf At least JALV_AUTOMATION_ATOM_SIZE bytes.
   @return The atom in buf, or NULL.
*/
#define JALV_AUTOMATION_ATOM_SIZE 128U

const LV2_Atom*
jalv_automation_forge(const JalvProcess* proc,
                      const JalvAutomationEvent* ev,
                      void*                      buf);

/**
   Forward an output event of the plugin to the UI (process thread), as
   jalv_write_event(): a patch:Set of an automated property (automated now, or
   released in this block or the one before) as an AUTOMATED_EVENT_TRANSFER,
   which the frontend doesn't report (#CTR>). A patch:Put with automated
   properties in its body goes as two: the others (reported), and the automated
   ones (not reported). Decided here, when the plugin writes it: the main thread
   reads the ring much later.
*/
ZixStatus
jalv_automation_write_event(JalvProcess* proc,
                            uint32_t     port_index,
                            uint32_t     size,
                            LV2_URID     type,
                            const void*  body);

/// Tell a UI about automated control port values (process thread, when UI
/// updates are due), as AUTOMATED_CONTROL_CHANGE: only if a UI shows them
void
jalv_automation_update_ui(JalvProcess* proc);

/// Whether the automation drives a control now (main thread): an automated
/// port's current value is the process's, not the frontend's (without a UI
/// the frontend gets only the value it keeps after the RELEASE)
bool
jalv_automation_drives(const Jalv* jalv, uint32_t control_index);

/**
   The base of a control port the automation drives now (main thread): the
   value the host set before the automation began, or while it runs (a set, a
   preset or state, the plugin UI). Presets and states store it, not the
   automated value (zynthian keeps its bases the same way: automation is on
   top of them).

   @return false if the automation doesn't drive the port (its value is the
   port's).
*/
bool
jalv_automation_port_base(const Jalv* jalv, uint32_t port_index, float* value);

/**
   Set the base of a control the automation drives now (main thread), without
   touching the plugin's value: what presets and states store until the next
   base, set, preset or state (a plain set would reach the plugin for a block,
   until the automation's next value). For a property, nothing (the plugin's
   state stores its properties: the automated value).

   @return false if the automation doesn't drive the control (set it instead).
*/
bool
jalv_automation_set_base(const Jalv* jalv, uint32_t control_index, float value);

/// Properties: the value the plugin reported (main thread), where a ramp starts from
void
jalv_automation_plugin_value(const Jalv* jalv, uint32_t control_index, float value);

/// Properties: the host set a value (main thread), where a ramp starts from if
/// the plugin doesn't report it
void
jalv_automation_host_value(const Jalv* jalv, const Control* control);

/**
   Run a command line command of the automation, if it is one.

   at T set N V | at T ramp N V DUR | at T release N | ramp N V DUR [at T] |
   release N [at T] | automation stats. T: CLOCK_MONOTONIC us, +us from now,
   or @frames (a JACK frame time); DUR in us.

   @return true if cmd was an automation command (done, or an error printed).
*/
bool
jalv_automation_command(Jalv* jalv, const char* cmd);

/// CLOCK_MONOTONIC in microseconds
int64_t
jalv_monotonic_us(void);

/**
   @}
*/

JALV_END_DECLS

#endif // JALV_AUTOMATION_H
