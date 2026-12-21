// Copyright 2007-2026 David Robillard <d@drobilla.net>
// SPDX-License-Identifier: ISC

#include "jalv_gtk.h"

#include "actions.h"
#include "controls.h"
#include "header.h"
#include "log_viewer.h"
#include "menu.h"

#include "../any_value.h"
#include "../automation.h"
#include "../backend.h"
#include "../control.h"
#include "../frontend.h"
#include "../jalv.h"
#include "../log.h"
#include "../options.h"
#include "../query.h"
#include "../types.h"
#include "../zynthian.h"

#include <lilv/lilv.h>
#include <lv2/core/lv2.h>
#include <lv2/ui/ui.h>
#include <lv2/urid/urid.h>
#include <suil/suil.h>
#include <zix/allocator.h>
#include <zix/attributes.h>
#include <zix/path.h>

#include <gdk/gdk.h>
#include <gio/gio.h>
#include <glib-object.h>
#include <glib.h>
#include <gobject/gclosure.h>
#include <gtk/gtk.h>

#include <float.h>
#include <math.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#  include <io.h>
#  define access(path, mode) _access(path, mode)
#  define W_OK 2
#else
#  include <unistd.h>
#endif

static void
setup_options(GApplication* const app, JalvOptions* const opts)
{
  g_set_application_name("Jalv");

  const GOptionEntry entries[] = {
    {"bundles",
     'B',
     0,
     G_OPTION_ARG_STRING,
     &opts->bundles,
     "Load only these bundles (':'-separated), not LV2_PATH",
     "DIRS"},
    {"set-unset-parameters-to-defaults",
     'D',
     0,
     G_OPTION_ARG_NONE,
     &opts->unset_default,
     "Preset loads set the controls they lack to their defaults",
     NULL},
    {"hide-ui",
     'H',
     0,
     G_OPTION_ARG_NONE,
     &opts->hide_ui,
     "Start with the window hidden; closing it hides it (commands: ui "
     "show/hide/toggle)",
     NULL},
    {"automation-fd",
     0,
     0,
     G_OPTION_ARG_INT,
     &opts->automation_fd,
     "Timed automation area (tpi.h): an inherited file descriptor",
     "FD"},
    {"automation-shm",
     0,
     0,
     G_OPTION_ARG_STRING,
     &opts->automation_shm,
     "Timed automation area: a POSIX shared memory object",
     "NAME"},
    {"automation-order",
     0,
     0,
     G_OPTION_ARG_NONE,
     &opts->automation_order,
     "Register the order port automation_in (no data)",
     NULL},
    {"jack-metadata",
     0,
     0,
     G_OPTION_ARG_NONE,
     &opts->jack_metadata,
     "Set JACK port metadata (order, pretty name, CV signal type)",
     NULL},
    {"buffer-size",
     'b',
     0,
     G_OPTION_ARG_INT,
     &opts->ring_size,
     "Buffer size for plugin <=> UI communication",
     "SIZE"},
    {"control",
     'c',
     0,
     G_OPTION_ARG_STRING_ARRAY,
     &opts->controls,
     "Set control value (e.g. \"vol=1.4\")",
     "SETTING"},
    {"dump",
     'd',
     0,
     G_OPTION_ARG_NONE,
     &opts->dump,
     "Dump plugin <=> UI communication",
     NULL},
    {"generic-ui",
     'g',
     0,
     G_OPTION_ARG_NONE,
     &opts->generic_ui,
     "Show generic UI instead of custom plugin GUI",
     NULL},
    {"block-length",
     'l',
     0,
     G_OPTION_ARG_INT,
     &opts->block_length,
     "Length of an audio block.",
     "FRAMES"},
    {"minimal-ui",
     'm',
     0,
     G_OPTION_ARG_NONE,
     &opts->minimal_ui,
     "Don't show application menu bar or header bar",
     NULL},
    {"jack-name",
     'n',
     0,
     G_OPTION_ARG_STRING,
     &opts->name,
     "JACK client name",
     "NAME"},
    {"print-controls",
     'p',
     0,
     G_OPTION_ARG_NONE,
     &opts->print_controls,
     "Print control output changes to stdout",
     NULL},
    {"update-frequency",
     'r',
     0,
     G_OPTION_ARG_DOUBLE,
     &opts->update_rate,
     "UI update frequency",
     "HZ"},
    {"scale-factor",
     'S',
     0,
     G_OPTION_ARG_DOUBLE,
     &opts->scale_factor,
     "UI scale factor",
     "FACTOR"},
    {"show-hidden",
     's',
     0,
     G_OPTION_ARG_NONE,
     &opts->show_hidden,
     "Show generic controls for ports marked notOnGUI",
     NULL},
    {"trace",
     't',
     0,
     G_OPTION_ARG_NONE,
     &opts->trace,
     "Print debug trace messages",
     NULL},
    {"ui-uri",
     'U',
     0,
     G_OPTION_ARG_STRING,
     &opts->ui_uri,
     "Load the UI with the given URI",
     "URI"},
    {"exact-jack-name",
     'x',
     0,
     G_OPTION_ARG_NONE,
     &opts->name_exact,
     "Exit if the requested JACK client name is taken",
     NULL},
    {G_OPTION_REMAINING,
     '\0',
     0,
     G_OPTION_ARG_STRING_ARRAY,
     NULL,
     "Exit if the requested JACK client name is taken",
     NULL},
    {0, 0, 0, G_OPTION_ARG_NONE, 0, 0, 0}};

  g_application_add_main_option_entries(app, entries);
  g_application_set_option_context_parameter_string(app, "PLUGIN_STATE");
  g_application_set_option_context_summary(app, "Run an LV2 plugin");
}

JALV_LOG_FUNC(3, 0) static int
log_sink(void* const        handle,
         const JalvLogLevel level,
         const char* const  fmt,
         va_list            args)
{
  GtkListStore* const store   = (GtkListStore*)handle;
  char* const         message = g_strdup_vprintf(fmt, args);
  log_viewer_append(store, level, message);

  // zynthian reads the log too (the JACK name, errors)
  fprintf(stderr,
          "%s%s\n",
          level == JALV_LOG_ERR       ? "error: "
          : level == JALV_LOG_WARNING ? "warning: "
          : level == JALV_LOG_DEBUG   ? "trace: "
                                      : "",
          message);
  g_free(message);
  return 0;
}

int
jalv_frontend_init(Jalv* const jalv)
{
  App* const app = (App*)calloc(1, sizeof(App));

  app->application =
    gtk_application_new("net.drobilla.jalv", G_APPLICATION_NON_UNIQUE);

  app->log_viewer.store = gtk_list_store_new(5,
                                             G_TYPE_STRING,
                                             G_TYPE_STRING,
                                             G_TYPE_STRING,
                                             G_TYPE_STRING,
                                             G_TYPE_STRING);

  jalv->log.sink        = log_sink;
  jalv->log.sink_handle = app->log_viewer.store;
  jalv->app             = app;
  return 0;
}

const char*
jalv_frontend_ui_type(void)
{
#if GTK_MAJOR_VERSION == 3
  return "http://lv2plug.in/ns/extensions/ui#Gtk3UI";
#else
  return NULL;
#endif
}

void
update_window(Jalv* jalv)
{
  App* const  app    = (App*)jalv->app;
  const char* plugin = lilv_node_as_string(jalv->plugin_name);

  // Update window and header bar title (a state without a label, as "load
  // state" loads: the plugin's name only)
  const char* const preset_label =
    jalv->preset ? lilv_state_get_label(jalv->preset) : NULL;
  if (preset_label) {
    char* const title = g_strdup_printf("%s - %s", plugin, preset_label);
    gtk_window_set_title(app->window, title);
    g_free(title);
    if (app->header_bar) {
      gtk_header_bar_set_subtitle(app->header_bar, preset_label);
    }
  } else {
    gtk_window_set_title(app->window, plugin);
    if (app->header_bar) {
      gtk_header_bar_set_subtitle(app->header_bar, "");
    }
  }

  const bool is_file_preset =
    jalv->preset &&
    !strncmp(lilv_node_as_string(lilv_state_get_uri(jalv->preset)), "file:", 5);

  // Enable save-preset action if applicable
  GAction* const save_preset_action =
    g_action_map_lookup_action(G_ACTION_MAP(app->window), "save-preset");
  if (save_preset_action) {
    g_simple_action_set_enabled(G_SIMPLE_ACTION(save_preset_action),
                                is_file_preset);
  }

  // Enable delete-preset action if applicable
  GAction* const delete_preset_action =
    g_action_map_lookup_action(G_ACTION_MAP(app->window), "delete-preset");
  if (delete_preset_action) {
    bool writable = false;
    if (jalv->preset) {
      const char* const bundle   = lilv_state_get_bundle_path(jalv->preset);
      char* const       manifest = zix_path_join(NULL, bundle, "manifest.ttl");
      writable                   = !access(manifest, W_OK);
      zix_free(NULL, manifest);
    }

    g_simple_action_set_enabled(G_SIMPLE_ACTION(delete_preset_action),
                                writable);
  }
}

static void
set_combo_box_value(GtkComboBox* const combo_box, const double fvalue)
{
  GtkTreeModel* model = gtk_combo_box_get_model(combo_box);
  GValue        value = G_VALUE_INIT;
  GtkTreeIter   i;
  bool          valid = gtk_tree_model_get_iter_first(model, &i);
  while (valid) {
    gtk_tree_model_get_value(model, &i, 0, &value);
    const double v = g_value_get_float(&value);
    g_value_unset(&value);
    if (fabs(v - fvalue) < FLT_EPSILON) {
      gtk_combo_box_set_active_iter(combo_box, &i);
      return;
    }
    valid = gtk_tree_model_iter_next(model, &i);
  }
}

void
jalv_frontend_control_changed(const Jalv* const    jalv,
                              const Control* const control)
{
  zyn_control_changed(jalv, control);

  Controller* const controller = (Controller*)control->widget;
  if (!controller || !controller->control) {
    return;
  }

  GtkWidget* const widget = controller->control;
  if (control->value.type == jalv->urids.atom_String && GTK_IS_ENTRY(widget)) {
    gtk_entry_set_text(GTK_ENTRY(widget),
                       (const char*)any_value_data(&control->value));
    return;
  }

  if (control->value.type == jalv->urids.atom_Path &&
      GTK_IS_FILE_CHOOSER(widget)) {
    gtk_file_chooser_set_filename(GTK_FILE_CHOOSER(widget),
                                  (const char*)any_value_data(&control->value));
    return;
  }

  const double fvalue = any_value_number(&control->value, &jalv->forge);
  if (GTK_IS_COMBO_BOX(widget)) {
    set_combo_box_value(GTK_COMBO_BOX(widget), fvalue);
  } else if (GTK_IS_TOGGLE_BUTTON(widget)) {
    gtk_toggle_button_set_active(GTK_TOGGLE_BUTTON(widget), fvalue > 0.0f);
  } else if (GTK_IS_SWITCH(widget)) {
    gtk_switch_set_active(GTK_SWITCH(widget), fvalue > 0.f);
  } else if (GTK_IS_RANGE(widget)) {
    gtk_range_set_value(GTK_RANGE(widget), fvalue);
    gtk_spin_button_set_value(GTK_SPIN_BUTTON(controller->spin), fvalue);
  } else if (GTK_IS_SPIN_BUTTON(widget)) {
    gtk_spin_button_set_value(GTK_SPIN_BUTTON(widget), fvalue);
  } else {
    jalv_log(&jalv->log, JALV_LOG_WARNING, "Unknown widget type for value");
  }
}

static LV2UI_Request_Value_Status
on_request_value(LV2UI_Feature_Handle      handle,
                 const LV2_URID            key,
                 const LV2_URID            ZIX_UNUSED(type),
                 const LV2_Feature* const* ZIX_UNUSED(features))
{
  Jalv* const    jalv    = (Jalv*)handle;
  App* const     app     = (App*)jalv->app;
  Control* const control = get_property_control(&jalv->controls, key);

  if (!control) {
    return LV2UI_REQUEST_VALUE_ERR_UNKNOWN;
  }

  if (control->value_type != jalv->forge.Path) {
    return LV2UI_REQUEST_VALUE_ERR_UNSUPPORTED;
  }

  if (jalv->updating) {
    return LV2UI_REQUEST_VALUE_BUSY;
  }

  GtkWidget* dialog = gtk_file_chooser_dialog_new("Choose file",
                                                  app->window,
                                                  GTK_FILE_CHOOSER_ACTION_OPEN,
                                                  "_Cancel",
                                                  GTK_RESPONSE_CANCEL,
                                                  "_OK",
                                                  GTK_RESPONSE_OK,
                                                  NULL);

  if (gtk_dialog_run(GTK_DIALOG(dialog)) == GTK_RESPONSE_OK) {
    char* path = gtk_file_chooser_get_filename(GTK_FILE_CHOOSER(dialog));
    jalv_set_control(jalv, control, strlen(path) + 1, jalv->forge.Path, path);
    g_free(path);
  }

  gtk_widget_destroy(dialog);

  return LV2UI_REQUEST_VALUE_SUCCESS;
}

float
jalv_frontend_refresh_rate(const Jalv* ZIX_UNUSED(jalv))
{
  GdkDisplay* const display = gdk_display_get_default();
  GdkMonitor* const monitor = gdk_display_get_primary_monitor(display);

  const float rate = (float)gdk_monitor_get_refresh_rate(monitor);

  return rate < 30.0f ? 30.0f : rate;
}

float
jalv_frontend_scale_factor(const Jalv* ZIX_UNUSED(jalv))
{
  GdkDisplay* const display = gdk_display_get_default();
  GdkMonitor* const monitor = gdk_display_get_primary_monitor(display);

  return (float)gdk_monitor_get_scale_factor(monitor);
}

//-----------------------------------------------------------------------------
// zynthian: the window on demand (-H) and commands on stdin
//-----------------------------------------------------------------------------

static void
report_ui_visible(const bool visible)
{
  fprintf(stdout, "#GUI> %s\n", visible ? "shown" : "hidden");
  fflush(stdout);
}

/// Instantiate the plugin UI (or build the generic controls once) in the window
static void
build_ui(Jalv* const jalv)
{
  App* const       app    = (App*)jalv->app;
  GtkWidget* const window = GTK_WIDGET(app->window);
  GtkWidget* const ui_box = app->ui_box;
  GtkWidget* const vbox   = gtk_widget_get_parent(ui_box);

  // Attempt to instantiate custom UI if necessary
  if (jalv->ui && !jalv->opts.generic_ui) {
    jalv_instantiate_ui(jalv, jalv_frontend_ui_type(), ui_box);
  }

  if (jalv->ui_instance) {
    GtkWidget* widget = (GtkWidget*)suil_instance_get_widget(jalv->ui_instance);

    gtk_container_add(GTK_CONTAINER(ui_box), widget);
    gtk_window_set_resizable(GTK_WINDOW(window),
                             jalv_ui_is_resizable(jalv->world, jalv->ui));
    gtk_widget_show_all(vbox);
    gtk_widget_grab_focus(widget);
  } else if (!app->controls_built) {
    app->controls_built   = true;
    GtkWidget* controls   = build_control_widget(jalv, window);
    GtkWidget* scroll_win = gtk_scrolled_window_new(NULL, NULL);
    gtk_container_add(GTK_CONTAINER(scroll_win), controls);
    gtk_scrolled_window_set_policy(GTK_SCROLLED_WINDOW(scroll_win),
                                   GTK_POLICY_AUTOMATIC,
                                   GTK_POLICY_AUTOMATIC);
    gtk_container_add(GTK_CONTAINER(ui_box), scroll_win);
    gtk_widget_set_margin_top(controls, 8);
    gtk_widget_set_margin_bottom(controls, 8);
    gtk_widget_show_all(vbox);

    GtkRequisition controls_size = {0, 0};
    GtkRequisition box_size      = {0, 0};
    gtk_widget_get_preferred_size(GTK_WIDGET(controls), NULL, &controls_size);
    gtk_widget_get_preferred_size(GTK_WIDGET(vbox), NULL, &box_size);

    const int controls_width =
      MAX(MAX(box_size.width, controls_size.width) + 24, 640);
    const int controls_height = box_size.height + controls_size.height;

    GdkDisplay* const gdisplay = gdk_display_get_default();
    GdkMonitor* const monitor  = gdk_display_get_monitor(gdisplay, 0);

    GdkRectangle     monitor_geometry = {0, 0, 0, 0};
    static const int pad              = 24;
    gdk_monitor_get_workarea(monitor, &monitor_geometry);
    gtk_window_set_default_size(
      GTK_WINDOW(window),
      MIN(monitor_geometry.width - pad, controls_width),
      MIN(monitor_geometry.height - pad, controls_height));
  }
}

/// Send the input control values to a newly instantiated plugin UI
static void
send_values_to_ui(Jalv* const jalv)
{
  if (!jalv->ui_instance) {
    return;
  }
  for (uint32_t i = 0U; i < jalv->num_ports; ++i) {
    const JalvProcessPort* const port = &jalv->process.ports[i];
    if (port->type == TYPE_CONTROL) {
      const float value = jalv->process.controls_buf[i];
      suil_instance_port_event(jalv->ui_instance, i, sizeof(float), 0, &value);
    }
  }
}

/// Free the plugin UI (with -H, when the window is hidden): a hidden UI keeps
/// its timers and repaints going (JUCE UIs: a fifth of a core each on an
/// aarch64 board). The plugin keeps running; the UI is instantiated again with
/// the current values when the window is shown
static void
free_plugin_ui(Jalv* const jalv)
{
  if (jalv->ui_instance) {
    __atomic_store_n(&jalv->process.ui_wants_midi, false, __ATOMIC_RELAXED);
    suil_instance_free(jalv->ui_instance); // Destroys the UI's widget too
    jalv->ui_instance = NULL;
    suil_host_free(jalv->ui_host);
    jalv->ui_host = NULL;
  }
}

static void
hide_window(Jalv* const jalv)
{
  App* const app = (App*)jalv->app;
  gtk_widget_hide(GTK_WIDGET(app->window));
  __atomic_store_n(&jalv->process.ui_shows_controls, false, __ATOMIC_RELAXED);
  if (jalv->opts.hide_ui) {
    free_plugin_ui(jalv);
  }
  report_ui_visible(false);
}

static void
show_window(Jalv* const jalv)
{
  App* const app = (App*)jalv->app;
  if (!jalv->ui_instance) {
    build_ui(jalv);
    send_values_to_ui(jalv);
    zyn_muted = true; // The values are no news for zynthian
    jalv_refresh_ui(jalv); // Generic controls, and a patch:Get for properties
    zyn_muted = false;
  }
  __atomic_store_n(&jalv->process.ui_shows_controls, true, __ATOMIC_RELAXED);
  gtk_window_present(app->window);
  report_ui_visible(true);
}

/// Show (1), hide (0) or toggle (-1) the window
static void
show_ui(Jalv* const jalv, const int show)
{
  App* const app     = (App*)jalv->app;
  const bool visible = gtk_widget_get_visible(GTK_WIDGET(app->window));
  const bool want    = show < 0 ? !visible : show != 0;
  if (want) {
    show_window(jalv);
  } else {
    hide_window(jalv);
  }
}

// With -H, closing the window only hides it (the plugin keeps running)
static gboolean
on_window_delete(GtkWidget* const widget, GdkEvent* const event, gpointer data)
{
  (void)widget;
  (void)event;

  Jalv* const jalv = (Jalv*)data;
  if (!jalv->opts.hide_ui) {
    return FALSE;
  }
  hide_window(jalv);
  return TRUE;
}

/// The GTK frontend's commands: ui show|hide|toggle, and quit
static bool
gtk_command(Jalv* const jalv, const char* const line)
{
  if (!strcmp(line, "ui show")) {
    show_ui(jalv, 1);
  } else if (!strcmp(line, "ui hide")) {
    show_ui(jalv, 0);
  } else if (!strcmp(line, "ui toggle")) {
    show_ui(jalv, -1);
  } else {
    fprintf(stderr, "error: invalid command\n");
  }
  return false;
}

/// zynthian's commands on stdin, in the GTK main loop
static gboolean
on_stdin(GIOChannel* const source, const GIOCondition condition, gpointer data)
{
  (void)source;

  Jalv* const jalv = (Jalv*)data;
  App* const  app  = (App*)jalv->app;
  if (condition & G_IO_IN) {
    const LilvState* const preset = jalv->preset;
    if (zyn_read_commands(jalv, STDIN_FILENO) && !zyn_stdin_ended) {
      g_application_quit(G_APPLICATION(app->application)); // quit
    }

    // A preset or state was loaded or saved: the window title shows it
    if (jalv->preset != preset) {
      update_window(jalv);
    }
  } else if (condition & (G_IO_HUP | G_IO_ERR)) {
    zyn_stdin_ended = true;
  }

  if (zyn_stdin_ended) {
    app->stdin_watch = 0U;
    return G_SOURCE_REMOVE; // The plugin keeps running
  }
  return G_SOURCE_CONTINUE;
}

static void
on_application_startup(GtkApplication* const application, void* const data)
{
  (void)application;

  Jalv* const jalv = (Jalv*)data;
  App* const  app  = (App*)jalv->app;

  gtk_window_set_default_icon_name("jalv");

  // GTK set the process locale from the environment: the rest of it for this
  // thread too, numbers in C (zynthian's protocol)
  zyn_use_c_numeric_locale();

  if (!jalv_open(jalv, app->load_arg)) {
    const float update_interval_ms = 1000.0f / jalv->settings.ui_update_hz;

    app->opened   = true;
    app->timer_id = g_timeout_add(
      (unsigned)update_interval_ms, (GSourceFunc)jalv_update, jalv);
  }
}

static void
on_application_shutdown(GtkApplication* const application, void* const data)
{
  (void)application;

  Jalv* const jalv = (Jalv*)data;
  App* const  app  = (App*)jalv->app;

  if (app->timer_id) {
    g_source_remove(app->timer_id);
    app->timer_id = 0U;
  }

  for (unsigned i = 0U; i < jalv->controls.n_controls; ++i) {
    free(jalv->controls.controls[i]->widget); // free Controller
  }

  if (app->stdin_watch) {
    g_source_remove(app->stdin_watch);
    app->stdin_watch = 0U;
  }

  // zynthian: main() ends with zyn_quick_exit() (audio, plugin, worker); the
  // plugin UI goes with its window
  if (app->opened) {
#if USE_SUIL
    if (jalv->ui_instance) {
      suil_instance_free(jalv->ui_instance);
      jalv->ui_instance = NULL;
    }
#endif
    if (jalv->process.run_state == JALV_RUNNING) {
      jalv_deactivate(jalv);
    }
  }

  if (app->remaining) {
    g_variant_unref(app->remaining);
  }
}

static void
on_application_activate(GtkApplication* const application, void* const data)
{
  Jalv* const jalv = (Jalv*)data;
  App* const  app  = (App*)jalv->app;

  if (!jalv->plugin || !app->opened) {
    // If we made it this far, app should be started and a plugin selected
    g_application_quit(G_APPLICATION(application));
    return;
  }

  GtkWidget* window = gtk_application_window_new(application);
  GtkWidget* vbox   = gtk_box_new(GTK_ORIENTATION_VERTICAL, 0);

  app->window = GTK_WINDOW(window);
  update_window(jalv);
  gtk_window_set_role(GTK_WINDOW(window), "plugin_ui");
  gtk_container_add(GTK_CONTAINER(window), vbox);

  // Actions

  const GActionEntry app_actions[] = {
    {"show-log", action_show_log, NULL, NULL, NULL, {0}},
    {"about", action_about, NULL, NULL, NULL, {0}},
    {"quit", action_quit, NULL, NULL, NULL, {0}},
  };

  g_action_map_add_action_entries(
    G_ACTION_MAP(application), app_actions, G_N_ELEMENTS(app_actions), jalv);

  const GActionEntry win_actions[] = {
    {"delete-preset", action_delete_preset, NULL, NULL, NULL, {0}},
    {"load-preset", action_load_preset, "s", NULL, NULL, {0}},
    {"save-preset", action_save_preset, NULL, NULL, NULL, {0}},
    {"save-preset-as", action_save_preset_as, NULL, NULL, NULL, {0}},
  };

  g_action_map_add_action_entries(
    G_ACTION_MAP(window), win_actions, G_N_ELEMENTS(win_actions), jalv);

  g_simple_action_set_enabled(G_SIMPLE_ACTION(g_action_map_lookup_action(
                                G_ACTION_MAP(app->window), "save-preset")),
                              false);
  g_simple_action_set_enabled(G_SIMPLE_ACTION(g_action_map_lookup_action(
                                G_ACTION_MAP(app->window), "delete-preset")),
                              false);

  // Menu bar and/or header bar

  if (!jalv->opts.minimal_ui) {
    GMenu* menu_bar = build_menu_bar(jalv);
    gtk_application_set_menubar(application, G_MENU_MODEL(menu_bar));
    gtk_application_window_set_show_menubar(GTK_APPLICATION_WINDOW(window),
                                            false);

    app->header_bar = build_header_bar(jalv);
    gtk_window_set_titlebar(app->window, GTK_WIDGET(app->header_bar));
    gtk_widget_show_all(GTK_WIDGET(app->header_bar));
  }

  // Accelerators

  gtk_window_add_accel_group(GTK_WINDOW(window), gtk_accel_group_new());

  static const char* action_accels[][2] = {
    {"app.quit", "<Ctrl>Q"},
    {"app.show-log", "<Ctrl>L"},
    {"win.delete-preset", "<Ctrl>Delete"},
    {"win.load-preset", "<Ctrl>L"},
    {"win.save-preset", "<Ctrl>S"},
    {"win.save-preset-as", "<Ctrl><Shift>S"},
    {NULL, NULL}};
  for (unsigned i = 0U; action_accels[i][0]; ++i) {
    const char* accels[] = {action_accels[i][1], NULL};
    gtk_application_set_accels_for_action(
      app->application, action_accels[i][0], accels);
  }

  // Create and show a box to contain the plugin UI
  GtkWidget* ui_box = gtk_event_box_new();
  gtk_widget_set_halign(ui_box, GTK_ALIGN_FILL);
  gtk_widget_set_hexpand(ui_box, TRUE);
  gtk_widget_set_valign(ui_box, GTK_ALIGN_FILL);
  gtk_widget_set_vexpand(ui_box, TRUE);
  gtk_box_pack_start(GTK_BOX(vbox), ui_box, TRUE, TRUE, 0);
  gtk_widget_show(ui_box);
  gtk_widget_show(vbox);
  app->ui_box = ui_box;

  jalv->features.request_value.request = on_request_value;

  // zynthian: with -H, closing the window only hides it
  g_signal_connect(window, "delete-event", G_CALLBACK(on_window_delete), jalv);

  // zynthian: timed automation, as the console
  jalv_automation_open(jalv);
  if (jalv->opts.automation_order) {
    const char* const order_port =
      jalv_backend_register_order_port(jalv->backend);
    if (order_port) {
      fprintf(stdout, "#AUT> order %s\n", order_port);
    } else {
      fprintf(stdout, "#AUT> error no order port\n");
    }
    fflush(stdout);
  }

  // With -H the plugin UI is instantiated when the window is first shown
  if (!jalv->opts.hide_ui) {
    build_ui(jalv);
  }

  jalv_activate(jalv);
  if (!jalv->opts.hide_ui) {
    // The widgets' values (the window shows them; with -H show_window() does)
    zyn_muted = true; // zynthian's from the ring (zyn_print_prompt())
    jalv_refresh_ui(jalv);
    zyn_muted = false;
  }

  // zynthian: the initial values, the prompt line and commands on stdin
  zyn_fallback = gtk_command;
  zyn_print_prompt(jalv);
  GIOChannel* const channel = g_io_channel_unix_new(STDIN_FILENO);
  app->stdin_watch =
    g_io_add_watch(channel, G_IO_IN | G_IO_HUP | G_IO_ERR, on_stdin, jalv);
  g_io_channel_unref(channel);

  if (jalv->opts.hide_ui) {
    report_ui_visible(false);
  } else {
    __atomic_store_n(&jalv->process.ui_shows_controls, true, __ATOMIC_RELAXED);
    gtk_window_present(GTK_WINDOW(window));
  }
}

static gint
handle_local_options(GApplication* self, GVariantDict* options, gpointer data)
{
  (void)self;

  Jalv* const jalv = (Jalv*)data;
  App* const  app  = (App*)jalv->app;

  app->remaining = g_variant_dict_lookup_value(
    options, G_OPTION_REMAINING, G_VARIANT_TYPE_STRING_ARRAY);

  if (app->remaining) {
    size_t              length  = 0U;
    const gchar** const strings = g_variant_get_strv(app->remaining, &length);
    if (length == 1U) {
      app->load_arg = strings[0];
    }

    g_free(strings);

    if (length > 1U) {
      jalv_log(&jalv->log, JALV_LOG_ERR, "Unexpected trailing arguments");
      return 1;
    }
  }

  return -1;
}

int
jalv_frontend_run(Jalv* jalv)
{
  App* const app = (App*)jalv->app;

  g_signal_connect(G_OBJECT(app->application),
                   "handle-local-options",
                   G_CALLBACK(handle_local_options),
                   jalv);

  g_signal_connect(G_OBJECT(app->application),
                   "startup",
                   G_CALLBACK(on_application_startup),
                   jalv);

  g_signal_connect(G_OBJECT(app->application),
                   "shutdown",
                   G_CALLBACK(on_application_shutdown),
                   jalv);

  g_signal_connect(G_OBJECT(app->application),
                   "activate",
                   G_CALLBACK(on_application_activate),
                   jalv);

  setup_options(G_APPLICATION(app->application), &jalv->opts);

  return g_application_run(
    G_APPLICATION(app->application), jalv->args.argc, jalv->args.argv);
}

int
jalv_frontend_close(Jalv* jalv)
{
  // Called from jalv_update() when done, and by main() after the application
  // ended: quit only (main() ends with zyn_quick_exit(), App stays allocated)
  App* const app = (App*)jalv->app;
  if (app) {
    g_application_quit(G_APPLICATION(app->application));
  }
  return 0;
}
