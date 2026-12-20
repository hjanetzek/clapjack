// Copyright 2026 zynthian contributors
// SPDX-License-Identifier: ISC

#include "zynthian.h"

#include "any_value.h"
#include "automation.h"
#include "control.h"
#include "jalv.h"
#include "state.h"

#include <lilv/lilv.h>
#include <lv2/atom/forge.h>

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

// The line last printed: a control repeating its value isn't printed again
// (e.g. Surge XT's bypass)
static int   last_index = -1;

ZynCommandHandler zyn_fallback = NULL;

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

void
zyn_control_changed(const Jalv* const jalv, const Control* const control)
{
  const int index = control_index(jalv, control);
  if (index < 0) {
    return;
  }

  const bool is_monitor = !control->is_writable;
  if (is_monitor && !jalv->opts.print_controls) {
    return; // Output ports only with -p
  }

  if (control->type == PROPERTY && !is_string_type(jalv, control->value.type)) {
    // Where a ramp of an automated property starts from
    jalv_automation_plugin_value(
      jalv, (uint32_t)index, (float)any_value_number(&control->value, &jalv->forge));
  }

  // An automated control's value is no news: no echo
  if (jalv_automation_suppresses_echo(jalv, (uint32_t)index)) {
    return;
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
      print_line(jalv, "#CTR>", (int)i, control);
    } else if (control->is_readable && readable) {
      print_line(jalv, "#MON>", (int)i, control);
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

bool
zyn_process_command(Jalv* const jalv, const char* const line)
{
  if (!strncmp(line, "set ", 4)) {
    const char* p = line + 4;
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
      return false;
    }

    char*               end   = NULL;
    const unsigned long index = strtoul(sym, &end, 10);
    if (*end == '\0') {
      if (index >= jalv->controls.n_controls) {
        fprintf(stderr, "error: control index out of range\n");
        return false;
      }
      control = jalv->controls.controls[index];
    } else {
      control = get_named_control(&jalv->controls, sym);
    }

    if (!control && !strcmp(sym, "bypass")) {
      zyn_set_bypass(jalv, p + n);
      return false;
    }

    if (!control) {
      fprintf(stderr, "error: unknown control `%s'\n", sym);
      return false;
    }

    p += n;
    while (*p == ' ') {
      ++p;
    }
    set_control(jalv, control, p);
    return false;
  }

  if (jalv_automation_command(jalv, line)) {
    // Timed automation: at/ramp/release, automation stats
  } else if (!strncmp(line, "bypass ", 7)) {
    zyn_set_bypass(jalv, line + 7);
  } else if (!strcmp(line, "controls")) {
    zyn_print_controls(jalv, true, false);
  } else if (!strcmp(line, "monitors")) {
    zyn_print_controls(jalv, false, true);
  } else if (!strcmp(line, "presets")) {
    jalv_unload_presets(jalv);
    jalv_load_presets(jalv, print_preset, NULL);
    fflush(stdout);
  } else if (!strncmp(line, "preset ", 7)) {
    load_preset(jalv, line + 7);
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
            "  controls          Print settable control values\n"
            "  monitors          Print output control values\n"
            "  presets           Print available presets\n"
            "  preset URI        Set preset\n"
            "  quit              Quit this program\n"
            "  set INDEX VALUE   Set control value by control index\n"
            "  set SYMBOL VALUE  Set control value by symbol\n"
            "  SYMBOL=VALUE      Set control value by symbol\n");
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

bool
zyn_read_commands(Jalv* const jalv, const int fd)
{
  static char   buf[65536];
  static size_t len = 0U;

  const ssize_t r = read(fd, buf + len, sizeof(buf) - 1U - len);
  if (r == 0) {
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
