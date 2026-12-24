// Copyright 2007-2022 David Robillard <d@drobilla.net>
// SPDX-License-Identifier: ISC

#ifndef JALV_OPTIONS_H
#define JALV_OPTIONS_H

#include "attributes.h"

#include <stdint.h>

// Program options
JALV_BEGIN_DECLS

typedef struct {
  char*    name;            ///< Client name
  int      name_exact;      ///< Exit if name is taken
  char**   controls;        ///< Control values
  uint32_t ring_size;       ///< Plugin <=> UI communication buffer size
  uint32_t block_length;    ///< Audio block length in frames
  double   update_rate;     ///< UI update rate in Hz
  double   scale_factor;    ///< UI scale factor
  int      dump;            ///< Dump communication iff true
  int      trace;           ///< Print trace log iff true
  int      generic_ui;      ///< Use generic UI iff true
  int      show_hidden;     ///< Show controls for notOnGUI ports
  int      minimal_ui;      ///< Hide menu iff true
  int      show_ui;         ///< Show non-embedded UI
  int      print_controls;  ///< Print control changes to stdout
  int      non_interactive; ///< Do not listen for commands on stdin
  char*    ui_uri;          ///< URI of UI to load
  int      automation_fd;   ///< Timed automation area (tpi.h) as an inherited fd, 0: none
  char*    automation_shm;  ///< Timed automation area as a POSIX shared memory name
  int      automation_order; ///< Register the order port automation_in (no data)
  int      jack_metadata;   ///< Set JACK port metadata (order, pretty name, CV type)
  int      threads;         ///< clapjack: helper threads of CLAP's thread-pool (--threads N), 0: none
  int      notes_fd;        ///< clapjack: the note ring (zynring.h) as an inherited fd, 0: none
  char*    notes_shm;       ///< clapjack: the note ring as a POSIX shared memory name
  char*    clap_gui;        ///< clapjack: the plugin windows' kind (--gui x11|gtk), NULL: x11
  int      x11_ui;          ///< zynthian: the plugin's X11 UI in a window of the console's (--x11-ui)
  int      unset_default;   ///< Preset loads set the controls the preset lacks to their defaults (-D)
  int      hide_ui;         ///< GTK: start with the window hidden, closing hides it (-H)
  char*    bundles;         ///< Bundle directories to load instead of LV2_PATH (zynthian)
} JalvOptions;

JALV_END_DECLS

#endif // JALV_OPTIONS_H
