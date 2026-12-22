// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: AGPL-3.0-or-later

#ifndef CLAPJACK_CLAP_PLUGIN_H
#define CLAPJACK_CLAP_PLUGIN_H

// One CLAP plugin, hosted by Oscairn's CLAP host (third_party/oscairn) through the Rust library in rust/.
//
// Threads, as Oscairn's host has them: load, service, the queries and the control calls on one main thread (the
// one that loaded the plugin); process and output_events on one audio thread. No call unwinds or aborts: a
// failure is a return value. The audio thread's calls allocate nothing and take no locks.

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct ClapjackPluginImpl ClapjackPlugin;

/// What an event is (ClapjackEvent.kind)
typedef enum {
  CLAPJACK_MIDI        = 1, ///< A MIDI message: data[0..size], size 1 to 3
  CLAPJACK_PARAM_VALUE = 2, ///< A parameter's plain value: id, value
  CLAPJACK_PARAM_MOD   = 3, ///< An offset around a parameter's value (CLAP's modulation): id, value
} ClapjackEventKind;

/// An event of a block, at a frame of it. Inputs: in frame order.
typedef struct {
  uint32_t frame;   ///< Frame in the block
  uint32_t kind;    ///< ClapjackEventKind
  uint32_t id;      ///< Parameter id (PARAM_*)
  uint32_t size;    ///< MIDI: bytes in data
  uint8_t  data[4]; ///< MIDI: the message
  double   value;   ///< PARAM_*: the value or the offset
} ClapjackEvent;

/// The transport for a block
typedef struct {
  bool     valid;       ///< False: no transport (the plugin gets none)
  bool     playing;     ///< Rolling
  double   tempo;       ///< Beats per minute
  double   beat;        ///< Position at the block's start, in beats
  double   bar_start;   ///< The current bar's start, in beats
  int32_t  bar;         ///< The current bar's number, from 0
  uint16_t numerator;   ///< Time signature
  uint16_t denominator; ///< Time signature
} ClapjackTransport;

/// A parameter
typedef struct {
  uint32_t id;            ///< CLAP parameter id
  uint32_t flags;         ///< CLAP_PARAM_* flags
  double   minimum;       ///< Plain value range
  double   maximum;       ///< Plain value range
  double   default_value; ///< Plain default value
  char     name[256];     ///< Its name
  char     module[256];   ///< Its module path ("Osc/Shape"), may be empty
} ClapjackParam;

/// Load the plugin `id` (NULL or empty: the file's first) from the CLAP file `path`, initialized and activated for
/// blocks of at most `max_frames` at `rate`. NULL with `error` (`size` bytes, NUL-terminated) saying why not. Main thread.
ClapjackPlugin*
clapjack_load(const char* path, const char* id, double rate, uint32_t max_frames, char* error, size_t size);

/// Deactivate and destroy the plugin. Main thread, with no process call running.
void
clapjack_free(ClapjackPlugin* plugin);

/// The plugin's id, name and vendor (valid until clapjack_free)
const char*
clapjack_id(const ClapjackPlugin* plugin);
const char*
clapjack_name(const ClapjackPlugin* plugin);
const char*
clapjack_vendor(const ClapjackPlugin* plugin);

/// Audio ports of a direction, and each port's channels and name
uint32_t
clapjack_audio_ports(const ClapjackPlugin* plugin, bool input);
uint32_t
clapjack_audio_port_channels(const ClapjackPlugin* plugin, bool input, uint32_t port);
/// Copy port `port`'s name into `name` (`size` bytes, NUL-terminated)
void
clapjack_audio_port_name(const ClapjackPlugin* plugin, bool input, uint32_t port, char* name, size_t size);

/// Note ports of a direction (notes and MIDI)
uint32_t
clapjack_note_ports(const ClapjackPlugin* plugin, bool input);

/// Parameters: how many, and parameter `index`'s description (false: no such index)
uint32_t
clapjack_param_count(const ClapjackPlugin* plugin);
bool
clapjack_param_info(const ClapjackPlugin* plugin, uint32_t index, ClapjackParam* param);
/// A parameter's current plain value, as the host last knew it (main thread)
double
clapjack_param_value(const ClapjackPlugin* plugin, uint32_t id);
/// Set a parameter from the main thread: it reaches the plugin at the next block. False: the queue is full or no id.
bool
clapjack_set_param(ClapjackPlugin* plugin, uint32_t id, double value);

/// The plugin's main-thread work: timers, fd callbacks, its requests (callback, restart). Call it often (each
/// update of the main loop).
void
clapjack_service(ClapjackPlugin* plugin);

/// Run one block (audio thread): `inputs` and `outputs` are the audio ports' channels in port order (`ni`, `no` of
/// them; a NULL input is silence), `frames` at most max_frames, `events` (`count`, in frame order) at their frames,
/// `transport` NULL for none. False: the plugin failed or the arguments were invalid; the outputs are silent then.
bool
clapjack_process(ClapjackPlugin*          plugin,
                 const float* const*      inputs,
                 uint32_t                 ni,
                 float* const*            outputs,
                 uint32_t                 no,
                 uint32_t                 frames,
                 const ClapjackEvent*     events,
                 uint32_t                 count,
                 const ClapjackTransport* transport);

/// The last block's output events (audio thread, after clapjack_process): its MIDI (notes as MIDI) and the
/// parameter values it changed. Copies at most `max` into `events`; the number copied.
uint32_t
clapjack_output_events(ClapjackPlugin* plugin, ClapjackEvent* events, uint32_t max);

#ifdef __cplusplus
} // extern "C"
#endif

#endif // CLAPJACK_CLAP_PLUGIN_H
