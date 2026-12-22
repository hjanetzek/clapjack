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

JALV_END_DECLS

#endif // JALV_CLAP_H
