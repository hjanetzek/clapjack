// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: AGPL-3.0-or-later

#include "clap.h"

#include "any_value.h"
#include "backend.h"
#include "clap_notes.h"
#include "clap_plugin.h"
#include "control.h"
#include "jalv.h"
#include "log.h"
#include "mapper.h"
#include "process.h"
#include "process_setup.h"
#include "string_utils.h"
#include "types.h"
#include "urids.h"
#include "zynthian.h"

#include <lilv/lilv.h>

#include <lv2/atom/forge.h>
#include <zix/ring.h>
#include <zix/sem.h>

#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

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

/// A parameter as a jalv control: its symbol is its id in decimal, its value a float as jalv's port controls
static Control*
new_clap_control(LilvWorld* const            world,
                 const LV2_Atom_Forge* const forge,
                 const ClapjackParam* const  param,
                 const double                value)
{
  Control* const control = (Control*)calloc(1U, sizeof(Control));
  char           symbol[16];
  snprintf(symbol, sizeof(symbol), "%u", param->id);
  control->type     = CLAP_PARAM;
  control->id.index = param->id;
  control->symbol   = lilv_new_string(world, symbol);
  control->label    = lilv_new_string(world, param->name);
  control->group    = param->module[0] ? lilv_new_string(world, param->module) : NULL;
  control->value_type = forge->Float;
  const float fvalue  = (float)value;
  any_value_set(&control->value, sizeof(fvalue), forge->Float, &fvalue);
  const bool stepped      = param->flags & CLAPJACK_PARAM_STEPPED;
  control->min            = (float)param->minimum;
  control->max            = (float)param->maximum;
  control->is_integer     = stepped;
  control->is_toggle      = stepped && param->minimum == 0.0 && param->maximum == 1.0;
  control->is_writable    = !(param->flags & CLAPJACK_PARAM_READONLY);
  control->is_readable    = param->flags & CLAPJACK_PARAM_READONLY;
  control->is_hidden      = param->flags & CLAPJACK_PARAM_HIDDEN;
  control->is_modulatable = param->flags & CLAPJACK_PARAM_MODULATABLE;
  return control;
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

  // The plugin windows' kind (--gui): GTK's from clap_gtk.c, before the plugin asks (at its init), else X11
  if (jalv->opts.clap_gui && !strcmp(jalv->opts.clap_gui, "gtk")) {
    const ClapjackWindowProvider* const gtk = clapjack_gtk_windows();
    if (!gtk || !clapjack_set_window_provider(gtk)) {
      jalv_log(&jalv->log, JALV_LOG_WARNING, "No GTK windows (not in this build, or no X display): X11 ones\n");
    }
  } else if (jalv->opts.clap_gui && strcmp(jalv->opts.clap_gui, "x11")) {
    jalv_log(&jalv->log, JALV_LOG_ERR, "Unknown --gui %s (x11 or gtk)\n", jalv->opts.clap_gui);
    free(path);
    return -10;
  }

  // CLAP's thread-pool: offered to the plugin when there are helpers (--threads N), so made before it
  if (jalv->opts.threads > 0) {
    if (!clapjack_set_threads((uint32_t)jalv->opts.threads)) {
      jalv_log(&jalv->log, JALV_LOG_WARNING, "No task threads\n");
    }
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
  clap->reported_latency = UINT32_MAX;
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
  clap->notes = jalv_clap_notes_new(plugin);

  // The rings the frontends and the paused process thread read (nothing writes them yet)
  if (!settings->ring_size) {
    settings->ring_size = settings->midi_buf_size * N_BUFFER_CYCLES;
  }
  settings->ring_size = settings->ring_size < 4096U ? 4096U : settings->ring_size;
  proc->ui_to_plugin  = zix_ring_new(NULL, settings->ring_size);
  proc->plugin_to_ui  = zix_ring_new(NULL, settings->ring_size);
  zix_ring_mlock(proc->ui_to_plugin);
  zix_ring_mlock(proc->plugin_to_ui);

  // Its parameters as controls, in the plugin's order (the protocol's control index)
  clap->world    = lilv_world_new();
  clap->param_id = (uint32_t*)calloc(clapjack_param_count(plugin) + 1U, sizeof(uint32_t));
  for (uint32_t i = 0U; i < clapjack_param_count(plugin); ++i) {
    ClapjackParam param;
    if (clapjack_param_info(plugin, i, &param)) {
      clap->param_id[clap->n_params++] = param.id;
      add_control(&jalv->controls,
                  new_clap_control((LilvWorld*)clap->world,
                                   &jalv->forge,
                                   &param,
                                   clapjack_param_value(plugin, param.id)));
    }
  }
  jalv_log(&jalv->log, JALV_LOG_INFO, "Parameters: %zu", jalv->controls.n_controls);

  // Its latency, which the JACK latency callback adds to the ports' (as an LV2 latency port's)
  proc->plugin_latency = clapjack_latency(plugin);
  jalv_log(&jalv->log, JALV_LOG_INFO, "Latency: %u frames", proc->plugin_latency);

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
  jalv_clap_notes_free(clap->notes); // detached first: the plugin's ring flag
  clapjack_free(clap->plugin);
  // The controls' nodes are the world's: they go with jalv_close()'s free_control() first
  for (size_t i = 0U; i < jalv->controls.n_controls; ++i) {
    free_control(jalv->controls.controls[i]);
  }
  free(jalv->controls.controls);
  jalv->controls.controls   = NULL;
  jalv->controls.n_controls = 0U;
  lilv_world_free((LilvWorld*)clap->world);
  free(clap->param_id);
  free(clap->input_port);
  free(clap->output_port);
  free(clap->inputs);
  free(clap->outputs);
  free(clap);
}

//-----------------------------------------------------------------------------
// The zynthian protocol's commands
//-----------------------------------------------------------------------------

void
jalv_clap_open_notes(Jalv* const jalv)
{
  JalvClap* const clap = jalv->process.clap;
  if (clap && clap->notes && (jalv->opts.notes_fd > 0 || jalv->opts.notes_shm)) {
    jalv_clap_notes_attach(clap->notes, jalv->opts.notes_fd, jalv->opts.notes_shm);
  }
}

bool
jalv_clap_notes(Jalv* const jalv, const char* const line)
{
  JalvClap* const clap = jalv->process.clap;
  return clap && clap->notes && jalv_clap_notes_command(clap->notes, line);
}

/// The control of parameter `id`, or NULL
static Control*
param_control(const Jalv* const jalv, const uint32_t id)
{
  for (size_t i = 0U; i < jalv->controls.n_controls; ++i) {
    Control* const control = jalv->controls.controls[i];
    if (control->type == CLAP_PARAM && control->id.index == id) {
      return control;
    }
  }
  return NULL;
}

/// A control's value as the host knows it now; true if it changed
static bool
take_value(const Jalv* const jalv, Control* const control, const double value)
{
  const float fvalue = (float)value;
  if (any_value_number(&control->value, &jalv->forge) == (double)fvalue) {
    return false;
  }
  any_value_set(&control->value, sizeof(fvalue), jalv->forge.Float, &fvalue);
  return true;
}

static void
report_window(const bool shown)
{
  fprintf(stdout, "#GUI> %s\n", shown ? "shown" : "hidden");
  fflush(stdout);
}

void
jalv_clap_update(Jalv* const jalv)
{
  JalvClap* const clap = jalv->process.clap;
  if (!clap) {
    return;
  }
  clapjack_service(clap->plugin);

  // Its latency to JACK: once running (JACK, PipeWire's too, asks the latency callback
  // only when told to recompute), and again whenever the plugin changes it (it restarts
  // for that)
  const uint32_t latency = clapjack_latency(clap->plugin);
  if (latency != clap->reported_latency && jalv->process.run_state == JALV_RUNNING) {
    jalv->process.plugin_latency = latency;
    clap->reported_latency       = latency;
    jalv_backend_recompute_latencies(jalv->backend);
  }

  // The plugin rescanned its parameters' description: the host is told (#PAR> changed; params gives the new
  // one). The controls stay those clapjack loaded until it runs again.
  // Task helpers refused real-time scheduling: said once (the pool runs tasks serially from then on)
  if (jalv->opts.threads > 0 && !clap->threads_refused) {
    uint64_t st[5] = {0U, 0U, 0U, 0U, 0U};
    clapjack_thread_stats(st);
    if (st[4]) {
      clap->threads_refused = true;
      jalv_log(&jalv->log,
               JALV_LOG_WARNING,
               "Task threads refused real-time scheduling: the plugin's tasks run serially\n");
    }
  }

  // The person closed the plugin's window: said as jalv.gtk3 says it
  if (clap->window_shown && !clapjack_window_open(clap->plugin)) {
    clap->window_shown = false;
    report_window(false);
  }

  // The voices the plugin ended: #NOTE> end ID KEY CHAN plugin|timeout (the host frees its voice), and the
  // ends lost for want of room
  int32_t  end_id      = 0;
  int16_t  end_channel = 0;
  int16_t  end_key     = 0;
  bool     end_timeout = false;
  bool     ended       = false;
  while (clapjack_pop_note_end(clap->plugin, &end_id, &end_channel, &end_key, &end_timeout)) {
    fprintf(stdout,
            "#NOTE> end %d %d %d %s\n",
            (int)end_id,
            (int)end_key,
            (int)end_channel,
            end_timeout ? "timeout" : "plugin");
    ended = true;
  }
  const uint64_t lost = clapjack_note_ends_lost(clap->plugin);
  if (lost) {
    fprintf(stdout, "#NOTE> lost %llu\n", (unsigned long long)lost);
    ended = true;
  }
  if (ended) {
    fflush(stdout);
  }

  // What a rescan changed (#PAR> changed all|info|text …), after what this process printed so far
  fflush(stdout);
  clapjack_params_report(clap->plugin);

  // What the plugin reported, then what changed otherwise (a preset or state load): a #CTR> line each, and
  // none for a value the host set itself (the control has it already)
  uint32_t id    = 0U;
  double   value = 0.0;
  while (clapjack_pop_param(clap->plugin, &id, &value)) {
    Control* const control = param_control(jalv, id);
    if (control && take_value(jalv, control, value)) {
      zyn_control_changed(jalv, control);
    }
  }
  for (size_t i = 0U; i < jalv->controls.n_controls; ++i) {
    Control* const control = jalv->controls.controls[i];
    if (control->type == CLAP_PARAM &&
        take_value(jalv, control, clapjack_param_value(clap->plugin, control->id.index))) {
      zyn_control_changed(jalv, control);
    }
  }
}

double
jalv_clap_value(const Jalv* const jalv, const void* const control)
{
  const Control* const c = (const Control*)control;
  return jalv->process.clap ? clapjack_param_value(jalv->process.clap->plugin, c->id.index) : 0.0;
}

void
jalv_clap_set(Jalv* const jalv, const void* const control, const double value)
{
  Control* const c = (Control*)control;
  if (!jalv->process.clap || !clapjack_set_param(jalv->process.clap->plugin, c->id.index, value)) {
    fprintf(stderr, "error: can't set control %u\n", c->id.index);
    return;
  }
  // As the host stored it (clamped, stepped): no echo of it
  take_value(jalv, c, clapjack_param_value(jalv->process.clap->plugin, c->id.index));
}

/// Where host-side presets are looked for: PWD (where they are saved), then CLAPJACK_PRESET_PATH
static char*
preset_bases(void)
{
  const char* const pwd   = getenv("PWD");
  char              cwd[4096];
  const char* const here  = pwd ? pwd : getcwd(cwd, sizeof(cwd)) ? cwd : ".";
  const char* const extra = getenv("CLAPJACK_PRESET_PATH");
  const size_t      len   = strlen(here) + (extra ? strlen(extra) : 0U) + 2U;
  char* const       bases = (char*)calloc(1U, len);
  snprintf(bases, len, "%s%s%s", here, extra ? ":" : "", extra ? extra : "");
  return bases;
}

void
jalv_clap_print_params(Jalv* const jalv)
{
  static char    line[1U << 16U];
  const uint32_t n       = clapjack_param_list_count(jalv->process.clap->plugin);
  uint32_t       printed = 0U;
  for (uint32_t i = 0U; i < n; ++i) {
    if (clapjack_param_json(jalv->process.clap->plugin, i, line, sizeof(line)) > 0U) {
      fprintf(stdout, "#PAR> %s\n", line);
      ++printed;
    }
  }
  fprintf(stdout, "#PAR> end %u\n", printed); // also for none: the host knows the list is complete
  fflush(stdout);
}

void
jalv_clap_ui(Jalv* const jalv, const char* const what)
{
  JalvClap* const clap = jalv->process.clap;
  bool            show = false;
  if (!strcmp(what, "show")) {
    show = true;
  } else if (!strcmp(what, "toggle")) {
    show = !clap->window_shown;
  } else if (strcmp(what, "hide")) {
    fprintf(stderr, "error: invalid command\n");
    return;
  }
  char        error[512] = {0};
  const char* title      = jalv->opts.name ? jalv->opts.name : clapjack_name(clap->plugin);
  if (!clapjack_show_window(clap->plugin, show, title, error, sizeof(error))) {
    fprintf(stderr, "error: no plugin window: %s\n", error);
    show = false;
  }
  clap->window_shown = show && clapjack_window_open(clap->plugin);
  report_window(clap->window_shown);
}

bool
jalv_clap_window_shown(const Jalv* const jalv)
{
  return jalv->process.clap && jalv->process.clap->window_shown;
}

void
jalv_clap_print_threads(Jalv* const jalv)
{
  uint64_t st[5] = {0U, 0U, 0U, 0U, 0U};
  double   bl[5] = {0.0, 0.0, 0.0, 0.0, 0.0};
  clapjack_thread_stats(st);
  clapjack_block_stats(jalv->process.clap->plugin, bl);
  fprintf(stdout,
          "#THR> helpers %llu requests %llu tasks %llu helped %llu serial %llu blocks %.0f block_us %.1f "
          "max_us %.1f idle %.0f errors %.0f\n",
          (unsigned long long)st[0],
          (unsigned long long)st[1],
          (unsigned long long)st[2],
          (unsigned long long)st[3],
          (unsigned long long)st[4],
          bl[0],
          bl[0] > 0.0 ? bl[1] / bl[0] : 0.0,
          bl[2],
          bl[3],
          bl[4]);
  fflush(stdout);
}

void
jalv_clap_print_presets(Jalv* const jalv)
{
  ClapjackPlugin* const plugin = jalv->process.clap->plugin;
  char* const           bases  = preset_bases();
  const uint32_t        n      = clapjack_preset_count(plugin, bases);
  free(bases);
  char     uri[4096];
  char     name[1024];
  uint32_t printed = 0U;
  for (uint32_t i = 0U; i < n; ++i) {
    if (clapjack_preset(plugin, i, uri, sizeof(uri), name, sizeof(name))) {
      fprintf(stdout, "#PRS> %s (%s)\n", uri, name);
      ++printed;
    }
  }
  fprintf(stdout, "#PRS> end %u\n", printed); // also for none: the host knows the list is complete
  fflush(stdout);
}

void
jalv_clap_load_preset(Jalv* const jalv, const char* const uri)
{
  char error[1024] = {0};
  if (!clapjack_load_preset(jalv->process.clap->plugin, uri, error, sizeof(error))) {
    fprintf(stderr, "error: unknown preset <%s>: %s\n", uri, error);
  }
}

void
jalv_clap_save_preset(Jalv* const jalv, const char* const arg)
{
  char* const       copy  = jalv_strdup(arg);
  char* const       comma = strchr(copy, ',');
  const char* const bank  = comma ? copy : NULL;
  const char* const label = comma ? comma + 1 : copy;
  if (comma) {
    *comma = '\0';
  }
  const char* const pwd = getenv("PWD");
  char              cwd[4096];
  const char* const base = pwd ? pwd : getcwd(cwd, sizeof(cwd)) ? cwd : ".";

  char uri[4096]    = {0};
  char error[1024]  = {0};
  if (clapjack_save_preset(
        jalv->process.clap->plugin, base, bank, label, uri, sizeof(uri), error, sizeof(error))) {
    fprintf(stdout, "#PRS> %s (%s)\n", uri, label);
  } else {
    fprintf(stdout, "#STA> error save preset: %s\n", error);
  }
  free(copy);
}

void
jalv_clap_save_state(Jalv* const jalv, const char* const dir)
{
  char error[1024] = {0};
  if (clapjack_save_state(jalv->process.clap->plugin, dir, error, sizeof(error))) {
    fprintf(stdout, "#STA> saved %s\n", dir);
  } else {
    fprintf(stdout, "#STA> error save state: %s\n", error);
  }
}

void
jalv_clap_load_state(Jalv* const jalv, const char* const path)
{
  char error[1024] = {0};
  if (clapjack_load_state(jalv->process.clap->plugin, path, error, sizeof(error))) {
    fprintf(stdout, "#STA> loaded %s\n", path);
  } else {
    fprintf(stdout, "#STA> error load state: %s\n", error);
  }
}
