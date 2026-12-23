// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: ISC

// clapjack's GTK windows for a CLAP plugin's editor (--gui gtk): a GtkWindow on GDK's X11 backend (CLAP editors on
// Linux embed in an X11 window, under XWayland in a Wayland session), its X window the plugin's parent. GTK is set up
// at the first window (the window manager's atoms are made on the X server before the plugin loads); its events run
// in clapjack's loop (run_events), on the main thread as the plugin's editor.
// Built with GTK 3 (meson's clap_gtk), else clapjack_gtk_windows() is NULL.

#include "clap.h"

#include <stddef.h>

#ifdef CLAPJACK_GTK

#  include <gdk/gdkx.h>
#  include <gtk/gtk.h>

#  include <X11/Xlib.h>

#  include <poll.h>
#  include <stdio.h>
#  include <stdbool.h>
#  include <stdint.h>
#  include <stdlib.h>
#  include <time.h>

typedef struct {
  GtkWidget*            window;
  void*                 context;
  ClapjackWindowClosing closing;
  ClapjackWindowResized resized;
  uint32_t              width;
  uint32_t              height;
} GtkPluginWindow;

static bool     gtk_ready   = false;
static unsigned gtk_windows = 0U;

/// An X error said, not fatal (GDK's handler aborts): a plugin's editor may make a request on a window already
/// gone (JUCE's, closing late). Set after GTK's own, before any editor (a toolkit restoring the handler it found
/// gets this one back).
static int
on_x_error(Display* const display, XErrorEvent* const e)
{
  (void)display;
  fprintf(stderr,
          "X error %u (request %u.%u, resource 0x%lx), ignored\n",
          (unsigned)e->error_code,
          (unsigned)e->request_code,
          (unsigned)e->minor_code,
          (unsigned long)e->resourceid);
  return 0;
}

static bool
setup(void)
{
  if (!gtk_ready) {
    gdk_set_allowed_backends("x11");
    gtk_ready = gtk_init_check(NULL, NULL);
    if (gtk_ready) {
      XSetErrorHandler(on_x_error);
    }
  }
  return gtk_ready;
}

/// The atoms a window manager makes, made on the X server now, before the plugin (as Oscairn's X11 windows do):
/// editors look some up only if they exist, then use them (JUCE's, cached as it starts: BadAtom without a
/// manager). A connection of its own, closed again (atoms live as long as the server); false without X.
static bool
make_atoms(void)
{
  static const char* const atoms[] = {
    "WM_STATE",           "_NET_WM_STATE",         "_NET_WM_STATE_HIDDEN",     "_NET_WM_STATE_FOCUSED",
    "_NET_WM_STATE_FULLSCREEN", "_NET_WM_STATE_SKIP_TASKBAR", "_NET_FRAME_EXTENTS", "_NET_ACTIVE_WINDOW",
    "_NET_SUPPORTED",     "_NET_WM_NAME",          "_NET_WM_PID",              "_NET_WM_PING",
    "_NET_WM_ICON",       "_NET_WM_WINDOW_TYPE",   "_NET_WM_WINDOW_TYPE_NORMAL", "_NET_WORKAREA",
    "_MOTIF_WM_HINTS",    "_XEMBED",               "_XEMBED_INFO",             "UTF8_STRING",
  };
  Display* const display = XOpenDisplay(NULL);
  if (!display) {
    return false;
  }
  for (size_t i = 0U; i < sizeof(atoms) / sizeof(atoms[0]); ++i) {
    XInternAtom(display, atoms[i], False);
  }
  XCloseDisplay(display);
  return true;
}

static gboolean
on_delete(GtkWidget* const widget, GdkEvent* const event, gpointer const data)
{
  (void)event;
  GtkPluginWindow* const w = (GtkPluginWindow*)data;
  gtk_widget_hide(widget);
  w->closing(w->context);
  return TRUE; // hidden here; the host frees it
}

static gboolean
on_configure(GtkWidget* const widget, GdkEventConfigure* const event, gpointer const data)
{
  (void)widget;
  GtkPluginWindow* const w = (GtkPluginWindow*)data;
  uint32_t               width  = (uint32_t)event->width;
  uint32_t               height = (uint32_t)event->height;
  if ((width != w->width || height != w->height) && width > 0U && height > 0U) {
    w->resized(w->context, &width, &height); // the plugin may change them
    if (width != (uint32_t)event->width || height != (uint32_t)event->height) {
      gtk_window_resize(GTK_WINDOW(w->window), (gint)width, (gint)height);
    }
    w->width  = width;
    w->height = height;
  }
  return FALSE;
}

static void
fixed_size(GtkPluginWindow* const w, const bool resizable)
{
  gtk_window_set_resizable(GTK_WINDOW(w->window), resizable);
  if (!resizable) {
    gtk_widget_set_size_request(w->window, (gint)w->width, (gint)w->height);
  }
}

static void*
create(const char* const          title,
       const uint32_t             width,
       const uint32_t             height,
       const bool                 resizable,
       void* const                context,
       const ClapjackWindowClosing closing,
       const ClapjackWindowResized resized)
{
  if (!setup()) {
    return NULL;
  }
  GtkPluginWindow* const w = (GtkPluginWindow*)calloc(1U, sizeof(GtkPluginWindow));
  w->context               = context;
  w->closing               = closing;
  w->resized               = resized;
  w->width                 = width ? width : 1U;
  w->height                = height ? height : 1U;
  w->window                = gtk_window_new(GTK_WINDOW_TOPLEVEL);
  gtk_window_set_title(GTK_WINDOW(w->window), title);
  gtk_window_set_default_size(GTK_WINDOW(w->window), (gint)w->width, (gint)w->height);
  fixed_size(w, resizable);
  g_signal_connect(w->window, "delete-event", G_CALLBACK(on_delete), w);
  g_signal_connect(w->window, "configure-event", G_CALLBACK(on_configure), w);
  gtk_widget_realize(w->window); // its X window, for the plugin to be put in
  ++gtk_windows;
  return w;
}

static void*
view(void* const window)
{
  GtkPluginWindow* const w = (GtkPluginWindow*)window;
  return (void*)(uintptr_t)GDK_WINDOW_XID(gtk_widget_get_window(w->window));
}

static void
title(void* const window, const char* const text)
{
  gtk_window_set_title(GTK_WINDOW(((GtkPluginWindow*)window)->window), text);
}

static void
size(void* const window, const uint32_t width, const uint32_t height)
{
  GtkPluginWindow* const w = (GtkPluginWindow*)window;
  w->width                 = width ? width : 1U;
  w->height                = height ? height : 1U;
  if (!gtk_window_get_resizable(GTK_WINDOW(w->window))) {
    gtk_widget_set_size_request(w->window, (gint)w->width, (gint)w->height);
  }
  gtk_window_resize(GTK_WINDOW(w->window), (gint)w->width, (gint)w->height);
}

static void
resizable(void* const window, const bool can)
{
  fixed_size((GtkPluginWindow*)window, can);
}

static void
show(void* const window, const bool visible)
{
  GtkWidget* const widget = ((GtkPluginWindow*)window)->window;
  if (visible) {
    gtk_widget_show(widget);
  } else {
    gtk_widget_hide(widget);
  }
  // Done now: clapjack runs GTK's events only while a window is shown
  while (gtk_events_pending()) {
    gtk_main_iteration_do(FALSE);
  }
  gdk_display_flush(gdk_display_get_default());
}

static void
destroy(void* const window)
{
  GtkPluginWindow* const w = (GtkPluginWindow*)window;
  gtk_widget_destroy(w->window);
  free(w);
  --gtk_windows;
  while (gtk_events_pending()) {
    gtk_main_iteration_do(FALSE);
  }
}

static int64_t
now_ms(void)
{
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

/// GTK's events for up to milliseconds, ending early when descriptor can be read; false without a window
static bool
run_events(const int descriptor, const int milliseconds)
{
  if (!gtk_ready || !gtk_windows) {
    return false;
  }
  const int64_t until = now_ms() + milliseconds;
  do {
    while (gtk_events_pending()) {
      gtk_main_iteration_do(FALSE);
    }
    struct pollfd fd = {descriptor, POLLIN, 0};
    const int64_t left = until - now_ms();
    if (poll(&fd, descriptor >= 0 ? 1 : 0, left < 4 ? (int)(left > 0 ? left : 0) : 4) > 0) {
      break; // a command
    }
  } while (now_ms() < until);
  return true;
}

static const ClapjackWindowProvider provider = {
  "x11", create, view, title, size, resizable, show, destroy, run_events,
};

const ClapjackWindowProvider*
clapjack_gtk_windows(void)
{
  // The atoms now, before the plugin (its toolkit may look them up as it starts: JUCE's, cached); GTK itself at
  // the first window, so an instance whose window is never shown doesn't pay for it (about 40 MB, 4 threads)
  return make_atoms() ? &provider : NULL;
}

#else

const ClapjackWindowProvider*
clapjack_gtk_windows(void)
{
  return NULL;
}

#endif
