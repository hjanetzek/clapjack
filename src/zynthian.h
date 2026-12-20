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

/// No #CTR>/#MON> lines while set (a frontend refreshing its widgets)
extern bool zyn_muted;

/// Whether zyn_read_commands() found the end of stdin
extern bool zyn_stdin_ended;

/// Print the initial values (ports; properties: up to 100 ms for the plugin's
/// answer), then the prompt line "> " (once, after the start)
void
zyn_print_prompt(Jalv* jalv);

/// Read what stdin has (non-blocking) and run the complete lines.
/// Returns true for "quit" or the end of stdin.
bool
zyn_read_commands(Jalv* jalv, int fd);

/**
   Format and parse numbers in the C locale in this thread, whatever the
   process locale is.

   Old JUCE versions (bundled by many plugins) switch the whole process to the
   user's locale (juce_SystemStats_linux.cpp getLocaleValue() restores the
   locale that setlocale(LC_ALL, "") returned, which is the new one), and then
   "%f" prints "0,5" and strtod() reads "0.5" as 0. The calling thread gets a
   locale of its own: the process locale (as now, for messages etc.) with C
   numbers. For every thread that formats or parses zynthian's protocol (the
   main thread; the GTK main loop runs there too). Calling it again (after
   GTK set the process locale) replaces the previous one.
*/
void
zyn_use_c_numeric_locale(void);

/// Seconds the exit may take before it ends with JALV_EXIT_TIMED_OUT
#define JALV_EXIT_TIMEOUT 2
#define JALV_EXIT_TIMED_OUT 3

/// Install the exit timeout's handler (SIGALRM)
void
zyn_exit_timeout_init(void);

/// Start the exit timeout (async-signal-safe: for the SIGTERM/SIGINT handler)
void
zyn_exit_timeout_start(void);

/**
   End the program quickly: stop what has effects outside the process (audio,
   the worker, the plugin: deactivate and cleanup, the UI), remove the
   temporary directory, flush stdout and stderr and _exit(status).

   Freeing the LV2 world was most of the exit for plugins with many presets,
   and a host stopping a dozen jalvs waited for it. A plugin stuck in run()
   keeps the audio backend from stopping: after JALV_EXIT_TIMEOUT seconds the
   exit ends anyway, with status JALV_EXIT_TIMED_OUT.
*/
_Noreturn void
zyn_quick_exit(Jalv* jalv, int status);

JALV_END_DECLS

#endif // JALV_ZYNTHIAN_H
