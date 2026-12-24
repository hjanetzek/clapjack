// Copyright 2007-2026 David Robillard <d@drobilla.net>
// SPDX-License-Identifier: ISC

#include "parse_command.h"

#include "../any_value.h"
#include "../automation.h"
#include "../backend.h"
#include "../control.h"
#include "../frontend.h"
#include "../jalv.h"
#include "../jalv_config.h"
#include "../options.h"
#include "../state.h"
#include "../string_utils.h"
#include "../types.h"
#include "../clap.h"
#include "../clap_plugin.h"
#include "../zynthian.h"
#include "x11_ui.h"

#include <lilv/lilv.h>
#include <lv2/atom/forge.h>
#include <lv2/ui/ui.h>
#include <zix/attributes.h>
#include <zix/sem.h>

#if USE_SUIL
#  include <suil/suil.h>
#endif

#ifdef _WIN32
#  include <synchapi.h>
#else
#  include <time.h>
#endif

#if USE_POLL
#  include <poll.h>
#  include <unistd.h>
#endif

#include <assert.h>
#include <ctype.h>
#include <inttypes.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>

#define CONSOLE_REFRESH_RATE 15

typedef struct {
  int status;     ///< Status code (non-zero on error)
  int n_controls; ///< Number of control values given
  int a;          ///< Argument index
} OptionsState;

/// zynthian: --x11-ui given and built
static bool console_x11_ui = false;

static int
print_usage(const char* name, bool error)
{
  FILE* const os = error ? stderr : stdout;
  fprintf(os, "Usage: %s [OPTION...] PLUGIN_STATE\n", name);
#ifdef JALV_CLAP
  fprintf(os,
          "       %s [OPTION...] PATH.clap[#ID]\n"
          "       %s --scan [PATH...]\n"
          "       %s --describe PATH.clap#ID\n"
          "Run an LV2 or a CLAP plugin as a Jack application (CLAPJACK.md).\n"
          "PLUGIN_STATE can be an LV2 plugin/preset URI, or a path.\n"
          "  --scan      List the CLAP plugins under the paths (or CLAP_PATH's), as JSON lines\n"
          "  --describe  Describe a CLAP plugin and its parameters, as JSON lines\n"
          "  --threads N Helper threads for a CLAP plugin's tasks (clap.thread-pool), default 0\n"
          "  --gui x11|gtk  The CLAP plugin's window (ui show): a plain X11 one, or GTK's\n"
          "  --notes-fd FD     The note ring (zynring.h, notes with ids): an inherited fd\n"
          "  --notes-shm NAME  The note ring: a POSIX shared memory object\n\n",
          name,
          name,
          name);
#else
  fprintf(os,
          "Run an LV2 plugin as a Jack application.\n"
          "PLUGIN_STATE can be a plugin/preset URI, or a path.\n\n");
#endif
  fprintf(os,

          "  -D          Preset loads set the controls they lack to the defaults\n"
          "              (not the notAutomatic ones: options the user sets)\n"
          "  --automation-fd FD     Timed automation area (tpi.h): an inherited fd\n"
          "  --automation-shm NAME  Timed automation area: a POSIX shared memory object\n"
          "  --automation-order     Register the order port automation_in (no data)\n"
          "  --jack-metadata        Set JACK port metadata (order, pretty name, CV type)\n"
          "  --x11-ui    The plugin's X11 UI in a window on \"ui show\" (ui show|hide|toggle)\n"
          "  -B DIRS     Load only these bundles (':'-separated), not LV2_PATH\n"
          "  -b BYTES    Buffer size for plugin <=> UI communication\n"
          "  -c SYM=VAL  Set control value (like \"vol=1.4\")\n"
          "  -d          Dump plugin <=> UI communication\n"
          "  -h          Display this help and exit\n"
          "  -i          Ignore keyboard input, run non-interactively\n"
          "  -l FRAMES   Length of an audio block\n"
          "  -n NAME     JACK client name\n"
          "  -p          Print control output changes to stdout\n"
          "  -s          Show plugin UI if possible\n"
          "  -t          Print debug trace messages\n"
          "  -U URI      Load the UI with the given URI\n"
          "  -V          Display version information and exit\n"
          "  -x          Exit if the requested JACK client name is taken\n");
  return error ? 1 : JALV_EARLY_EXIT_STATUS;
}

static int
print_version(void)
{
#ifdef JALV_CLAP
  printf("clapjack " CLAPJACK_VERSION " <https://github.com/hjanetzek/clapjack>, from jalv " JALV_VERSION "\n");
  printf("CLAP plugins through Oscairn's CLAP host <https://github.com/oscairn/oscairn>.\n"
         "License AGPL-3.0-or-later AND ISC: <https://spdx.org/licenses/AGPL-3.0-or-later>,\n"
         "<https://spdx.org/licenses/ISC>.\n");
#else
  printf("jalv " JALV_VERSION " <http://drobilla.net/software/jalv>\n");
#endif
  printf("Copyright 2011-2025 David Robillard <d@drobilla.net>\n"
         "License ISC: <https://spdx.org/licenses/ISC>.\n"
         "This is free software; you are free to change and redistribute it."
         "\nThere is NO WARRANTY, to the extent permitted by law.\n");
  return JALV_EARLY_EXIT_STATUS;
}

static void
print_control_value(const LV2_Atom_Forge* const forge,
                    const Control* const        control,
                    FILE* const                 stream)
{
  const char* const symbol = lilv_node_as_string(control->symbol);
  const void* const data   = (const char*)any_value_data(&control->value);
  fprintf(stream, "%s = ", symbol);
  if (control->value.type == forge->URI) {
    fprintf(stream, "<%s>", (const char*)data);
  } else if (control->value.type == forge->String ||
             control->value.type == forge->Path) {
    fprintf(stream, "\"%s\"", (const char*)data);
  } else if (control->value.type == forge->Bool) {
    int32_t value = 0;
    memcpy(&value, &control->value.value.number, sizeof(int32_t));
    fprintf(stream, "%s", value ? "true" : "false");
  } else if (control->value.type == forge->Double ||
             control->value.type == forge->Float) {
    fprintf(stream, "%f", any_value_number(&control->value, forge));
  } else if (control->value.type == forge->Int) {
    int32_t value = 0;
    memcpy(&value, &control->value.value.number, sizeof(int32_t));
    fprintf(stream, "%d", value);
  } else if (control->value.type == forge->Long) {
    int64_t value = 0;
    memcpy(&value, &control->value.value.number, sizeof(int64_t));
    fprintf(stream, "%" PRId64, value);
  } else {
    fprintf(stream, "?");
  }
  fprintf(stream, "\n");
}

void
jalv_frontend_control_changed(const Jalv* const    jalv,
                              const Control* const control)
{
  zyn_control_changed(jalv, control);
}

static int
check_argument(OptionsState* const state,
               const int           argc,
               char** const        argv,
               const char          opt)
{
  if (state->a + 1 == argc) {
    fprintf(stderr, "%s: option requires an argument -- '%c'\n", argv[0], opt);
    return 1;
  }
  return 0;
}

static char*
parse_argument(OptionsState* const state,
               const int           argc,
               char** const        argv,
               const char          opt)
{
  state->status = check_argument(state, argc, argv, opt);
  return state->status ? argv[state->a] // whatever, won't be used
                       : argv[++state->a];
}

static uint32_t
parse_int_argument(OptionsState* const state,
                   const int           argc,
                   char** const        argv,
                   const char          opt,
                   const uint32_t      lowest,
                   const uint32_t      highest)
{
  state->status            = check_argument(state, argc, argv, opt);
  const char* const string = parse_argument(state, argc, argv, opt);
  if (state->status) {
    return 0;
  }

  const long value = strtol(string, NULL, 10);
  if (value < lowest || value > highest) {
    state->status = 1;
    fprintf(stderr, "%s: option value out of range -- '%c'\n", argv[0], opt);
  }

  return (uint32_t)value;
}

static void
add_control_argument(OptionsState* const state,
                     JalvOptions* const  opts,
                     const char* const   cmd,
                     char* const         arg)
{
  char** new_controls =
    (char**)realloc(opts->controls, (state->n_controls + 2) * sizeof(char*));
  if (!new_controls) {
    fprintf(stderr, "%s: Out of memory\n", cmd);
    state->status = 12;
  } else {
    opts->controls                      = new_controls;
    opts->controls[state->n_controls++] = arg;
    opts->controls[state->n_controls]   = NULL;
  }
}

static int
parse_option(OptionsState* const state,
             JalvOptions* const  opts,
             const int           argc,
             char** const        argv)
{
  const char* const cmd = argv[0];
  const char* const opt = argv[state->a];

  if (opt[1] == 'h' || !strcmp(opt, "--help")) {
    state->status = print_usage(cmd, false);
  } else if (opt[1] == 'V' || !strcmp(opt, "--version")) {
    state->status = print_version();
  } else if (opt[1] == 's') {
    opts->show_ui = true;
  } else if (opt[1] == 'p') {
    opts->print_controls = true;
  } else if (opt[1] == 'U') {
    opts->ui_uri = jalv_strdup(parse_argument(state, argc, argv, 'U'));
  } else if (!strcmp(opt, "--automation-order")) {
    opts->automation_order = true;
  } else if (!strcmp(opt, "--jack-metadata")) {
    opts->jack_metadata = true;
  } else if (!strcmp(opt, "--x11-ui")) {
    opts->x11_ui = true;
    console_x11_ui = jalv_x11_ui_built();
#ifdef JALV_CLAP
  } else if (!strcmp(opt, "--gui")) {
    free(opts->clap_gui);
    opts->clap_gui = jalv_strdup(parse_argument(state, argc, argv, 'g'));
  } else if (!strcmp(opt, "--notes-fd")) {
    opts->notes_fd = (int)strtol(parse_argument(state, argc, argv, 'n'), NULL, 10);
  } else if (!strcmp(opt, "--notes-shm")) {
    free(opts->notes_shm);
    opts->notes_shm = jalv_strdup(parse_argument(state, argc, argv, 'n'));
  } else if (!strcmp(opt, "--threads")) {
    const long n  = strtol(parse_argument(state, argc, argv, 't'), NULL, 10);
    opts->threads = n < 0 ? 0 : n > 64 ? 64 : (int)n;
#endif
  } else if (!strcmp(opt, "--automation-fd")) {
    opts->automation_fd = (int)strtol(parse_argument(state, argc, argv, 'a'), NULL, 10);
  } else if (!strcmp(opt, "--automation-shm")) {
    free(opts->automation_shm);
    opts->automation_shm = jalv_strdup(parse_argument(state, argc, argv, 'a'));
  } else if (opt[1] == 'D') {
    opts->unset_default = true;
  } else if (opt[1] == 'B') {
    free(opts->bundles);
    opts->bundles = jalv_strdup(parse_argument(state, argc, argv, 'B'));
  } else if (opt[1] == 'b') {
    opts->ring_size =
      parse_int_argument(state, argc, argv, 'b', 2U, 2147483648U);
  } else if (opt[1] == 'l') {
    opts->block_length = parse_int_argument(state, argc, argv, 'l', 1U, 65536U);
  } else if (opt[1] == 'c') {
    add_control_argument(
      state, opts, cmd, parse_argument(state, argc, argv, 'c'));
  } else if (opt[1] == 'i') {
    opts->non_interactive = true;
  } else if (opt[1] == 'd') {
    opts->dump = true;
  } else if (opt[1] == 't') {
    opts->trace = true;
  } else if (opt[1] == 'n') {
    free(opts->name);
    opts->name = jalv_strdup(parse_argument(state, argc, argv, 'n'));
  } else if (opt[1] == 'x') {
    opts->name_exact = 1;
  } else {
    fprintf(stderr, "%s: unknown option -- '%c'\n", cmd, opt[1]);
    state->status = print_usage(argv[0], true);
  }

  return state->status;
}

int
jalv_frontend_init(Jalv* const jalv)
{
  const int    argc = jalv->args.argc;
  char** const argv = jalv->args.argv;

  OptionsState state = {0, 0, 1};

  for (; state.a < argc && argv[state.a][0] == '-'; ++state.a) {
    const int r = parse_option(&state, &jalv->opts, argc, argv);
    if (r) {
      return r;
    }
  }

  jalv->args.argc -= state.a;
  jalv->args.argv += state.a;
  return state.status;
}

const char*
jalv_frontend_ui_type(void)
{
  // zynthian: with --x11-ui, the plugin's X11 UI (in a window of ours, on ui show)
  return console_x11_ui ? LV2_UI__X11UI : NULL;
}

static void
print_controls(const Jalv* const jalv, const bool writable, const bool readable)
{
  for (size_t i = 0; i < jalv->controls.n_controls; ++i) {
    const Control* const control = jalv->controls.controls[i];
    if ((control->is_writable && writable) ||
        (control->is_readable && readable)) {
      print_control_value(&jalv->forge, control, stdout);
    }
  }

  fflush(stdout);
}

static int
print_preset(Jalv*           ZIX_UNUSED(jalv),
             const LilvNode* node,
             const LilvNode* title,
             void*           ZIX_UNUSED(data))
{
  printf("%s (%s)\n", lilv_node_as_string(node), lilv_node_as_string(title));
  return 0;
}

static int
set_control_from_string(Jalv* const                 jalv,
                        Control* const              control,
                        const char* const           string,
                        const LV2_Atom_Forge* const forge)
{
  const uint32_t type = control->value_type;

  char* endptr = NULL;

  if (type == forge->String || type == forge->Path) {
    if (string[0] != '"') {
      return 1;
    }

    // Scan until the closing '"'
    size_t            len   = 0U;
    const char* const start = &string[1];
    for (; start[len] != '"'; ++len) {
      if (start[len] == '\\') {
        if (start[++len] == '"') {
          ++len;
        } else {
          return COMMAND_ERROR;
        }
      }
    }

    // Copy just the string value to a terminated temporary and set that
    char* const value = (char*)calloc(len + 1U, 1U);
    assert(value);
    memcpy(value, start, len);
    jalv_set_control(jalv, control, len + 1U, type, value);
    free(value);
  }

  if (type == forge->Double || type == forge->Float) {
    const double value = strtod(string, &endptr);

    if (type == forge->Float) {
      const float fval = (float)value;
      return jalv_set_control(jalv, control, sizeof(fval), type, &fval);
    }

    return jalv_set_control(jalv, control, sizeof(value), type, &value);
  }

  if (type == forge->Long || type == forge->Int) {
    const long value = strtol(string, &endptr, 10);

    if (type == forge->Int) {
      const int ival = (int)value;
      return jalv_set_control(jalv, control, sizeof(ival), type, &ival);
    }

    return jalv_set_control(jalv, control, sizeof(value), type, &value);
  }

  if (type == forge->Bool) {
    bool value = false;
    if (!strncmp(string, "true", 4) && !isgraph(string[4])) {
      value = true;
    } else if (!strncmp(string, "false", 5) && !isgraph(string[5])) {
      return 1;
    }

    return jalv_set_control(jalv, control, sizeof(value), type, &value);
  }

  return 0.0;
}

static CommandStatus
syntax_error(const size_t caret, const char* const msg)
{
  for (size_t i = 0U; i < 2U + caret; ++i) {
    fprintf(stderr, "~");
  }
  fprintf(stderr, "^\nerror: %s\n", msg);
  return COMMAND_ERROR;
}

static CommandStatus
handle_command(Jalv* const            jalv,
               const CommandStatus    command,
               const CommandArguments args)
{
  switch (command) {
  case COMMAND_SUCCESS:
  case COMMAND_ERROR:
    break;

  case COMMAND_EXPECTED_ALPHA:
    return syntax_error(args.caret, "expected A-Z or a-z");
  case COMMAND_EXPECTED_DIGIT:
    return syntax_error(args.caret, "expected 0-9");
  case COMMAND_EXPECTED_SYMBOL_FIRST:
    return syntax_error(args.caret, "expected _, A-Z, or a-z");
  case COMMAND_EXPECTED_SYMBOL_REST:
    return syntax_error(args.caret, "expected _, 0-9, A-Z, or a-z");
  case COMMAND_EXPECTED_CONTROL:
    return syntax_error(args.caret, "expected port index or symbol");
  case COMMAND_EXPECTED_VALUE:
    return syntax_error(args.caret, "expected control value");
  case COMMAND_EXPECTED_END:
    return syntax_error(args.caret, "expected end");

  case COMMAND_HELP:
    fprintf(stderr,
            "Commands:\n"
            "  help              Display this help message\n"
            "  controls          Print settable control values\n"
            "  monitors          Print output control values\n"
            "  presets           Print available presets\n"
            "  preset URI        Set preset\n"
            "  quit              Quit this program\n"
            "  set INDEX VALUE   Set control value by port index\n"
            "  set SYMBOL VALUE  Set control value by symbol\n");
    return COMMAND_SUCCESS;

  case COMMAND_PRESETS:
    jalv_unload_presets(jalv);
    jalv_load_presets(jalv, print_preset, NULL);
    return COMMAND_SUCCESS;

  case COMMAND_PRESET_URI: {
    LilvNode* preset = lilv_new_uri(jalv->world, args.name);
    if (preset) {
      lilv_world_load_resource(jalv->world, preset);
      if (jalv_apply_preset(jalv, preset)) {
        fprintf(stderr, "error: unknown preset <%s>\n", args.name);
      }
      lilv_node_free(preset);
      print_controls(jalv, true, false);
    }
    return COMMAND_SUCCESS;
  }

  case COMMAND_CONTROLS:
    print_controls(jalv, true, false);
    return COMMAND_SUCCESS;

  case COMMAND_MONITORS:
    print_controls(jalv, false, true);
    return COMMAND_SUCCESS;

  case COMMAND_QUIT:
    return COMMAND_QUIT;

  case COMMAND_SET_INDEX_VALUE: {
    Control* const control = get_port_control(&jalv->controls, args.index);
    if (!control) {
      fprintf(stderr, "error: no control port with index %u\n", args.index);
      return COMMAND_ERROR;
    }
    set_control_from_string(jalv, control, args.value, &jalv->forge);
    return COMMAND_SUCCESS;
  }

  case COMMAND_SET_SYMBOL_VALUE: {
    char* const symbol = calloc(args.name_length + 1U, 1);
    memcpy(symbol, args.name, args.name_length);
    Control* const control = get_named_control(&jalv->controls, symbol);
    if (!control) {
      fprintf(stderr, "error: no control with symbol \"%s\"\n", symbol);
      free(symbol);
      return COMMAND_ERROR;
    }
    set_control_from_string(jalv, control, args.value, &jalv->forge);
    free(symbol);
    return COMMAND_SUCCESS;
  }
  }

  return COMMAND_ERROR;
}

static CommandStatus
process_command(Jalv* const jalv, const char* const command)
{
  CommandArguments    args = {0};
  const CommandStatus st   = parse_command(command, &args);
  if (st == COMMAND_ERROR) {
    fprintf(stderr, "error: invalid command\n");
    return st;
  }

  return handle_command(jalv, st, args);
}

static bool
run_custom_ui(Jalv* jalv)
{
#if USE_SUIL
  const LV2UI_Idle_Interface* idle_iface = NULL;
  const LV2UI_Show_Interface* show_iface = NULL;
  if (jalv->ui && jalv->opts.show_ui && !jalv->opts.x11_ui) { // zynthian: --x11-ui shows it on "ui show"
    jalv_instantiate_ui(jalv, jalv_frontend_ui_type(), NULL);
    idle_iface = (const LV2UI_Idle_Interface*)suil_instance_extension_data(
      jalv->ui_instance, LV2_UI__idleInterface);
    show_iface = (const LV2UI_Show_Interface*)suil_instance_extension_data(
      jalv->ui_instance, LV2_UI__showInterface);
  }

  if (show_iface && idle_iface) {
    show_iface->show(suil_instance_get_handle(jalv->ui_instance));

    // zynthian: commands while the UI runs too (one prompt line)
    const bool commands = !jalv->opts.non_interactive;
    if (commands) {
      fprintf(stdout, "> \n");
      fflush(stdout);
    }

    // Drive idle interface until interrupted
    while (zix_sem_try_wait(&jalv->done)) {
      jalv_update(jalv);
      if (idle_iface->idle(suil_instance_get_handle(jalv->ui_instance))) {
        break;
      }

#  ifdef _WIN32
      Sleep(33);
#  elif USE_POLL
      struct pollfd fds[1] = {{STDIN_FILENO, POLLIN, 0}};
      const int     rc     = poll(fds, commands ? 1 : 0, 33);
      if (rc == 1 && zyn_read_commands(jalv, STDIN_FILENO)) {
        break; // quit, or the end of stdin
      }
#  else
      const struct timespec delay = {0, 33333000};
      nanosleep(&delay, NULL);
#  endif
    }

    show_iface->hide(suil_instance_get_handle(jalv->ui_instance));
    return true;
  }
#else
  (void)jalv;
#endif

  return false;
}

float
jalv_frontend_refresh_rate(const Jalv* ZIX_UNUSED(jalv))
{
  return (float)CONSOLE_REFRESH_RATE;
}

float
jalv_frontend_scale_factor(const Jalv* ZIX_UNUSED(jalv))
{
  return 1.0f;
}

LilvNode*
jalv_frontend_select_plugin(LilvWorld* const world)
{
  (void)world;
  return NULL;
}

/// Upstream's commands (quit, help...) for lines zynthian's protocol doesn't know; with --x11-ui, ui show|hide|toggle
static bool
console_command(Jalv* const jalv, const char* const line)
{
  if (jalv->opts.x11_ui && !strncmp(line, "ui ", 3)) {
    const char* const what = line + 3;
    if (!strcmp(what, "show") || !strcmp(what, "hide") || !strcmp(what, "toggle")) {
      jalv_x11_ui_show(jalv, !strcmp(what, "show") ? 1 : !strcmp(what, "hide") ? 0 : -1);
      return false;
    }
  }
  return process_command(jalv, line) == COMMAND_QUIT;
}

int
jalv_frontend_run(Jalv* jalv)
{
  if (jalv_open(jalv, jalv->args.argv[0])) {
    return 1;
  }

  fprintf(stderr, "\n");

  // Timed automation from an area the host made (--automation-fd / --automation-shm):
  // prints "#AUT> ready ..." before the prompt
  jalv_automation_open(jalv);

  // clapjack: the note ring (--notes-fd / --notes-shm): "#NOTE> ring attached N" before the prompt
  jalv_clap_open_notes(jalv);

  // The order port of the automation (--automation-order): "#AUT> order PORT"
  if (jalv->opts.automation_order) {
    const char* const order_port = jalv_backend_register_order_port(jalv->backend);
    if (order_port) {
      fprintf(stdout, "#AUT> order %s\n", order_port);
    } else {
      fprintf(stdout, "#AUT> error no order port\n");
    }
    fflush(stdout);
  }

  jalv_activate(jalv);

  zyn_fallback = console_command;
  if (!run_custom_ui(jalv) && !jalv->opts.non_interactive) {
    // zynthian: the initial values, one prompt line, then whole lines from
    // stdin (all that is there per wakeup)
    zyn_print_prompt(jalv);

    bool quit = jalv_update(jalv) < 0;
    while (!quit && zix_sem_try_wait(&jalv->done)) {
      struct pollfd fds[1] = {{STDIN_FILENO, POLLIN, 0}};
      // clapjack: with the plugin's window open, its events (and the plugin's timers and descriptors, in
      // jalv_update) at about 60 Hz; zynthian: with an LV2 plugin's X11 UI shown, its events and idle call at about
      // 30 Hz; each ending early for a command
      const bool window = jalv_clap_window_shown(jalv) &&
                          clapjack_run_window_events(STDIN_FILENO, 1000 / 60);
      const int rc = window               ? poll(fds, 1, 0)
                     : jalv_x11_ui_shown() ? (jalv_x11_ui_run(jalv, STDIN_FILENO, 33) ? 1 : 0)
                                           : poll(fds, 1, 1000 / CONSOLE_REFRESH_RATE);
      if (rc < 0) {
        quit = true;
      } else if (rc == 1) {
        quit = zyn_read_commands(jalv, STDIN_FILENO);
      }

      if (!quit) {
        quit = jalv_update(jalv) < 0;
      }
    }
  } else {
    zix_sem_wait(&jalv->done);
  }

  return 0;
}

int
jalv_frontend_close(Jalv* jalv)
{
  // Called from jalv_update() when done, and by main(): main() then ends
  // with zyn_quick_exit(), which frees what has effects outside the process
  if (jalv->process.run_state == JALV_RUNNING) {
    jalv_deactivate(jalv);
  }
  return 0;
}
