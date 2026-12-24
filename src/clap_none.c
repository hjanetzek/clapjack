// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: ISC

// jalv without CLAP: the CLAP entry points jalv's code calls, none of which runs (no plugin is a CLAP plugin,
// process.clap stays NULL). clapjack, built with -Dclap=enabled, links src/clap.c and the Rust CLAP host instead.

#include "clap.h"
#include "clap_notes.h"
#include "clap_plugin.h"

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

bool
jalv_is_clap(const char* const arg)
{
  (void)arg;
  return false;
}

int
jalv_open_clap(Jalv* const jalv, const char* const arg)
{
  (void)jalv;
  (void)arg;
  return 1;
}

void
jalv_close_clap(Jalv* const jalv)
{
  (void)jalv;
}

void
jalv_clap_update(Jalv* const jalv)
{
  (void)jalv;
}

double
jalv_clap_value(const Jalv* const jalv, const void* const control)
{
  (void)jalv;
  (void)control;
  return 0.0;
}

void
jalv_clap_set(Jalv* const jalv, const void* const control, const double value)
{
  (void)jalv;
  (void)control;
  (void)value;
}

void
jalv_clap_print_params(Jalv* const jalv)
{
  (void)jalv;
}

void
jalv_clap_ui(Jalv* const jalv, const char* const what)
{
  (void)jalv;
  (void)what;
}

bool
jalv_clap_window_shown(const Jalv* const jalv)
{
  (void)jalv;
  return false;
}

void
jalv_clap_open_notes(Jalv* const jalv)
{
  (void)jalv;
}

bool
jalv_clap_notes(Jalv* const jalv, const char* const line)
{
  (void)jalv;
  (void)line;
  return false;
}

bool
clapjack_run_window_events(const int descriptor, const int milliseconds)
{
  (void)descriptor;
  (void)milliseconds;
  return false;
}

void
jalv_clap_print_threads(Jalv* const jalv)
{
  (void)jalv;
}

void
jalv_clap_print_presets(Jalv* const jalv)
{
  (void)jalv;
}

void
jalv_clap_load_preset(Jalv* const jalv, const char* const uri)
{
  (void)jalv;
  (void)uri;
}

void
jalv_clap_save_preset(Jalv* const jalv, const char* const arg)
{
  (void)jalv;
  (void)arg;
}

void
jalv_clap_save_state(Jalv* const jalv, const char* const dir)
{
  (void)jalv;
  (void)dir;
}

void
jalv_clap_load_state(Jalv* const jalv, const char* const path)
{
  (void)jalv;
  (void)path;
}

int
clapjack_tool(const int argc, const char* const* const argv)
{
  (void)argc;
  (void)argv;
  return -1;
}

bool
clapjack_process(ClapjackPlugin* const          plugin,
                 const float* const* const      inputs,
                 const uint32_t                 ni,
                 float* const* const            outputs,
                 const uint32_t                 no,
                 const uint32_t                 frames,
                 const ClapjackEvent* const     events,
                 const uint32_t                 count,
                 const ClapjackTransport* const transport)
{
  (void)plugin;
  (void)inputs;
  (void)ni;
  (void)outputs;
  (void)no;
  (void)frames;
  (void)events;
  (void)count;
  (void)transport;
  return false;
}

uint32_t
clapjack_output_events(ClapjackPlugin* const plugin, ClapjackEvent* const events, const uint32_t max)
{
  (void)plugin;
  (void)events;
  (void)max;
  return 0U;
}

uint32_t
jalv_clap_notes_read(JalvClapNotes* const notes,
                     const uint32_t       f0,
                     const uint32_t       nframes,
                     ClapjackEvent* const events,
                     const uint32_t       n,
                     const uint32_t       max)
{
  (void)notes;
  (void)f0;
  (void)nframes;
  (void)events;
  (void)max;
  return n;
}
