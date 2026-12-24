/* SPDX-License-Identifier: AGPL-3.0-or-later */
/* The CLAP host, Rust (core/clap-host/rust), behind one C interface for its C++ callers: one plugin instance, loaded from
 * its library, with what ClapHost (plugin_host.cpp, the PluginHost the engine and the plugin worker use) asks of it;
 * discovery, the event types and the process's settings for kick_clap/Host.h and Discovery.h (kick_clap.cpp). Rust's
 * types are generated from this file into core/clap-host/rust/src/bindings.rs (its test clap_host_h_unchanged fails
 * when this file moves).
 *
 * Threads: control calls on one main thread; process and the calls named
 * audio thread on one audio thread; enqueue (send_event), statistics and the counters on any. Nothing an audio
 * thread calls allocates or locks.
 *
 * A call returning bool, or int (-1), can fail: false (or -1) and oscairn_clap_error says why on this thread.
 * Lists are given item by item to a callback, during the call; the strings and arrays it is handed live as long.
 *
 * C, so bindgen reads it; C++ sees kick::clap::Event, kick::clap::Statistics and std::atomic<uint32_t> in the same
 * bytes (asserted below). */
#pragma once
#include <clap/entry.h>
#include <clap/events.h>
#include <oscairn-clap/assets.h>
#include <oscairn-clap/hardware.h>
#include <oscairn-clap/effect-contexts.h>
#include <oscairn-clap/memory.h>
#include <oscairn-clap/sound-contexts.h>
#include <oscairn-clap/voice-budget.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
#include <atomic>
#include <kick_clap/Host.h>
typedef kick::clap::Event oscairn_clap_event;
typedef kick::clap::Statistics oscairn_clap_statistics;
typedef std::atomic<uint32_t> oscairn_clap_wake;
typedef std::atomic<bool> oscairn_clap_flag;
static_assert(sizeof(oscairn_clap_event) == 64 && alignof(oscairn_clap_event) == 8, "an event is 64 bytes");
static_assert(sizeof(oscairn_clap_wake) == 4 && std::atomic<uint32_t>::is_always_lock_free, "the wake word");
static_assert(sizeof(kick::clap::Statistics) == 8 * 20 && offsetof(kick::clap::Statistics, restarts) == 8 * 8 &&
              offsetof(kick::clap::Statistics, cpuMicroseconds) == 8 * 19, "kick::clap::Statistics as the C struct lays it out");
extern "C" {
#else
typedef struct { _Alignas(8) uint8_t bytes[64]; } oscairn_clap_event; /* kick::clap::Event */
typedef uint32_t oscairn_clap_wake;                                    /* an atomic word */
typedef bool oscairn_clap_flag;                                        /* an atomic flag */
/* kick::clap::Statistics, field for field (Host.h says what each counts). */
typedef struct
{
    uint64_t blocks, droppedEvents, processErrors;
    double lastMicroseconds, maximumMicroseconds;
    uint64_t deadlineMisses, controlSilences, idleBlocks;
    uint64_t restarts;
    uint64_t lateBlocks, silentBlocks;
    double allowanceMicroseconds;
    uint64_t busyBlocks, missPanics, minorFaults, majorFaults, involuntarySwitches;
    uint64_t calledBlocks, restedBlocks;
    double cpuMicroseconds;
} oscairn_clap_statistics;
#endif

typedef struct oscairn_clap_host oscairn_clap_host; /* one plugin instance */

/* Where plugins resolve sound assets (kick::clap::AssetResolver, RFC 0009), as oscairn.assets answers a plugin
 * (oscairn-clap/assets.h) once the host checked the thread and the arguments: a failure's reason written into message. */
typedef struct
{
    void* context;
    bool (*resolve)(void* context, oscairn_asset_ref_t* ref, char* path, uint32_t path_capacity, char* message, uint32_t message_capacity);
    bool (*library_root)(void* context, const char* library, const char* min_version, char* path, uint32_t path_capacity);
    bool (*create)(void* context, const char* file, oscairn_asset_ref_t* ref, char* message, uint32_t message_capacity);
    bool (*resolve_sample)(void* context, const oscairn_asset_ref_t* ref, char* path, uint32_t path_capacity, oscairn_sample_location_t* location,
                           char* message, uint32_t message_capacity);
    /* RFC 0052 (draft 5's list): the installed library items of `type` (1 to 128 bytes) whose document version is at most max_version (0: any),
     * as the control layer's assets.items lists them, written into items, at most capacity; returns how many it wrote. Any thread (a worker's
     * request may come from a restart's), so it reads what the control layer published, never the library itself. Its own context:
     * the control layer's, not the store's. Null: no items. Each other member null: that call fails, as with no store. */
    void* items_context;
    uint32_t (*items)(void* items_context, const char* type, uint32_t max_version, oscairn_item_t* items, uint32_t capacity);
} oscairn_clap_assets;

/* The process's accelerators (oscairn.hardware, RFC 0004), kick::clap::HardwareAccess's calls on its context: owner is
 * the plugin's host, epoch its activation. */
typedef struct
{
    void* context;
    uint32_t (*count)(void* context);
    bool (*get)(void* context, uint32_t index, oscairn_hardware_accelerator_t* accelerator);
    bool (*supports)(void* context, uint32_t index, const char* operation);
    int32_t (*reserve)(void* context, const void* owner, uint32_t index, const oscairn_hardware_request_t* request, oscairn_hardware_lease_t* lease);
    void (*release)(void* context, const void* owner, uint32_t lease);
    void (*release_all)(void* context, const void* owner);
    int32_t (*submit)(void* context, const void* owner, uint32_t epoch, uint32_t lease, const oscairn_hardware_job_t* job);
    int32_t (*collect)(void* context, const void* owner, uint32_t epoch, uint32_t lease, oscairn_hardware_result_t* result);
} oscairn_clap_hardware;

/* What oscairn_clap_error says a failure was, as the C++ exception ClapHost throws for it. */
enum { OSCAIRN_CLAP_RUNTIME_ERROR = 1, OSCAIRN_CLAP_INVALID_ARGUMENT = 2, OSCAIRN_CLAP_LOGIC_ERROR = 3 };

/* kick::clap::Preset: kind 1 inside the plugin, 0 a file at location. */
typedef struct { const char* name; uint32_t kind; const char* location; const char* load_key; } oscairn_clap_preset;
/* kick::clap::AssetReference. */
typedef struct { const char* library; const char* path; const char* sha256; bool optional; } oscairn_clap_asset;
/* kick::clap::Port. */
typedef struct { uint32_t id; const char* name; uint32_t channels, flags; } oscairn_clap_port;
/* kick::clap::Parameter (Host.h says what each hint means). */
typedef struct
{
    uint32_t id;
    const char* name;
    const char* module;
    double minimum, maximum, default_value;
    uint32_t flags, widget, priority, range_high, group, role, view, field, index;
    const uint8_t (*algorithms)[11];
    uint32_t algorithm_count;
    const double* seconds;
    uint32_t second_count;
} oscairn_clap_parameter;
/* kick::clap::Descriptor's own fields; its lists come one by one. */
typedef struct
{
    const char* path;
    const char* id;
    const char* name;
    const char* vendor;
    const char* version;
    const char* description;
    bool preset_discovery;
} oscairn_clap_descriptor;
/* What oscairn_clap_describe tells: the descriptor first, then its features, presets and param-target lanes,
 * the audio ports (inputs, then outputs), the parameters, and the pages, tabs and value icons it declares
 * (kick::clap::Editor), each list in order. */
typedef struct
{
    void* context;
    void (*descriptor)(void* context, const oscairn_clap_descriptor* descriptor);
    void (*feature)(void* context, const char* feature);
    void (*preset)(void* context, const oscairn_clap_preset* preset);
    void (*lane)(void* context, uint32_t number, const char* name);
    void (*port)(void* context, bool input, const oscairn_clap_port* port);
    void (*parameter)(void* context, const oscairn_clap_parameter* parameter);
    void (*tab)(void* context, uint32_t id, uint32_t parent, const char* name);
    void (*editor)(void* context, uint32_t parameter, uint32_t tab, const uint8_t* icons, uint32_t icon_count);
} oscairn_clap_description;
typedef void (*oscairn_clap_text)(void* context, const char* text, size_t size);
/* Failures */
const char* rust_clap_error(int* kind);
/* Life: new does what loading a CLAP plugin in this process did (its library inspected, the plugin with id loaded,
 * its audio layout locked, its first service run); effect_context makes one from a loaded instance; free unloads. */
oscairn_clap_host* rust_clap_new(const char* path, const char* id, double rate, uint32_t frames, bool offline, uint64_t memory_room);
oscairn_clap_host* rust_clap_new_with_assets(const char* path, const char* id, double rate, uint32_t frames, bool offline, uint64_t memory_room,
                                             const oscairn_clap_assets* assets); /* copied; null: none */
oscairn_clap_host* rust_clap_effect_context(oscairn_clap_host* source);
void rust_clap_free(oscairn_clap_host* host);
/* Description: changes only when revision does (a rescan, a restart). */
uint64_t rust_clap_revision(const oscairn_clap_host* host);
void rust_clap_describe(const oscairn_clap_host* host, const oscairn_clap_description* to);
uint32_t rust_clap_note_input_ports(const oscairn_clap_host* host);
uint32_t rust_clap_note_output_ports(const oscairn_clap_host* host);
bool rust_clap_uses_clap_notes(const oscairn_clap_host* host, uint32_t port);
bool rust_clap_takes_sysex(const oscairn_clap_host* host);
bool rust_clap_emits_sysex(const oscairn_clap_host* host);
bool rust_clap_supports_state(const oscairn_clap_host* host);
bool rust_clap_supports_sound_snapshot(const oscairn_clap_host* host);
bool rust_clap_has_window(const oscairn_clap_host* host);
bool rust_clap_voice_budget(const oscairn_clap_host* host);
bool rust_clap_honors_volume(const oscairn_clap_host* host);
/* Control thread */
bool rust_clap_service(oscairn_clap_host* host);
bool rust_clap_reset(oscairn_clap_host* host);
bool rust_clap_reconfigure(oscairn_clap_host* host, double rate, uint32_t frames);
int rust_clap_effect_resources(const oscairn_clap_host* host, oscairn_effect_resources_t* resources);
int rust_clap_declared_memory(const oscairn_clap_host* host, oscairn_memory_t* memory);
void rust_clap_set_memory_room(oscairn_clap_host* host, uint64_t bytes);
void rust_clap_set_active_outputs(oscairn_clap_host* host, uint64_t ports);
void rust_clap_set_assets(oscairn_clap_host* host, const oscairn_clap_assets* assets); /* copied; null: none */
bool rust_clap_asset_dependencies(const oscairn_clap_host* host, void (*each)(void* context, const oscairn_clap_asset* asset), void* context);
bool rust_clap_has_item_choice(const oscairn_clap_host* host);
bool rust_clap_set_item(oscairn_clap_host* host, const char* picker, const char* type, const oscairn_item_t* item);
int rust_clap_get_item(const oscairn_clap_host* host, const char* picker, char id[65], char sha256[65]);
/* oscairn.widget-data (RFC 0051): 0 no such feed, 1 still `known` (null: none), 2 its values, at most OSCAIRN_WIDGET_DATA_MAX_LENGTH. */
int rust_clap_widget_feed(const oscairn_clap_host* host, const char* name, const uint32_t* known, uint32_t* revision, float* values, uint32_t* count);
bool rust_clap_show_window(oscairn_clap_host* host, bool show, const char* title);
bool rust_clap_presets(oscairn_clap_host* host, void (*each)(void* context, const oscairn_clap_preset* preset), void* context);
bool rust_clap_load_preset(oscairn_clap_host* host, const oscairn_clap_preset* preset);
/* State, in the directories ClapHost's saveState and saveSound write (StateFiles.h): a new one to save to. */
bool rust_clap_save_state(oscairn_clap_host* host, const char* directory);
bool rust_clap_load_state(oscairn_clap_host* host, const char* directory);
/* Parameters */
double rust_clap_parameter_value(const oscairn_clap_host* host, uint32_t id);
bool rust_clap_parameter_text(const oscairn_clap_host* host, uint32_t id, double value, oscairn_clap_text text, void* context);
bool rust_clap_set_parameter(oscairn_clap_host* host, uint32_t id, double value);
bool rust_clap_parameter_gesture(oscairn_clap_host* host, uint32_t id, bool begin);
uint64_t rust_clap_parameter_reports(const oscairn_clap_host* host);
uint64_t rust_clap_value_rescans(const oscairn_clap_host* host); /* values read again with no output events */
bool rust_clap_send_event(oscairn_clap_host* host, const oscairn_clap_event* event);
bool rust_clap_pop_output(oscairn_clap_host* host, oscairn_clap_event* event);
uint64_t rust_clap_output_event_drops(const oscairn_clap_host* host);
void rust_clap_statistics(const oscairn_clap_host* host, oscairn_clap_statistics* statistics);
/* Native sounds (oscairn.sound-contexts, sound-snapshots), control thread */
uint32_t rust_clap_sound_context_capacity(const oscairn_clap_host* host);
bool rust_clap_sound_contexts(const oscairn_clap_host* host, void (*each)(void* context, const oscairn_sound_context_info_t* info), void* context);
bool rust_clap_prepare_sound(oscairn_clap_host* host, const char* name, const oscairn_sound_parameter_t* parameters, uint32_t count,
                           const char* patch, const char* library, const char* directory, uint32_t* id);
bool rust_clap_prepare_preset(oscairn_clap_host* host, const char* name, const oscairn_clap_preset* preset, uint32_t* id);
int rust_clap_select_sound(oscairn_clap_host* host, uint32_t id, int16_t channel);
int rust_clap_discard_sound(oscairn_clap_host* host, uint32_t id);
bool rust_clap_prepares_snapshots(const oscairn_clap_host* host);
bool rust_clap_prepare_snapshot(oscairn_clap_host* host, const char* directory, uint32_t ids[16]);
bool rust_clap_saves_sounds(const oscairn_clap_host* host);
bool rust_clap_save_sound(oscairn_clap_host* host, uint32_t id, const char* directory);
bool rust_clap_sound_values(const oscairn_clap_host* host, uint32_t id, void (*each)(void* context, const oscairn_sound_parameter_t* value), void* context);
bool rust_clap_rings_out(const oscairn_clap_host* host);
uint32_t rust_clap_wants_events(const oscairn_clap_host* host);
int rust_clap_choke_retiring(oscairn_clap_host* host);
/* Audio thread */
bool rust_clap_process(oscairn_clap_host* host, const float* const* inputs, uint32_t ni, float* const* outputs, uint32_t no, uint32_t frames,
                     const oscairn_clap_event* events, uint32_t count, const clap_event_transport_t* transport);
const oscairn_clap_event* rust_clap_output_events(const oscairn_clap_host* host, uint32_t* count);
void rust_clap_panic(oscairn_clap_host* host);
bool rust_clap_asleep(const oscairn_clap_host* host);
bool rust_clap_restful(const oscairn_clap_host* host);
void rust_clap_rested(oscairn_clap_host* host, uint32_t frames, uint32_t blocks);
void rust_clap_mirror_wake(oscairn_clap_host* host, oscairn_clap_wake* mirror);
bool rust_clap_was_reset(const oscairn_clap_host* host);
void rust_clap_set_voice_limits(oscairn_clap_host* host, uint32_t limit, const oscairn_voice_budget_context_t* contexts, uint32_t count);
uint32_t rust_clap_voice_report(const oscairn_clap_host* host, double* cost, const oscairn_voice_budget_note_t** notes, uint32_t* count);
uint32_t rust_clap_importance_report(const oscairn_clap_host* host, const oscairn_voice_budget_importance_t** lists);

/* new: null when it cannot load, saying why. sound_contexts, sound_values, asset_dependencies, presets: false only
 * when they fail; nothing given then. int returns: 1 true, 0 false, -1 failed. prepare_snapshot: what saveSnapshot
 * wrote for a native engine, prepared beside the playing sounds, the sound each MIDI channel selects into ids.
 * save_sound: one sound as such a snapshot. parameter_text: the text, given once. */

/* Discovery (core/clap-host/rust/src/discovery.rs; Discovery.h's functions over these): a scan arrives as the scan wire
 * format's bytes (encodeScan's), given once to out; paths one by one. Timeouts in milliseconds; canceled may be null. */
void rust_clap_inspect(const char* binary, bool presets, const oscairn_clap_assets* assets, oscairn_clap_text out, void* context);
void rust_clap_scan(const char* const* roots, uint32_t count, const char* helper, uint32_t timeout, const oscairn_clap_flag* canceled,
                    const char* extension, uint32_t preset_timeout, oscairn_clap_text out, void* context);
/* out: the wire bytes when true, the reason when false. */
bool rust_clap_index_presets_with_helper(const char* helper, const char* binary, uint32_t timeout, oscairn_clap_text out, void* context);
void rust_clap_index_presets(const clap_plugin_entry_t* entry, const char* const* ids, uint32_t count, uint32_t budget, const oscairn_clap_assets* assets,
                             void (*preset)(void* context, const char* id, const oscairn_clap_preset* preset),
                             void (*problem)(void* context, const char* text), void* context);
/* runIsolated: its outcome (IsolatedRun::Outcome); its output, then its stderr's tail, given to the two callbacks. */
int rust_clap_run_isolated(const char* const* arguments, uint32_t count, uint32_t timeout, size_t max_output, const oscairn_clap_flag* canceled,
                           uint64_t memory_limit, uint64_t (*memory_of)(long pid), oscairn_clap_text output, oscairn_clap_text errors, void* context);
void rust_clap_search_paths(oscairn_clap_text each, void* context);
void rust_clap_find_binaries(const char* const* roots, uint32_t count, const char* extension, oscairn_clap_text each, void* context);
void rust_clap_watch_parent_pipe(void);
/* confineHelper, on Windows only: the calling helper in a Job Object of its own, `memory` bytes per process; false: not done. */
bool rust_clap_confine_helper(uint64_t memory);
bool rust_clap_drop_root(void); /* false: it must end, why on stderr */

/* What the process gives every host (core/clap-host/rust/src/services.rs), each set once, before any plugin loads: its
 * accelerators (null: none; the table kept until after the last plugin is unloaded), and the observer told of each
 * activation with what the plugin declared (null: nothing), which returns null to go on, else why it is refused. */
void rust_clap_set_hardware(const oscairn_clap_hardware* hardware);
void rust_clap_observe_activations(const char* (*activating)(void* context, const oscairn_memory_t* declared), void* context);

/* kick::clap::runWindowEvents (core/clap-host/rust/src/window.rs). */
bool rust_clap_run_window_events(int descriptor, int milliseconds);

#ifdef __cplusplus
}
/* A C++ AssetResolver as the table (plugin_host.cpp): Host.cpp's oscairn.assets calls past their thread and argument
 * checks, the resolver's answers in the plugin's buffers. The resolver outlives every host given it. */
oscairn_clap_assets oscairn_clap_assets_of(kick::clap::AssetResolver* assets);
#endif
