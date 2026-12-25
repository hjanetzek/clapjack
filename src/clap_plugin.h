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
  CLAPJACK_RING_NOTE   = 4, ///< A note on or off of the note ring: data[0..3], id the ring's note id (0: none)
  CLAPJACK_RING_EXPRESSION = 5, ///< The ring's note id's expression: data[0] 0 tuning (semitones), 1 pressure, 2 brightness; value
  CLAPJACK_RING_PARAM_MOD  = 6, ///< The ring's note id's modulation: data[0..4] the parameter id (native); value the amount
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

/// Parameter flags (ClapjackParam.flags): CLAP's CLAP_PARAM_* values
enum {
  CLAPJACK_PARAM_STEPPED  = 1 << 0, ///< Integer values only
  CLAPJACK_PARAM_PERIODIC = 1 << 1, ///< Wraps around
  CLAPJACK_PARAM_HIDDEN   = 1 << 2, ///< Not for the user
  CLAPJACK_PARAM_READONLY = 1 << 3, ///< The plugin's output, not settable
  CLAPJACK_PARAM_BYPASS   = 1 << 4, ///< The plugin's own bypass
  CLAPJACK_PARAM_MODULATABLE = 1 << 10, ///< Takes CLAP's modulation (PARAM_MOD: an offset around its value)
};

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

/// The plugin's latency in frames (CLAP's latency extension; 0 without), as of its last activation
uint32_t
clapjack_latency(const ClapjackPlugin* plugin);

/// helpers threads for the plugin's tasks (CLAP's thread-pool, offered from then on): before
/// clapjack_load, once per process; false when done already
bool
clapjack_set_threads(uint32_t helpers);

/// The pool's helpers, requests, tasks, tasks a helper ran and whether real-time scheduling was refused
/// to the helpers (1: tasks run serially), into out[5] (0 without a pool)
void
clapjack_thread_stats(uint64_t* out);

/// The plugin's processed blocks, their time in all and the longest (microseconds), the blocks it slept
/// through and its process errors, into out[5]
void
clapjack_block_stats(const ClapjackPlugin* plugin, double* out);

/// The next voice the plugin ended (its NOTE_END), or whose NOTE_END didn't come within the hold (timeout):
/// its note id (-1: none), the MIDI channel (0 to 15) and key it was played on. False when there is none.
/// Main thread.
bool
clapjack_pop_note_end(const ClapjackPlugin* plugin, int32_t* id, int16_t* channel, int16_t* key, bool* timeout);

/// Ends lost for want of room since the last call. Main thread.
uint64_t
clapjack_note_ends_lost(const ClapjackPlugin* plugin);

/// Whether the notes come from a note ring (CLAPJACK_RING_NOTE events): JACK MIDI's note ons and offs are skipped from
/// the next block on. Any thread.
void
clapjack_set_ring_notes(const ClapjackPlugin* plugin, bool ring);

/// The ring's expression and modulation records skipped so far (no such note, a parameter without per-note
/// modulation, a port that takes MIDI). Any thread.
uint64_t
clapjack_ring_unknown(const ClapjackPlugin* plugin);

/// JACK MIDI note ons and offs skipped for the note ring so far. Any thread.
uint64_t
clapjack_ring_ignored(const ClapjackPlugin* plugin);

/// Show or hide the plugin's own window (its editor in a host window: X11, or the provider's), titled title;
/// false with why in error when it can't (no window, no X display, refused). Main thread.
bool
clapjack_show_window(const ClapjackPlugin* plugin, bool show, const char* title, char* error, size_t size);

/// Whether the plugin's window is open (shown, not closed by the person). Main thread.
bool
clapjack_window_open(const ClapjackPlugin* plugin);

/// The plugin windows' events for up to milliseconds, ending early when descriptor can be read; false at
/// once when no window was made. Main thread.
bool
clapjack_run_window_events(int descriptor, int milliseconds);

/// What a person closing or resizing a window tells the host (Oscairn's window.rs)
typedef void (*ClapjackWindowClosing)(void* context);
typedef void (*ClapjackWindowResized)(void* context, uint32_t* width, uint32_t* height);

/// A process's own plugin windows (a toolkit's), as Oscairn's window::Provider: api is the CLAP window API of
/// view()'s handles ("x11"); a window is the provider's opaque pointer
typedef struct {
  const char* api;
  void* (*create)(const char* title, uint32_t width, uint32_t height, bool resizable, void* context,
                  ClapjackWindowClosing closing, ClapjackWindowResized resized);
  void* (*view)(void* window);
  void (*title)(void* window, const char* title);
  void (*size)(void* window, uint32_t width, uint32_t height);
  void (*resizable)(void* window, bool resizable);
  void (*show)(void* window, bool show);
  void (*free)(void* window);
  bool (*run_events)(int descriptor, int milliseconds);
} ClapjackWindowProvider;

/// The process's plugin windows from provider, before the plugin is loaded; false when one was set already
bool
clapjack_set_window_provider(const ClapjackWindowProvider* provider);

/// clapjack's command-line modes (--scan, --describe, the scan's helper): the exit status, or -1 when argv
/// asks for none (run a plugin)
int
clapjack_tool(int argc, const char* const* argv);

/// The plugin's parameters now (clapjack_param_json's; they change when clapjack_params_report tells)
uint32_t
clapjack_param_list_count(const ClapjackPlugin* plugin);

/// Parameter index as one line of JSON into out (size bytes, cut to fit, NUL-terminated): its length
/// without the NUL, 0 for none
size_t
clapjack_param_json(const ClapjackPlugin* plugin, uint32_t index, char* out, size_t size);

/// What a rescan of the plugin's parameters changed since it was loaded or this last reported, printed to
/// stdout (#PAR> changed all|info|text, the changed parameters' lines, #PAR> end N); nothing when nothing
/// changed. Flush stdout first.
void
clapjack_params_report(const ClapjackPlugin* plugin);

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

/// The next parameter change the plugin reported (its own UI, its automation, a preset or state load), main
/// thread: false when there are none left.
bool
clapjack_pop_param(ClapjackPlugin* plugin, uint32_t* id, double* value);

/// Save the plugin's state into the directory `dir` (made if missing; its files replaced): `plugin.id` and
/// `state.clap`. False with `error` (`size` bytes) saying why not. Main thread.
bool
clapjack_save_state(ClapjackPlugin* plugin, const char* dir, char* error, size_t size);

/// Load a state saved with clapjack_save_state: its directory, or its `state.clap`. False with `error`. Main thread.
bool
clapjack_load_state(ClapjackPlugin* plugin, const char* path, char* error, size_t size);

/// Save a host-side preset: the plugin's state in `BASE/PLUGIN.presets.clap/LABEL/` with `preset.txt` (label, bank,
/// plugin id); `bank` may be NULL. Its URI (`file://DIR/`) into `uri` (`uri_size` bytes). False with `error`.
/// Main thread.
bool
clapjack_save_preset(ClapjackPlugin* plugin,
                     const char*     base,
                     const char*     bank,
                     const char*     label,
                     char*           uri,
                     size_t          uri_size,
                     char*           error,
                     size_t          size);

/// List the presets: the plugin's own (CLAP preset discovery, asked once), then the host-side ones of this plugin
/// under each directory of `bases` (`:`-separated, may be NULL). Their number; clapjack_preset() reads them.
/// Main thread.
uint32_t
clapjack_preset_count(ClapjackPlugin* plugin, const char* bases);

/// Preset `index` of the last clapjack_preset_count(): its URI and name. False: no such index.
bool
clapjack_preset(const ClapjackPlugin* plugin,
                uint32_t              index,
                char*                 uri,
                size_t                uri_size,
                char*                 name,
                size_t                name_size);

/// Load a preset by its URI: the plugin's own (`clap-preset:...`) or a host-side one (`file://DIR/`). False with
/// `error`. Main thread.
bool
clapjack_load_preset(ClapjackPlugin* plugin, const char* uri, char* error, size_t size);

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
