// Copyright 2026 zynthian contributors
// SPDX-License-Identifier: ISC

#include "zynthian.h"

#include "any_value.h"
#include "automation.h"
#include "backend.h"
#include "control.h"
#include "jalv.h"
#include "mapper.h"
#include "port.h"
#include "state.h"
#include "string_utils.h"

#include <lilv/lilv.h>
#include <lv2/atom/atom.h>
#include <lv2/atom/forge.h>
#include <lv2/port-props/port-props.h>
#include <lv2/presets/presets.h>
#include <lv2/state/state.h>

#include <zix/filesystem.h>

#include <errno.h>
#include <locale.h>
#include <signal.h>
#include <time.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

// The line last printed: a control repeating its value isn't printed again
// (e.g. Surge XT's bypass)
static int   last_index = -1;

ZynCommandHandler zyn_fallback = NULL;
bool              zyn_muted       = false;
bool              zyn_stdin_ended = false;

/// #CTR>/#MON> lines printed for changes
unsigned zyn_n_changes = 0U;
static float last_value = 0.0f;

static int
control_index(const Jalv* const jalv, const Control* const control)
{
  for (size_t i = 0U; i < jalv->controls.n_controls; ++i) {
    if (jalv->controls.controls[i] == control) {
      return (int)i;
    }
  }
  return -1;
}

static bool
is_string_type(const Jalv* const jalv, const uint32_t type)
{
  return type == jalv->forge.Path || type == jalv->forge.String ||
         type == jalv->forge.URI;
}

static void
print_line(const Jalv* const    jalv,
           const char* const    prefix,
           const int            index,
           const Control* const control)
{
  const char* const sym = lilv_node_as_string(control->symbol);
  if (is_string_type(jalv, control->value.type)) {
    const char* const str = (const char*)any_value_data(&control->value);
    fprintf(stdout, "%s %d#%s=%s\n", prefix, index, sym, str ? str : "");
  } else {
    fprintf(stdout,
            "%s %d#%s=%f\n",
            prefix,
            index,
            sym,
            any_value_number(&control->value, &jalv->forge));
  }
}

/// A control's line with its current value: an automated port's from the
/// process (its values reach control->value only while a UI shows them)
static void
print_current_line(const Jalv* const    jalv,
                   const char* const    prefix,
                   const int            index,
                   const Control* const control)
{
  if (control->type == CLAP_PARAM) { // clapjack: the value the host knows now
    fprintf(stdout,
            "%s %d#%s=%f\n",
            prefix,
            index,
            lilv_node_as_string(control->symbol),
            jalv_clap_value(jalv, control));
    return;
  }
  if (control->type != PORT || !jalv_automation_drives(jalv, (uint32_t)index)) {
    print_line(jalv, prefix, index, control);
    return;
  }
  fprintf(stdout,
          "%s %d#%s=%f\n",
          prefix,
          index,
          lilv_node_as_string(control->symbol),
          (double)jalv->process.controls_buf[control->id.index]);
}

void
zyn_control_changed(const Jalv* const jalv, const Control* const control)
{
  const int index = control_index(jalv, control);
  if (index < 0 || zyn_muted) {
    return;
  }

  // The echo of an automated value is no news (the process thread decided it
  // when the plugin sent it)
  if (jalv->automated_echo) {
    return;
  }

  const bool is_monitor = !control->is_writable;
  if (is_monitor && !jalv->opts.print_controls) {
    return; // Output ports only with -p
  }

  if ((control->type == PROPERTY || control->type == CLAP_PARAM) &&
      !is_string_type(jalv, control->value.type)) {
    // Where a ramp of an automated property starts from
    jalv_automation_plugin_value(
      jalv, (uint32_t)index, (float)any_value_number(&control->value, &jalv->forge));
  }

  if (!is_string_type(jalv, control->value.type)) {
    const float value = (float)any_value_number(&control->value, &jalv->forge);
    if (index == last_index && value == last_value) {
      return;
    }
    last_index = index;
    last_value = value;
  } else {
    last_index = -1;
  }

  print_line(jalv, is_monitor ? "#MON>" : "#CTR>", index, control);
  fflush(stdout);
  ++zyn_n_changes;
}

/// Whether the soft bypass is on (or fading in)
static bool
zyn_bypassed(const Jalv* const jalv)
{
  const int bypass = __atomic_load_n(&jalv->process.bypass, __ATOMIC_ACQUIRE);
  return bypass == JALV_BYPASS_ON || bypass == JALV_BYPASS_FADE_IN;
}

/// Switch the soft bypass on or off (a crossfade over the next block)
static void
zyn_set_bypass(Jalv* const jalv, const char* const text)
{
  char*        end   = NULL;
  const double value = strtod(text, &end);
  if (end == text) {
    fprintf(stderr, "error: expected a number\n");
    return;
  }
  if ((value != 0.0) != zyn_bypassed(jalv)) {
    __atomic_store_n(&jalv->process.bypass,
                     value != 0.0 ? JALV_BYPASS_FADE_IN : JALV_BYPASS_FADE_OUT,
                     __ATOMIC_RELEASE);
  }
}

void
zyn_print_controls(const Jalv* const jalv,
                   const bool        writable,
                   const bool        readable)
{
  for (size_t i = 0U; i < jalv->controls.n_controls; ++i) {
    const Control* const control = jalv->controls.controls[i];
    if (control->is_writable && writable) {
      print_current_line(jalv, "#CTR>", (int)i, control);
    } else if (control->is_readable && readable) {
      print_current_line(jalv, "#MON>", (int)i, control);
    }
  }
  if (writable) {
    fprintf(stdout, "bypass=%d\n", zyn_bypassed(jalv) ? 1 : 0);
  }
  fflush(stdout);
}

static int
print_preset(Jalv* const     jalv,
             const LilvNode* node,
             const LilvNode* title,
             void* const     data)
{
  (void)jalv;
  (void)data;
  fprintf(stdout,
          "#PRS> %s (%s)\n",
          lilv_node_as_string(node),
          lilv_node_as_string(title));
  return 0;
}

/// Set a control from the text of a command (zynthian's forms: a number, or a path as is)
static void
set_control(Jalv* const jalv, Control* const control, const char* const text)
{
  const LV2_Atom_Forge* const forge = &jalv->forge;
  const uint32_t              type  = control->value_type;

  if (is_string_type(jalv, type)) {
    jalv_set_control(
      jalv, control, (uint32_t)strlen(text) + 1U, type, text);
    return;
  }

  char*        end   = NULL;
  const double value = strtod(text, &end);
  if (end == text) {
    fprintf(stderr, "error: expected a number\n");
    return;
  }

  if (control->type == PORT || type == forge->Float || !type) {
    const float fval = (float)value;
    jalv_set_control(jalv, control, sizeof(fval), forge->Float, &fval);
    if (control->type == PORT) {
      // The plugin UI and the generic controls follow (no #CTR> echo)
      zyn_muted = true;
      jalv_host_port_event(jalv, control->id.index, fval);
      zyn_muted = false;
    }
  } else if (type == forge->Double) {
    jalv_set_control(jalv, control, sizeof(value), type, &value);
  } else if (type == forge->Int || type == forge->Bool) {
    const int32_t ival = (int32_t)value;
    jalv_set_control(jalv, control, sizeof(ival), type, &ival);
  } else if (type == forge->Long) {
    const int64_t lval = (int64_t)value;
    jalv_set_control(jalv, control, sizeof(lval), type, &lval);
  } else {
    fprintf(stderr, "error: unsupported value type\n");
  }
}

static bool
is_symbol_char(const char c)
{
  return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
         (c >= '0' && c <= '9') || c == '_';
}

static void
load_preset(Jalv* const jalv, const char* const uri)
{
  LilvNode* const preset = lilv_new_uri(jalv->world, uri);
  if (!preset) {
    return;
  }
  lilv_world_load_resource(jalv->world, preset);
  if (jalv_apply_preset(jalv, preset)) {
    fprintf(stderr, "error: unknown preset <%s>\n", uri);
  }
  lilv_node_free(preset);
}

//-----------------------------------------------------------------------------
// Presets and states
//-----------------------------------------------------------------------------

/// The value of an input control port to save, but none for pprops:notAutomatic
/// ports (an option, not a sound parameter: a preset or state doesn't change it)
static const void*
get_port_value_automatic(const char* const port_symbol,
                         void* const       user_data,
                         uint32_t* const   size,
                         uint32_t* const   type)
{
  static LilvNode* not_automatic = NULL;

  Jalv* const           jalv = (Jalv*)user_data;
  const JalvPort* const port = jalv_port_by_symbol(jalv, port_symbol);
  if (!not_automatic) {
    not_automatic = lilv_new_uri(jalv->world, LV2_PORT_PROPS__notAutomatic);
  }
  if (!port || port->flow != FLOW_INPUT || port->type != TYPE_CONTROL ||
      lilv_port_has_property(jalv->plugin, port->lilv_port, not_automatic)) {
    *size = *type = 0;
    return NULL;
  }
  *size = sizeof(float);
  *type = jalv->forge.Float;
  // An automated port's base, not the automated value (lilv copies it)
  static float base = 0.0f;
  return jalv_automation_port_base(jalv, port->index, &base)
           ? &base
           : &jalv->process.controls_buf[port->index];
}

/// The plugin's state now; its files (state:makePath) go into dir
static LilvState*
state_from_instance(Jalv* const jalv, const char* const dir)
{
  return lilv_state_new_from_instance(jalv->plugin,
                                      jalv->process.instance,
                                      jalv_mapper_urid_map(jalv->mapper),
                                      jalv->temp_dir,
                                      dir,
                                      dir,
                                      dir,
                                      get_port_value_automatic,
                                      jalv,
                                      LV2_STATE_IS_POD | LV2_STATE_IS_PORTABLE,
                                      NULL);
}

/// Letters, digits, '_', '-' and '.' only (file names)
static void
fix_filename(char* const name)
{
  for (char* c = name; *c; ++c) {
    if (!((*c >= 'a' && *c <= 'z') || (*c >= 'A' && *c <= 'Z') ||
          (*c >= '0' && *c <= '9') || *c == '_' || *c == '-' || *c == '.')) {
      *c = '_';
    }
  }
}

/// "save preset [BANK_URI,]LABEL": into PWD/PLUGIN.presets.lv2/LABEL.ttl
/// (zynthian runs jalv in its presets directory), "#PRS> URI (LABEL)" or
/// "#STA> error save preset: REASON"
static void
save_preset(Jalv* const jalv, const char* const arg)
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

  char* const plugin = jalv_strdup(lilv_node_as_string(jalv->plugin_name));
  fix_filename(plugin);
  const size_t dir_len = strlen(base) + strlen(plugin) + 16U;
  char* const  dir     = (char*)calloc(1, dir_len);
  snprintf(dir, dir_len, "%s/%s.presets.lv2/", base, plugin);

  char* const file = (char*)calloc(1, strlen(label) + 5U);
  snprintf(file, strlen(label) + 5U, "%s.ttl", label);
  fix_filename(file);

  LV2_URID_Map* const   map   = jalv_mapper_urid_map(jalv->mapper);
  LV2_URID_Unmap* const unmap = jalv_mapper_urid_unmap(jalv->mapper);
  LilvState* const      state = state_from_instance(jalv, dir);
  int                   st    = !state;
  if (state) {
    lilv_state_set_label(state, label);
    if (bank) {
      const LV2_URID bank_key = map->map(map->handle, LV2_PRESETS__bank);
      const LV2_URID bank_uri = map->map(map->handle, bank);
      lilv_state_set_metadata(state,
                              bank_key,
                              &bank_uri,
                              sizeof(bank_uri),
                              map->map(map->handle, LV2_ATOM__URID),
                              LV2_STATE_IS_POD | LV2_STATE_IS_PORTABLE);
    }
    st = lilv_state_save(jalv->world, map, unmap, state, NULL, dir, file);
    lilv_state_free(jalv->preset);
    jalv->preset = state;
  }

  if (st) {
    fprintf(stdout, "#STA> error save preset: can't save %s%s\n", dir, file);
  } else {
    // The new preset in the world, and its URI for the host
    LilvNode* const bundle = lilv_new_file_uri(jalv->world, NULL, dir);
    lilv_world_unload_bundle(jalv->world, bundle);
    lilv_world_load_bundle(jalv->world, bundle);
    lilv_node_free(bundle);
    fprintf(stdout, "#PRS> file://%s%s (%s)\n", dir, file, label);
  }

  free(file);
  free(dir);
  free(plugin);
  free(copy);
}

/// "save state DIR": the plugin's state as a bundle (DIR/state.ttl and the
/// plugin's files), "#STA> saved DIR" or "#STA> error save state: REASON"
static void
save_state(Jalv* const jalv, const char* const dir)
{
  LV2_URID_Map* const   map   = jalv_mapper_urid_map(jalv->mapper);
  LV2_URID_Unmap* const unmap = jalv_mapper_urid_unmap(jalv->mapper);

  // The plugin's files (state:makePath) go into the bundle too
  const size_t len = strlen(dir);
  jalv->save_dir   = (char*)calloc(1, len + 2U);
  snprintf(jalv->save_dir, len + 2U, "%s%s", dir, len && dir[len - 1] == '/' ? "" : "/");

  LilvState* const state     = state_from_instance(jalv, dir);
  const bool       got_state = state != NULL;
  const int        st        = state ? lilv_state_save(
                              jalv->world, map, unmap, state, NULL, dir, "state.ttl")
                                 : 1;
  lilv_state_free(state);
  free(jalv->save_dir);
  jalv->save_dir = NULL;

  if (st) {
    fprintf(stdout,
            "#STA> error save state: %s %s\n",
            got_state ? "can't save to" : "can't get the plugin's state for",
            dir);
  } else {
    fprintf(stdout, "#STA> saved %s\n", dir);
  }
}

/// "load state PATH": a state saved with "save state" (its bundle directory or
/// its file), "#STA> loaded FILE" or "#STA> error load state: REASON"
static void
load_state(Jalv* const jalv, const char* const path)
{
  const size_t len  = strlen(path);
  const bool   ttl  = len > 4U && !strcmp(path + len - 4U, ".ttl");
  char* const  file = (char*)calloc(1, len + 16U);
  snprintf(file,
           len + 16U,
           "%s%s",
           path,
           ttl                                 ? ""
           : len && path[len - 1U] == '/'      ? "state.ttl"
                                               : "/state.ttl");

  LilvState* const state = lilv_state_new_from_file(
    jalv->world, jalv_mapper_urid_map(jalv->mapper), NULL, file);
  if (!state) {
    fprintf(stdout, "#STA> error load state: can't load %s\n", file);
  } else {
    jalv_apply_state(jalv, state);
    lilv_state_free(jalv->preset);
    jalv->preset = state;
    fprintf(stdout, "#STA> loaded %s\n", file);
  }
  free(file);
}

/**
   The control of a command's "INDEX|SYMBOL VALUE" (set, base).

   @param value Set to the text of the value.
   @param bypass Set if the control is "bypass" (no control has that symbol).
   @return The control, or NULL (an error printed, unless bypass).
*/
static Control*
command_control(Jalv* const        jalv,
                const char*        p,
                const char** const value,
                bool* const        bypass)
{
  *bypass = false;
  while (*p == ' ') {
    ++p;
  }

  Control* control = NULL;
  char     sym[1024];
  size_t   n = 0U;
  while (is_symbol_char(p[n]) && n < sizeof(sym) - 1U) {
    sym[n] = p[n];
    ++n;
  }
  sym[n] = '\0';
  if (!n || (p[n] != ' ' && p[n] != '\0')) {
    fprintf(stderr, "error: expected a control index or symbol\n");
    return NULL;
  }

  char*               end   = NULL;
  const unsigned long index = strtoul(sym, &end, 10);
  if (*end == '\0') {
    if (index >= jalv->controls.n_controls) {
      fprintf(stderr, "error: control index out of range\n");
      return NULL;
    }
    control = jalv->controls.controls[index];
  } else {
    control = get_named_control(&jalv->controls, sym);
  }

  p += n;
  while (*p == ' ') {
    ++p;
  }
  *value = p;

  if (!control && !strcmp(sym, "bypass")) {
    *bypass = true;
  } else if (!control) {
    fprintf(stderr, "error: unknown control `%s'\n", sym);
  }
  return control;
}

/// "base INDEX|SYMBOL VALUE": a control's base under the automation (what presets
/// and states store), the plugin's value left alone; a control the automation
/// doesn't drive is set
static void
set_base(Jalv* const jalv, const char* const args)
{
  const char*    text    = NULL;
  bool           bypass  = false;
  Control* const control = command_control(jalv, args, &text, &bypass);
  if (bypass) {
    fprintf(stderr, "error: bypass has no base\n");
  }
  if (!control) {
    return;
  }

  const int index = control_index(jalv, control);
  if (!is_string_type(jalv, control->value_type) && index >= 0) {
    char*        end   = NULL;
    const double value = strtod(text, &end);
    if (end == text) {
      fprintf(stderr, "error: expected a number\n");
      return;
    }
    if (jalv_automation_set_base(jalv, (uint32_t)index, (float)value)) {
      return;
    }
  }
  set_control(jalv, control, text);
}

bool
zyn_process_command(Jalv* const jalv, const char* const line)
{
  if (!strncmp(line, "set ", 4)) {
    const char*    text    = NULL;
    bool           bypass  = false;
    Control* const control = command_control(jalv, line + 4, &text, &bypass);
    if (bypass) {
      zyn_set_bypass(jalv, text);
    } else if (control) {
      set_control(jalv, control, text);
    }
    return false;
  }

  if (jalv_automation_command(jalv, line)) {
    // Timed automation: at/ramp/release, automation stats
  } else if (!strncmp(line, "base ", 5)) {
    set_base(jalv, line + 5);
  } else if (!strncmp(line, "bypass ", 7)) {
    zyn_set_bypass(jalv, line + 7);
  } else if (!strncmp(line, "save preset ", 12)) {
    if (jalv->process.clap) {
      jalv_clap_save_preset(jalv, line + 12);
    } else {
      save_preset(jalv, line + 12);
    }
  } else if (!strncmp(line, "save state ", 11)) {
    if (jalv->process.clap) {
      jalv_clap_save_state(jalv, line + 11);
    } else {
      save_state(jalv, line + 11);
    }
  } else if (!strncmp(line, "load state ", 11)) {
    if (jalv->process.clap) {
      jalv_clap_load_state(jalv, line + 11);
    } else {
      load_state(jalv, line + 11);
    }
  } else if (!strcmp(line, "controls")) {
    zyn_print_controls(jalv, true, false);
  } else if (!strcmp(line, "monitors")) {
    zyn_print_controls(jalv, false, true);
  } else if (jalv->process.clap && !strncmp(line, "ui ", 3)) {
    jalv_clap_ui(jalv, line + 3);
  } else if (jalv->process.clap && !strncmp(line, "notes ", 6) && jalv_clap_notes(jalv, line)) {
    // the note ring's commands
  } else if (jalv->process.clap && !strcmp(line, "threads")) {
    jalv_clap_print_threads(jalv);
  } else if (jalv->process.clap && !strcmp(line, "params")) {
    jalv_clap_print_params(jalv);
  } else if (!strcmp(line, "presets")) {
    if (jalv->process.clap) {
      jalv_clap_print_presets(jalv);
    } else {
      jalv_unload_presets(jalv);
      jalv_load_presets(jalv, print_preset, NULL);
      fflush(stdout);
    }
  } else if (!strncmp(line, "preset ", 7)) {
    if (jalv->process.clap) {
      jalv_clap_load_preset(jalv, line + 7);
    } else {
      load_preset(jalv, line + 7);
    }
  } else if (jalv->process.clap &&
             (!strncmp(line, "presetd ", 8) || !strncmp(line, "presetn ", 8))) {
    jalv_clap_load_preset(jalv, line + 8); // a CLAP preset sets what it holds
  } else if (!strncmp(line, "presetd ", 8) || !strncmp(line, "presetn ", 8)) {
    // Defaulting the controls the preset lacks (d) or never (n), whatever -D says
    const int unset_default  = jalv->opts.unset_default;
    jalv->opts.unset_default = line[6] == 'd';
    load_preset(jalv, line + 8);
    jalv->opts.unset_default = unset_default;
  } else if (!strcmp(line, "quit")) {
    return true;
  } else if (!strcmp(line, "help")) {
    fprintf(stdout,
            "Commands:\n"
            "  help              Display this help message\n"
            "  controls          Print settable control values (#CTR>), then bypass=N\n"
            "  monitors          Print output control values (#MON>)\n"
            "  presets           Print available presets (#PRS>)\n"
            "  preset URI        Set preset (presetd: defaulting the controls it lacks,\n"
            "                    presetn: never; preset: as -D says)\n"
            "  save preset [BANK_URI,]LABEL\n"
            "                    Save a preset into PWD/PLUGIN.presets.lv2\n"
            "                    (without the notAutomatic port values)\n"
            "  save state DIR    Save the plugin state as a bundle in DIR (#STA>)\n"
            "  load state PATH   Load a state saved with `save state' (#STA>)\n"
            "  set INDEX VALUE   Set control value by control index\n"
            "  set SYMBOL VALUE  Set control value by symbol\n"
            "  SYMBOL=VALUE      Set control value by symbol\n"
            "  base INDEX|SYMBOL VALUE\n"
            "                    Set the base of an automated control: what presets\n"
            "                    and states store, the plugin's value left alone\n"
            "                    (a control the automation doesn't drive: set)\n"
            "  bypass 0|1        Soft bypass (inputs to outputs, crossfaded)\n"
            "  ui show|hide|toggle\n"
            "                    Show or hide the plugin UI window (GTK, -H)\n"
            "  at T set INDEX VALUE\n"
            "                    Set a control at time T (timed automation):\n"
            "                    T is CLOCK_MONOTONIC us, +us from now or @frames\n"
            "  ramp INDEX VALUE DUR [at T] [log]\n"
            "                    Ramp a control to VALUE in DUR us (from T, else now)\n"
            "  release INDEX [at T]\n"
            "                    End a control's automation (it keeps its value)\n"
            "  automation stats  Print the automation counters (#AUT> stats ...)\n"
            "  quit              Quit this program\n");
  } else if (line[0] == '\0') {
    // Nothing
  } else {
    // SYMBOL=VALUE
    size_t n = 0U;
    while (is_symbol_char(line[n])) {
      ++n;
    }
    if (n && line[n] == '=') {
      char sym[1024];
      if (n >= sizeof(sym)) {
        fprintf(stderr, "error: symbol too long\n");
        return false;
      }
      memcpy(sym, line, n);
      sym[n]                 = '\0';
      Control* const control = get_named_control(&jalv->controls, sym);
      if (control) {
        set_control(jalv, control, line + n + 1);
      } else if (!strcmp(sym, "bypass")) {
        zyn_set_bypass(jalv, line + n + 1);
      } else {
        fprintf(stderr, "error: unknown control `%s'\n", sym);
      }
    } else if (zyn_fallback) {
      return zyn_fallback(jalv, line);
    } else {
      fprintf(stderr, "error: invalid command (try `help')\n");
    }
  }

  return false;
}

void
zyn_print_prompt(Jalv* const jalv)
{
  // The initial port values (from the plugin's default state, in the ring)
  jalv_update(jalv);

  // The properties' initial values: the plugin's answer to the patch:Get at
  // the start (at most 100 ms)
  bool has_properties = false;
  for (size_t i = 0U; i < jalv->controls.n_controls; ++i) {
    has_properties |= jalv->controls.controls[i]->type == PROPERTY;
  }
  if (has_properties && jalv->process.control_in != UINT32_MAX) {
    const unsigned n0 = zyn_n_changes;
    for (unsigned i = 0U; i < 20U && zyn_n_changes == n0; ++i) {
      const struct timespec delay = {0, 5000000};
      nanosleep(&delay, NULL);
      jalv_update(jalv);
    }
  }

  // clapjack: the parameters' initial values, as jalv prints its control ports' (the outputs with -p)
  if (jalv->process.clap) {
    for (size_t i = 0U; i < jalv->controls.n_controls; ++i) {
      const Control* const control = jalv->controls.controls[i];
      if (control->is_writable) {
        print_current_line(jalv, "#CTR>", (int)i, control);
      } else if (jalv->opts.print_controls) {
        print_current_line(jalv, "#MON>", (int)i, control);
      }
    }
  }

  fprintf(stdout, "> \n");
  fflush(stdout);
}

bool
zyn_read_commands(Jalv* const jalv, const int fd)
{
  static char   buf[65536];
  static size_t len = 0U;

  const ssize_t r = read(fd, buf + len, sizeof(buf) - 1U - len);
  if (r == 0) {
    zyn_stdin_ended = true;
    return true; // End of stdin
  }
  if (r < 0) {
    return errno != EAGAIN && errno != EINTR;
  }
  len += (size_t)r;

  bool   quit  = false;
  size_t start = 0U;
  for (size_t i = 0U; i < len && !quit; ++i) {
    if (buf[i] == '\n') {
      buf[i] = '\0';
      if (i > start && buf[i - 1] == '\r') {
        buf[i - 1] = '\0';
      }
      quit  = zyn_process_command(jalv, buf + start);
      start = i + 1U;
    }
  }

  memmove(buf, buf + start, len - start);
  len -= start;
  if (len == sizeof(buf) - 1U) {
    fprintf(stderr, "error: command too long\n");
    len = 0U;
  }

  fflush(stdout);
  return quit;
}

//-----------------------------------------------------------------------------
// Exit
//-----------------------------------------------------------------------------

static void
exit_timeout_handler(const int sig)
{
  (void)sig;
  static const char msg[] = "error: exit timed out (plugin stuck?)\n";
  if (write(STDERR_FILENO, msg, sizeof(msg) - 1) < 0) {
    // Nothing to do: ending anyway
  }
  _exit(JALV_EXIT_TIMED_OUT);
}

void
zyn_exit_timeout_init(void)
{
  signal(SIGALRM, exit_timeout_handler);
}

void
zyn_exit_timeout_start(void)
{
  alarm(JALV_EXIT_TIMEOUT);
}

void
zyn_quick_exit(Jalv* const jalv, const int status)
{
  zyn_exit_timeout_start();

  if (jalv->world || jalv->process.clap) {
    if (jalv->process.run_state == JALV_RUNNING) {
      jalv_deactivate(jalv); // Audio, plugin deactivate, worker
    }
    jalv_automation_close(jalv);
    if (jalv->backend) {
      jalv_backend_close(jalv->backend);
    }
#if USE_SUIL
    if (jalv->ui_instance) {
      suil_instance_free(jalv->ui_instance);
    }
#endif
    if (jalv->process.instance) {
      lilv_instance_free(jalv->process.instance); // The plugin's cleanup
    }
    jalv_close_clap(jalv); // clapjack: the CLAP plugin's
    if (jalv->temp_dir) {
      zix_remove(jalv->temp_dir);
    }
  }

  fflush(stdout);
  fflush(stderr);
  _exit(status);
}

//-----------------------------------------------------------------------------
// Locale
//-----------------------------------------------------------------------------

void
zyn_use_c_numeric_locale(void)
{
  static locale_t current = (locale_t)0;

  locale_t const base = duplocale(LC_GLOBAL_LOCALE);
  locale_t const loc  = base ? newlocale(LC_NUMERIC_MASK, "C", base) : (locale_t)0;
  if (!loc) {
    if (base) {
      freelocale(base);
    }
    fprintf(stderr, "warning: can't use the C locale for numbers\n");
    return;
  }

  uselocale(loc);
  if (current) {
    freelocale(current);
  }
  current = loc;
}
