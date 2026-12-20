// Copyright 2026 zynthian contributors
// SPDX-License-Identifier: ISC

// zynthian's line protocol on stdin/stdout (TRIAL port onto jalv 1.10):
//   commands: set INDEX|SYMBOL VALUE, SYMBOL=VALUE, controls, monitors, presets,
//             preset URI, help, quit
//   output:   "#CTR> IDX#SYM=VAL", "#MON> IDX#SYM=VAL", "#PRS> URI (LABEL)",
//             "bypass=N" after the controls
// IDX is the index into jalv->controls (ports first, then properties).

#ifndef JALV_ZYNTHIAN_H
#define JALV_ZYNTHIAN_H

#include "attributes.h"
#include "control.h"
#include "types.h"

#include <stdbool.h>

JALV_BEGIN_DECLS

/// #CTR>/#MON> lines printed for changes so far
extern unsigned zyn_n_changes;

/// A control's value changed (from the plugin, a preset, the transport): print it
void
zyn_control_changed(const Jalv* jalv, const Control* control);

/// Print the controls (#CTR>, then "bypass=N") and/or the monitors (#MON>)
void
zyn_print_controls(const Jalv* jalv, bool writable, bool readable);

/// The frontend's own commands, for lines zynthian's protocol doesn't know
/// (returns true for "quit")
typedef bool (*ZynCommandHandler)(Jalv* jalv, const char* line);
extern ZynCommandHandler zyn_fallback;

/// Run one command line (without its newline). Returns true for "quit".
bool
zyn_process_command(Jalv* jalv, const char* line);

/// Read what stdin has (non-blocking) and run the complete lines.
/// Returns true for "quit" or the end of stdin.
bool
zyn_read_commands(Jalv* jalv, int fd);

JALV_END_DECLS

#endif // JALV_ZYNTHIAN_H
