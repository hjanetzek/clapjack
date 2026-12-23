// Copyright 2026 zynthian contributors
// SPDX-License-Identifier: ISC

// zynthian: a plugin's own X11 UI (ui:X11UI, most LV2 UIs: DPF's, JUCE's, x42's) in a plain X11 window of the console
// frontend's (--x11-ui), without GTK: jalv.gtk3 -H's ui show|hide|toggle and #GUI> lines. The UI is a child of the
// window (ui:parent, suil instantiates an X11 UI for an X11 host natively); its size comes by ui:resize or its own
// window's geometry; its events run in its idle call (ui:idleInterface), from the console's loop. Hidden, the UI is
// freed (as jalv.gtk3 -H's lazy UI: a hidden UI keeps its timers), instantiated again with the current values when
// shown.

#include "x11_ui.h"

#include <stdbool.h>

#if USE_X11UI && USE_SUIL

#  include "../control.h"
#  include "../jalv.h"
#  include "../log.h"
#  include "../process.h"
#  include "../query.h"
#  include "../types.h"
#  include "../zynthian.h"

#  include <X11/Xatom.h>
#  include <X11/Xlib.h>
#  include <X11/Xutil.h>
#  include <lilv/lilv.h>
#  include <lv2/ui/ui.h>
#  include <suil/suil.h>

#  include <poll.h>
#  include <stdint.h>
#  include <stdio.h>
#  include <stdlib.h>

typedef struct {
  Display* display;
  Window   window;
  Atom     delete_window;
  Atom     protocols;
  bool     shown;
  int      width;
  int      height;
} X11UI;

static X11UI x11 = {NULL, 0, 0, 0, false, 0, 0};

bool
jalv_x11_ui_built(void)
{
  return true;
}

bool
jalv_x11_ui_shown(void)
{
  return x11.shown;
}

static void
report(const bool shown)
{
  fprintf(stdout, "#GUI> %s\n", shown ? "shown" : "hidden");
  fflush(stdout);
}

/// An X error said, not fatal: a UI may make a request on a window already gone (as it closes)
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

/// The connection, once; the atoms a window manager makes, made too (UIs look some up only if they exist and then
/// use them: JUCE's gave BadAtom without a manager)
static bool
connect(void)
{
  if (x11.display) {
    return true;
  }
  if (!XInitThreads() || !(x11.display = XOpenDisplay(NULL))) {
    return false;
  }
  XSetErrorHandler(on_x_error);
  static const char* const atoms[] = {
    "WM_STATE",           "_NET_WM_STATE",         "_NET_WM_STATE_HIDDEN",     "_NET_WM_STATE_FOCUSED",
    "_NET_WM_STATE_FULLSCREEN", "_NET_WM_STATE_SKIP_TASKBAR", "_NET_FRAME_EXTENTS", "_NET_ACTIVE_WINDOW",
    "_NET_SUPPORTED",     "_NET_WM_NAME",          "_NET_WM_PID",              "_NET_WM_PING",
    "_NET_WM_ICON",       "_NET_WM_WINDOW_TYPE",   "_NET_WM_WINDOW_TYPE_NORMAL", "_NET_WORKAREA",
    "_MOTIF_WM_HINTS",    "_XEMBED",               "_XEMBED_INFO",             "UTF8_STRING",
  };
  for (size_t i = 0U; i < sizeof(atoms) / sizeof(atoms[0]); ++i) {
    XInternAtom(x11.display, atoms[i], False);
  }
  x11.delete_window = XInternAtom(x11.display, "WM_DELETE_WINDOW", False);
  x11.protocols     = XInternAtom(x11.display, "WM_PROTOCOLS", False);
  return true;
}

/// The window at width x height; fixed unless resizable
static void
set_size(const int width, const int height, const bool resizable)
{
  x11.width  = width > 0 ? width : 1;
  x11.height = height > 0 ? height : 1;
  XSizeHints* const hints = XAllocSizeHints();
  if (hints) {
    if (!resizable) {
      hints->flags      = PMinSize | PMaxSize;
      hints->min_width  = hints->max_width  = x11.width;
      hints->min_height = hints->max_height = x11.height;
    }
    XSetWMNormalHints(x11.display, x11.window, hints);
    XFree(hints);
  }
  XResizeWindow(x11.display, x11.window, (unsigned)x11.width, (unsigned)x11.height);
}

/// ui:resize, the UI's size request
static int
ui_resize(LV2UI_Feature_Handle handle, const int width, const int height)
{
  Jalv* const jalv = (Jalv*)handle;
  if (x11.window) {
    set_size(width, height, jalv->ui && jalv_ui_is_resizable(jalv->world, jalv->ui));
    XFlush(x11.display);
  }
  return 0;
}

static LV2UI_Resize resize_feature_data = {NULL, ui_resize};

/// The input control values to the new UI, then a patch:Get for its properties
static void
send_values_to_ui(Jalv* const jalv)
{
  for (uint32_t i = 0U; i < jalv->num_ports; ++i) {
    const JalvProcessPort* const port = &jalv->process.ports[i];
    if (port->type == TYPE_CONTROL) {
      const float value = jalv->process.controls_buf[i];
      suil_instance_port_event(jalv->ui_instance, i, sizeof(float), 0, &value);
    }
  }
  zyn_muted = true; // The values are no news for zynthian
  jalv_refresh_ui(jalv);
  zyn_muted = false;
}

static void
free_ui(Jalv* const jalv)
{
  if (jalv->ui_instance) {
    __atomic_store_n(&jalv->process.ui_wants_midi, false, __ATOMIC_RELAXED);
    suil_instance_free(jalv->ui_instance);
    jalv->ui_instance = NULL;
    suil_host_free(jalv->ui_host);
    jalv->ui_host = NULL;
  }
  if (x11.window) {
    // The UI's own window first moved out of ours (as GDK moves a foreign child), should it go later
    Window   root     = 0;
    Window   parent   = 0;
    Window*  children = NULL;
    unsigned n        = 0U;
    if (XQueryTree(x11.display, x11.window, &root, &parent, &children, &n) && children) {
      for (unsigned i = 0U; i < n; ++i) {
        XUnmapWindow(x11.display, children[i]);
        XReparentWindow(x11.display, children[i], root, 0, 0);
      }
      XFree(children);
    }
    XDestroyWindow(x11.display, x11.window);
    XFlush(x11.display);
    x11.window = 0;
  }
  __atomic_store_n(&jalv->process.ui_shows_controls, false, __ATOMIC_RELAXED);
  x11.shown = false;
}

static bool
make_ui(Jalv* const jalv)
{
  if (!jalv->ui) {
    fprintf(stderr, "error: no plugin window: the plugin has no X11 UI\n");
    return false;
  }
  if (!connect()) {
    fprintf(stderr, "error: no plugin window: no X display\n");
    return false;
  }
  const int screen = DefaultScreen(x11.display);
  x11.window       = XCreateSimpleWindow(x11.display,
                                   RootWindow(x11.display, screen),
                                   0,
                                   0,
                                   1,
                                   1,
                                   0,
                                   BlackPixel(x11.display, screen),
                                   BlackPixel(x11.display, screen));
  XStoreName(x11.display, x11.window, jalv->opts.name ? jalv->opts.name : "jalv");
  XSetWMProtocols(x11.display, x11.window, &x11.delete_window, 1);
  XSelectInput(x11.display, x11.window, StructureNotifyMask);
  XSync(x11.display, False); // on the server before the UI, on its own connection, makes its window in it
  x11.width = x11.height = 0;

  resize_feature_data.handle            = jalv;
  jalv->features.ui_resize_feature.URI  = LV2_UI__resize;
  jalv->features.ui_resize_feature.data = &resize_feature_data;
  jalv_instantiate_ui(jalv, LV2_UI__X11UI, (void*)(uintptr_t)x11.window);
  if (!jalv->ui_instance) {
    fprintf(stderr, "error: no plugin window: the UI didn't instantiate\n");
    free_ui(jalv);
    return false;
  }

  // Its size, unless it said one (ui:resize): its own window's
  if (!x11.width) {
    Window       root   = 0;
    int          x      = 0;
    int          y      = 0;
    unsigned     width  = 0U;
    unsigned     height = 0U;
    unsigned     border = 0U;
    unsigned     depth  = 0U;
    const Window widget = (Window)(uintptr_t)suil_instance_get_widget(jalv->ui_instance);
    if (widget && XGetGeometry(x11.display, widget, &root, &x, &y, &width, &height, &border, &depth)) {
      set_size((int)width, (int)height, jalv_ui_is_resizable(jalv->world, jalv->ui));
    } else {
      set_size(640, 480, true);
    }
  }
  send_values_to_ui(jalv);
  return true;
}

void
jalv_x11_ui_show(Jalv* const jalv, const int show)
{
  const bool want = show < 0 ? !x11.shown : show > 0;
  if (want && !x11.shown) {
    if (!x11.window && !make_ui(jalv)) {
      report(false);
      return;
    }
    __atomic_store_n(&jalv->process.ui_shows_controls, true, __ATOMIC_RELAXED);
    XMapRaised(x11.display, x11.window);
    XFlush(x11.display);
    x11.shown = true;
  } else if (!want && x11.window) {
    free_ui(jalv);
  }
  report(x11.shown);
}

/// The window's events: the person's close hides it (#GUI> hidden), a resize goes to the UI (ui:resize, its
/// extension data)
static void
window_events(Jalv* const jalv)
{
  while (x11.display && XPending(x11.display) > 0) {
    XEvent e;
    XNextEvent(x11.display, &e);
    if (!x11.window || e.xany.window != x11.window) {
      continue;
    }
    if (e.type == ClientMessage && e.xclient.message_type == x11.protocols &&
        (Atom)e.xclient.data.l[0] == x11.delete_window) {
      free_ui(jalv);
      report(false);
      return;
    }
    if (e.type == ConfigureNotify &&
        (e.xconfigure.width != x11.width || e.xconfigure.height != x11.height)) {
      x11.width  = e.xconfigure.width;
      x11.height = e.xconfigure.height;
      const LV2UI_Resize* const resize =
        jalv->ui_instance
          ? (const LV2UI_Resize*)suil_instance_extension_data(jalv->ui_instance, LV2_UI__resize)
          : NULL;
      if (resize && resize->ui_resize) {
        resize->ui_resize(suil_instance_get_handle(jalv->ui_instance), x11.width, x11.height);
      }
    }
  }
}

bool
jalv_x11_ui_run(Jalv* const jalv, const int descriptor, const int milliseconds)
{
  window_events(jalv);
  if (x11.shown && jalv->ui_instance) {
    const LV2UI_Idle_Interface* const idle =
      (const LV2UI_Idle_Interface*)suil_instance_extension_data(jalv->ui_instance, LV2_UI__idleInterface);
    if (idle && idle->idle(suil_instance_get_handle(jalv->ui_instance))) {
      free_ui(jalv); // the UI closed itself
      report(false);
    }
  }
  struct pollfd fds[2] = {{descriptor, POLLIN, 0}, {x11.display ? ConnectionNumber(x11.display) : -1, POLLIN, 0}};
  const int     rc     = poll(fds, x11.display ? 2 : 1, milliseconds);
  return rc > 0 && (fds[0].revents & POLLIN);
}

void
jalv_x11_ui_close(Jalv* const jalv)
{
  if (x11.window) {
    free_ui(jalv);
  }
  if (x11.display) {
    XCloseDisplay(x11.display);
    x11.display = NULL;
  }
}

#else

bool
jalv_x11_ui_built(void)
{
  return false;
}

void
jalv_x11_ui_show(Jalv* const jalv, const int show)
{
  (void)jalv;
  (void)show;
  fprintf(stderr, "error: no plugin window: this jalv has no X11 UIs\n");
}

bool
jalv_x11_ui_shown(void)
{
  return false;
}

bool
jalv_x11_ui_run(Jalv* const jalv, const int descriptor, const int milliseconds)
{
  (void)jalv;
  (void)descriptor;
  (void)milliseconds;
  return false;
}

void
jalv_x11_ui_close(Jalv* const jalv)
{
  (void)jalv;
}

#endif
