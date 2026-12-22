// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: AGPL-3.0-or-later

#include "clap.h"

#include "backend.h"
#include "clap_plugin.h"
#include "jalv.h"
#include "log.h"
#include "mapper.h"
#include "process.h"
#include "process_setup.h"
#include "string_utils.h"
#include "types.h"
#include "urids.h"

#include <lv2/atom/forge.h>
#include <zix/ring.h>
#include <zix/sem.h>

#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/// Process thread ring sizes: the MIDI buffer for this many cycles (as jalv's)
#define N_BUFFER_CYCLES 16U

bool
jalv_is_clap(const char* const arg)
{
  if (!arg) {
    return false;
  }
  const char* const hash = strchr(arg, '#');
  const size_t      n    = hash ? (size_t)(hash - arg) : strlen(arg);
  return n > 5U && !strncmp(arg + n - 5U, ".clap", 5U);
}

/// A process port of the plugin's
static void
init_port(JalvProcessPort* const port,
          const PortType         type,
          const PortFlow         flow,
          const char* const      symbol,
          const char* const      label)
{
  memset(port, 0, sizeof(*port));
  port->type          = type;
  port->flow          = flow;
  port->symbol        = jalv_strdup(symbol);
  port->label         = jalv_strdup(label);
  port->supports_midi = type == TYPE_EVENT;
}

/// The plugin's audio ports as process ports, one per channel ("in_1", "out_1", ...: jalv's bypass pairs these)
static uint32_t
add_audio_ports(JalvProcess* const    proc,
                JalvClap* const       clap,
                const bool            input,
                uint32_t              index)
{
  ClapjackPlugin* const plugin   = clap->plugin;
  uint32_t              channel  = 0U;
  const uint32_t        n_ports  = clapjack_audio_ports(plugin, input);
  for (uint32_t p = 0U; p < n_ports; ++p) {
    char name[128] = {0};
    clapjack_audio_port_name(plugin, input, p, name, sizeof(name));
    const uint32_t channels = clapjack_audio_port_channels(plugin, input, p);
    for (uint32_t c = 0U; c < channels; ++c) {
      char symbol[32];
      char label[160];
      snprintf(symbol, sizeof(symbol), "%s_%u", input ? "in" : "out", channel + 1U);
      snprintf(label, sizeof(label), "%s %u", name[0] ? name : (input ? "In" : "Out"), c + 1U);
      init_port(&proc->ports[index], TYPE_AUDIO, input ? FLOW_INPUT : FLOW_OUTPUT, symbol, label);
      (input ? clap->input_port : clap->output_port)[channel++] = index++;
    }
  }
  return index;
}

/// The audio channels of a direction
static uint32_t
count_channels(const ClapjackPlugin* const plugin, const bool input)
{
  uint32_t n = 0U;
  for (uint32_t p = 0U; p < clapjack_audio_ports(plugin, input); ++p) {
    n += clapjack_audio_port_channels(plugin, input, p);
  }
  return n;
}

int
jalv_open_clap(Jalv* const jalv, const char* const arg)
{
  JalvSettings* const settings = &jalv->settings;
  JalvProcess* const  proc     = &jalv->process;

  // PATH.clap[#ID]
  char* const path = jalv_strdup(arg);
  char* const hash = strchr(path, '#');
  const char* id   = NULL;
  if (hash) {
    *hash = '\0';
    id    = hash + 1;
  }

  settings->max_block_length = jalv->opts.block_length;
  settings->ui_update_hz     = jalv->opts.update_rate;

  // What the process thread and the frontends use: the mapper, URIDs, forge, semaphores
  jalv->mapper      = jalv_mapper_new();
  jalv->log.urids   = &jalv->urids;
  jalv->log.tracing = jalv->opts.trace;
  zix_sem_init(&jalv->work_lock, 1);
  zix_sem_init(&jalv->done, 0);
  jalv_init_urids(jalv->mapper, &jalv->urids);
  lv2_atom_forge_init(&jalv->forge, jalv_mapper_urid_map(jalv->mapper));
  jalv_process_init(proc, &jalv->urids, jalv->mapper, jalv->opts.trace);

  // The JACK client first: the plugin is made for its sample rate and block length. Without -n, the file's
  // name names it (the plugin's name is known only after loading).
  if (!jalv->opts.name) {
    const char* const slash = strrchr(path, '/');
    char* const       name  = jalv_strdup(slash ? slash + 1 : path);
    char* const       dot   = strrchr(name, '.');
    if (dot) {
      *dot = '\0';
    }
    jalv->opts.name = name;
  }
  if (jalv_backend_open(jalv->backend,
                        &jalv->log,
                        &jalv->urids,
                        settings,
                        proc,
                        &jalv->done,
                        jalv->opts.name,
                        jalv->opts.name_exact)) {
    jalv_log(&jalv->log, JALV_LOG_ERR, "Failed to connect to audio system");
    free(path);
    return -6;
  }

  char                  error[512] = {0};
  ClapjackPlugin* const plugin     = clapjack_load(
    path, id, settings->sample_rate, settings->max_block_length, error, sizeof(error));
  if (!plugin) {
    jalv_log(&jalv->log, JALV_LOG_ERR, "Failed to load %s: %s", arg, error);
    free(path);
    return -9;
  }
  free(path);
  jalv_log(&jalv->log,
           JALV_LOG_INFO,
           "Plugin: %s (%s, %s)",
           clapjack_id(plugin),
           clapjack_name(plugin),
           clapjack_vendor(plugin));
  jalv_log(&jalv->log, JALV_LOG_INFO, "Sample rate: %.0f Hz", settings->sample_rate);
  jalv_log(&jalv->log, JALV_LOG_INFO, "Block length: %u frames", settings->max_block_length);

  // The process thread's state of the plugin
  JalvClap* const clap = (JalvClap*)calloc(1U, sizeof(JalvClap));
  clap->plugin         = plugin;
  clap->n_inputs       = count_channels(plugin, true);
  clap->n_outputs      = count_channels(plugin, false);
  clap->input_port     = (uint32_t*)calloc(clap->n_inputs + 1U, sizeof(uint32_t));
  clap->output_port    = (uint32_t*)calloc(clap->n_outputs + 1U, sizeof(uint32_t));
  clap->inputs         = (const float**)calloc(clap->n_inputs + 1U, sizeof(float*));
  clap->outputs        = (float**)calloc(clap->n_outputs + 1U, sizeof(float*));
  clap->midi_in        = UINT32_MAX;
  clap->midi_out       = UINT32_MAX;

  // Its ports: the audio channels, then a MIDI port each way where it has note ports
  const bool     midi_in  = clapjack_note_ports(plugin, true) > 0U;
  const bool     midi_out = clapjack_note_ports(plugin, false) > 0U;
  const uint32_t n_ports  = clap->n_inputs + clap->n_outputs + midi_in + midi_out;
  proc->ports             = (JalvProcessPort*)calloc(n_ports + 1U, sizeof(JalvProcessPort));
  proc->num_ports         = n_ports;
  uint32_t index          = add_audio_ports(proc, clap, true, 0U);
  index                   = add_audio_ports(proc, clap, false, index);
  if (midi_in) {
    init_port(&proc->ports[index], TYPE_EVENT, FLOW_INPUT, "midi_in", "MIDI In");
    clap->midi_in = index++;
  }
  if (midi_out) {
    init_port(&proc->ports[index], TYPE_EVENT, FLOW_OUTPUT, "midi_out", "MIDI Out");
    clap->midi_out = index++;
  }
  proc->clap = clap;

  // The rings the frontends and the paused process thread read (nothing writes them yet)
  if (!settings->ring_size) {
    settings->ring_size = settings->midi_buf_size * N_BUFFER_CYCLES;
  }
  settings->ring_size = settings->ring_size < 4096U ? 4096U : settings->ring_size;
  proc->ui_to_plugin  = zix_ring_new(NULL, settings->ring_size);
  proc->plugin_to_ui  = zix_ring_new(NULL, settings->ring_size);
  zix_ring_mlock(proc->ui_to_plugin);
  zix_ring_mlock(proc->plugin_to_ui);

  // JACK ports for them, and the bypass's pairs
  jalv_backend_set_metadata(jalv->backend, jalv->opts.jack_metadata);
  for (uint32_t i = 0U; i < proc->num_ports; ++i) {
    jalv_backend_activate_port(jalv->backend, proc, i);
  }
  jalv_backend_setup_bypass(jalv->backend, proc);
  return 0;
}

void
jalv_close_clap(Jalv* const jalv)
{
  JalvClap* const clap = jalv->process.clap;
  if (!clap) {
    return;
  }
  jalv->process.clap = NULL;
  clapjack_free(clap->plugin);
  free(clap->input_port);
  free(clap->output_port);
  free(clap->inputs);
  free(clap->outputs);
  free(clap);
}
