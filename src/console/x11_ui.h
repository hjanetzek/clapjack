// Copyright 2026 zynthian contributors
// SPDX-License-Identifier: ISC

#ifndef JALV_CONSOLE_X11_UI_H
#define JALV_CONSOLE_X11_UI_H

#include "../jalv.h"

#include <stdbool.h>

// zynthian: the console's X11 window for a plugin's own X11 UI (--x11-ui): ui show|hide|toggle, #GUI> shown|hidden,
// as jalv.gtk3 -H does them, without GTK. See ZYNTHIAN.md "X11 UIs in the console".

/// Whether this build has X11 UIs (meson's x11_ui)
bool
jalv_x11_ui_built(void);

/// Show (1), hide (0) or toggle (-1) the plugin's UI: instantiated in a window of its own when shown, freed when
/// hidden (as jalv.gtk3 -H's lazy UI); #GUI> shown|hidden, or an error on stderr
void
jalv_x11_ui_show(Jalv* jalv, int show);

/// Whether the UI is shown
bool
jalv_x11_ui_shown(void);

/// The window's events and the UI's idle call, then up to milliseconds waiting for them or for descriptor (stdin)
/// to be readable: true when descriptor is
bool
jalv_x11_ui_run(Jalv* jalv, int descriptor, int milliseconds);

/// The UI and its window gone (at exit)
void
jalv_x11_ui_close(Jalv* jalv);

#endif // JALV_CONSOLE_X11_UI_H
