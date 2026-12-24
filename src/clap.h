// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: AGPL-3.0-or-later

#ifndef JALV_CLAP_H
#define JALV_CLAP_H

// clapjack: a CLAP plugin in place of the LV2 instance (clap_plugin.h, the Rust library in rust/). The JACK
// client, the frontends and the zynthian protocol stay jalv's; the plugin's ports become the process ports
// (one audio port per channel, a MIDI port each way where the plugin has note ports), and the JACK process
// callback runs it with jalv_clap_process().

#include "attributes.h"
#include "clap_plugin.h"
#include "types.h"

#include <stdbool.h>
#include <stdint.h>

JALV_BEGIN_DECLS

/// Events a block takes and gives at most
#define JALV_CLAP_MAX_EVENTS 512U

/// The process thread's state of a CLAP plugin
typedef struct {
  ClapjackPlugin* plugin;
  uint32_t        n_inputs;    ///< Audio input channels
  uint32_t        n_outputs;   ///< Audio output channels
  uint32_t*       input_port;  ///< Process port of each input channel
  uint32_t*       output_port; ///< Process port of each output channel
  const float**   inputs;      ///< This cycle's input buffers
  float**         outputs;     ///< This cycle's output buffers
  uint32_t        midi_in;     ///< Process port of the MIDI input, or UINT32_MAX
  uint32_t        midi_out;    ///< Process port of the MIDI output, or UINT32_MAX
  ClapjackEvent   events[JALV_CLAP_MAX_EVENTS];     ///< This cycle's input events
  ClapjackEvent   out_events[JALV_CLAP_MAX_EVENTS]; ///< This cycle's output events
  void*           world; ///< An empty LilvWorld: the parameter controls' symbol and label nodes
  uint32_t*       param_id;  ///< The parameter id of each control (the automation's targets)
  uint32_t        n_params;  ///< Controls
  uint32_t        reported_latency; ///< The latency JACK was told of (UINT32_MAX: none yet)
  bool            threads_refused;  ///< The task helpers' refusal of real-time scheduling was logged
  bool            window_shown;     ///< The plugin's window is open (#GUI> shown said)
  struct JalvClapNotesImpl* notes;  ///< The note ring's reader (clap_notes.h)
} JalvClap;

/// Whether the plugin argument names a CLAP plugin: PATH.clap, or PATH.clap#ID
bool
jalv_is_clap(const char* arg);

/// Open the CLAP plugin of `arg` (PATH.clap[#ID]) instead of an LV2 plugin: the JACK client (for the sample
/// rate and block length), the plugin, and its ports. Zero on success. Main thread.
int
jalv_open_clap(Jalv* jalv, const char* arg);

/// Free the plugin (after the process thread stopped). Main thread.
void
jalv_close_clap(Jalv* jalv);

// The zynthian protocol's commands for a CLAP plugin (src/zynthian.c dispatches; all main thread)

/// The plugin's main-thread work, then a #CTR> line for each parameter it changed (jalv_update)
void
jalv_clap_update(Jalv* jalv);

/// A parameter control's current value (as the host last knew it)
double
jalv_clap_value(const Jalv* jalv, const void* control);

/// Set a parameter control's value: it reaches the plugin at the next block
void
jalv_clap_set(Jalv* jalv, const void* control, double value);

/// "params": a #PAR> line per parameter, its JSON description (as clapjack --describe gives it)
void
jalv_clap_print_params(Jalv* jalv);

/// The GTK plugin windows (src/clap_gtk.c), NULL in a build without GTK
const ClapjackWindowProvider*
clapjack_gtk_windows(void);

/// "ui show|hide|toggle": the plugin's own window, #GUI> shown|hidden (as jalv.gtk3's)
void
jalv_clap_ui(Jalv* jalv, const char* what);

/// Whether the plugin's window is open (false for no CLAP plugin)
bool
jalv_clap_window_shown(const Jalv* jalv);

/// The note ring given on the command line (--notes-fd, --notes-shm), attached: "#NOTE> ring attached N" or
/// "#NOTE> ring error WHY" before the prompt
void
jalv_clap_open_notes(Jalv* jalv);

/// "notes attach NAME", "notes detach", "notes stats" (clap_notes.h); false: not one of them
bool
jalv_clap_notes(Jalv* jalv, const char* line);

/// "threads": #THR> helpers N requests R tasks T helped H blocks B block_us AVG max_us MAX (CLAP's
/// thread-pool, --threads; the plugin's processed blocks and their mean and longest time)
void
jalv_clap_print_threads(Jalv* jalv);

/// "presets": a #PRS> line per preset (the plugin's own, then the host-side ones under PWD and
/// CLAPJACK_PRESET_PATH)
void
jalv_clap_print_presets(Jalv* jalv);

/// "preset URI" (presetd/presetn alike: a CLAP preset or state sets what it holds)
void
jalv_clap_load_preset(Jalv* jalv, const char* uri);

/// "save preset [BANK,]LABEL": a host-side preset in PWD/PLUGIN.presets.clap/LABEL/, "#PRS> URI (LABEL)" or
/// "#STA> error save preset: REASON"
void
jalv_clap_save_preset(Jalv* jalv, const char* arg);

/// "save state DIR": "#STA> saved DIR" or "#STA> error save state: REASON"
void
jalv_clap_save_state(Jalv* jalv, const char* dir);

/// "load state PATH": "#STA> loaded PATH" or "#STA> error load state: REASON"
void
jalv_clap_load_state(Jalv* jalv, const char* path);

JALV_END_DECLS

#endif // JALV_CLAP_H
