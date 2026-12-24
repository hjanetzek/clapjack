// Copyright 2007-2025 David Robillard <d@drobilla.net>
// SPDX-License-Identifier: ISC

#include "backend.h"

#include "automation.h"
#include "clap_notes.h"
#include "tpi.h"

#include "comm.h"
#include "jack_impl.h"
#include "jalv_config.h"
#include "log.h"
#include "lv2_evbuf.h"
#include "process.h"
#include "process_setup.h"
#include "settings.h"
#include "string_utils.h"
#include "types.h"
#include "urids.h"

#include <lilv/lilv.h>
#include <lv2/atom/atom.h>
#include <lv2/atom/forge.h>
#include <lv2/urid/urid.h>
#include <zix/ring.h>
#include <zix/sem.h>

#include <jack/jack.h>
#include <jack/midiport.h>
#include <jack/transport.h>
#include <jack/types.h>

#if USE_JACK_METADATA
#  include <jack/metadata.h>
#  include <stdio.h>
#endif

#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <ctype.h>
#include <string.h>

#ifdef __clang__
#  define REALTIME __attribute__((annotate("realtime")))
#else
#  define REALTIME
#endif

typedef struct {
  jack_position_t        pos;
  jack_transport_state_t state;
  uint64_t               pos_buf[64];
  bool                   changed;
} TransportData;

/// Maximum supported latency in frames (at most 2^24 so all integers work)
static const float max_latency = 16777216.0f;

/// Jack buffer size callback
static int
buffer_size_cb(const jack_nframes_t nframes, void* const data)
{
  JalvBackend* const  backend  = (JalvBackend*)data;
  JalvSettings* const settings = backend->settings;
  JalvProcess* const  proc     = backend->process;

  settings->min_block_length = settings->max_block_length = nframes;
#if USE_JACK_PORT_TYPE_GET_BUFFER_SIZE
  settings->midi_buf_size =
    jack_port_type_get_buffer_size(backend->client, JACK_DEFAULT_MIDI_TYPE);
#endif
  if (proc->run_state == JALV_RUNNING) {
    if (!proc->clap) { // clapjack: a CLAP plugin keeps the block length it was made for
      jalv_process_activate(proc, backend->urids, proc->instance, settings);
    }
  }
  return 0;
}

/// Jack shutdown callback
static void
shutdown_cb(void* const data)
{
  JalvBackend* const backend = (JalvBackend*)data;
  zix_sem_post(backend->done);
}

static void
forge_position(LV2_Atom_Forge* const        forge,
               const JalvURIDs* const       urids,
               const jack_transport_state_t state,
               const jack_position_t        pos)
{
  LV2_Atom_Forge_Frame frame;
  lv2_atom_forge_object(forge, &frame, 0, urids->time_Position);
  lv2_atom_forge_key(forge, urids->time_frame);
  lv2_atom_forge_long(forge, pos.frame);
  lv2_atom_forge_key(forge, urids->time_speed);
  lv2_atom_forge_float(forge, (state == JackTransportRolling) ? 1.0 : 0.0);
  if ((pos.valid & JackPositionBBT)) {
    lv2_atom_forge_key(forge, urids->time_barBeat);
    lv2_atom_forge_float(forge, pos.beat - 1 + (pos.tick / pos.ticks_per_beat));
    lv2_atom_forge_key(forge, urids->time_bar);
    lv2_atom_forge_long(forge, pos.bar - 1);
    lv2_atom_forge_key(forge, urids->time_beatUnit);
    lv2_atom_forge_int(forge, pos.beat_type);
    lv2_atom_forge_key(forge, urids->time_beatsPerBar);
    lv2_atom_forge_float(forge, pos.beats_per_bar);
    lv2_atom_forge_key(forge, urids->time_beatsPerMinute);
    lv2_atom_forge_float(forge, pos.beats_per_minute);
  }
  lv2_atom_forge_pop(forge, &frame);
}

/// Silence the outputs (paused)
static REALTIME void
silence_outputs(JalvProcess* const proc, const jack_nframes_t nframes)
{
  for (uint32_t p = 0U; p < proc->num_ports; ++p) {
    const JalvProcessPort* const port  = &proc->ports[p];
    jack_port_t* const           jport = (jack_port_t*)proc->ports[p].sys_port;
    if (jport && port->flow == FLOW_OUTPUT) {
      void* const buf = jack_port_get_buffer(jport, nframes);
      if (port->type == TYPE_EVENT) {
        jack_midi_clear_buffer(buf);
      } else {
        memset(buf, '\0', nframes * sizeof(float));
      }
    }
  }
}

static int
process_silent(JalvProcess* const proc, const jack_nframes_t nframes)
{
  silence_outputs(proc, nframes);
  return jalv_bypass(proc, nframes);
}

static void
process_transport(JalvPosition* const    transport,
                  TransportData* const   data,
                  LV2_Atom_Forge* const  forge,
                  const JalvURIDs* const urids,
                  jack_client_t* const   client,
                  const jack_nframes_t   nframes)
{
  data->state   = jack_transport_query(client, &data->pos);
  data->changed = false;

  // Get transport state and position
  jack_position_t              pos     = {0U};
  const jack_transport_state_t state   = jack_transport_query(client, &pos);
  const bool                   rolling = state == JackTransportRolling;
  const bool                   has_bbt = (pos.valid & JackPositionBBT);

  // If transport state is not as expected, then something has changed
  data->changed =
    (rolling != transport->rolling || pos.frame != transport->position ||
     (has_bbt && pos.beats_per_minute != transport->bpm));

  // Update transport state to expected values for next cycle
  transport->position = rolling ? pos.frame + nframes : pos.frame;
  transport->bpm      = has_bbt ? pos.beats_per_minute : transport->bpm;
  transport->rolling  = rolling;

  if (data->changed) {
    // Build an LV2 position object to report change to plugin
    lv2_atom_forge_set_buffer(
      forge, (uint8_t*)data->pos_buf, sizeof(data->pos_buf));
    forge_position(forge, urids, state, pos);
  }
}

// Prepare a port before running the plugin for a block
/// The automation's patch:Set events of this cycle (process thread)
typedef struct {
  const JalvAutomationEvent* events;
  uint32_t                   n;
} AutomationEvents;

static void
pre_process_port(JalvProcess* const         proc,
                 const AutomationEvents*    aut,
                 const JalvURIDs* const     urids,
                 const TransportData* const xport,
                 JalvProcessPort* const     port,
                 const uint32_t             index,
                 const jack_nframes_t       nframes)
{
  if (port->sys_port && (port->type == TYPE_AUDIO || port->type == TYPE_CV)) {
    // Connect plugin port directly to Jack port buffer
    lilv_instance_connect_port(
      proc->instance, index, jack_port_get_buffer(port->sys_port, nframes));
  } else if (port->type == TYPE_EVENT && port->flow == FLOW_INPUT) {
    LV2_Evbuf_Iterator iter = lv2_evbuf_begin(port->evbuf);

    if (port->supports_pos && xport->changed) {
      // Write new transport position
      LV2_Atom* const pos = (LV2_Atom*)xport->pos_buf;
      lv2_evbuf_write(&iter, 0, 0, pos->type, pos->size, LV2_ATOM_BODY(pos));
    }

    // Automation events go to the control input, in time order with the MIDI events
    const bool aut_port = index == proc->control_in && aut->n;
    uint32_t   aut_i    = 0U;
    uint8_t    aut_buf[JALV_AUTOMATION_ATOM_SIZE];

    if (port->sys_port) {
      // Write Jack MIDI input
      void* buf = jack_port_get_buffer(port->sys_port, nframes);
      for (uint32_t i = 0; i < jack_midi_get_event_count(buf); ++i) {
        jack_midi_event_t ev;
        jack_midi_event_get(&ev, buf, i);
        for (; aut_port && aut_i < aut->n && aut->events[aut_i].frame <= ev.time;
             ++aut_i) {
          const LV2_Atom* const a =
            jalv_automation_forge(proc, &aut->events[aut_i], aut_buf);
          if (a) {
            lv2_evbuf_write(&iter, aut->events[aut_i].frame, 0, a->type, a->size,
                            LV2_ATOM_BODY_CONST(a));
          }
        }
        lv2_evbuf_write(
          &iter, ev.time, 0, urids->midi_MidiEvent, ev.size, ev.buffer);
      }
    }

    for (; aut_port && aut_i < aut->n; ++aut_i) {
      const LV2_Atom* const a =
        jalv_automation_forge(proc, &aut->events[aut_i], aut_buf);
      if (a) {
        lv2_evbuf_write(&iter, aut->events[aut_i].frame, 0, a->type, a->size,
                        LV2_ATOM_BODY_CONST(a));
      }
    }
  } else if (port->type == TYPE_EVENT) {
    // Clear event output for plugin to write to
    lv2_evbuf_reset(port->evbuf, false);
  } else if (port->is_bpm && xport->changed &&
             (xport->pos.valid & JackPositionBBT)) {
    // Set BPM control port to new tempo and notify the UI
    proc->controls_buf[index] = proc->transport.bpm;
    jalv_write_control(proc->plugin_to_ui, index, proc->transport.bpm);
  }
}

// Process port output after running the plugin for a block
static void
post_process_output_port(JalvProcess* const     proc,
                         const JalvURIDs* const urids,
                         JalvProcessPort* const port,
                         const uint32_t         index,
                         const jack_nframes_t   nframes,
                         const bool             send_updates)
{
  assert(port->flow == FLOW_OUTPUT);

  if (port->type == TYPE_CONTROL && port->reports_latency) {
    // Get the latency in frames from the control output truncated to integer
    const float    value = proc->controls_buf[index];
    const uint32_t frames =
      (value >= 0.0f && value <= max_latency) ? (uint32_t)value : 0U;

    if (proc->plugin_latency != frames) {
      // Update the cached value and notify the UI if the latency changed
      proc->plugin_latency = frames;

      const JalvLatencyChange body   = {frames};
      const JalvMessageHeader header = {LATENCY_CHANGE, sizeof(body)};
      jalv_write_split_message(
        proc->plugin_to_ui, &header, sizeof(header), &body, sizeof(body));
    }
  } else if (port->type == TYPE_EVENT) {
    void* buf = NULL;
    if (port->sys_port) {
      buf = jack_port_get_buffer(port->sys_port, nframes);
      jack_midi_clear_buffer(buf);
    }

    for (LV2_Evbuf_Iterator i = lv2_evbuf_begin(port->evbuf);
         lv2_evbuf_is_valid(i);
         i = lv2_evbuf_next(i)) {
      // Get event from LV2 buffer
      uint32_t frames    = 0;
      uint32_t subframes = 0;
      LV2_URID type      = 0;
      uint32_t size      = 0;
      void*    body      = NULL;
      lv2_evbuf_get(i, &frames, &subframes, &type, &size, &body);

      if (buf && type == urids->midi_MidiEvent) {
        // Write MIDI event to Jack output
        jack_midi_event_write(buf, frames, body, size);
      }

      // Forward event to UI (MIDI only to a plugin UI: without one nobody
      // reads it, and a MIDI-heavy plugin would fill the ring); the echoes of
      // automated values marked as such
      if (type != urids->midi_MidiEvent ||
          __atomic_load_n(&proc->ui_wants_midi, __ATOMIC_RELAXED)) {
        jalv_automation_write_event(proc, index, size, type, body);
      }
    }
  } else if (send_updates && port->type == TYPE_CONTROL) {
    jalv_write_control(proc->plugin_to_ui, index, proc->controls_buf[index]);
  }
}

/// Timed automation: run the records due in this cycle (process thread)
REALTIME static AutomationEvents
run_automation(JalvBackend* const backend, JalvProcess* const proc, const jack_nframes_t nframes)
{
  AutomationEvents aut = {NULL, 0U};
  if (__atomic_load_n(&proc->automation, __ATOMIC_ACQUIRE)) {
    jack_client_t* const client  = backend->client;
    jack_nframes_t       f0      = 0;
    jack_time_t          t0_jack = 0;
    jack_time_t          t1_jack = 0;
    float                period  = 0.0f;
    // MONOTONIC - JACK clock, read together: JACK's clock is MONOTONIC_RAW with jackd2
    const int64_t     mono_now = jalv_monotonic_us();
    const jack_time_t jack_now = jack_get_time();
    if (jack_get_cycle_times(client, &f0, &t0_jack, &t1_jack, &period)) {
      // No cycle times (old JACK): the cycle start from the frames since it
      f0      = jack_last_frame_time(client);
      t0_jack = jack_now - (jack_time_t)((double)jack_frames_since_cycle_start(client) *
                                         1e6 / backend->settings->sample_rate);
    }
    jalv_automation_run(proc, f0, tpi_jack_to_mono(t0_jack, mono_now, jack_now), nframes);
    aut.events = jalv_automation_events(proc, &aut.n);
  }
  return aut;
}

/// clapjack: the transport as a CLAP plugin gets it, at the cycle's start
static ClapjackTransport
clap_transport(const TransportData* const data, const float rate, const float bpm)
{
  const jack_position_t* const pos = &data->pos;
  ClapjackTransport            t   = {0};
  t.valid                          = true;
  t.playing                        = data->state == JackTransportRolling;
  if (pos->valid & JackPositionBBT) {
    t.tempo       = pos->beats_per_minute;
    t.numerator   = (uint16_t)pos->beats_per_bar;
    t.denominator = (uint16_t)pos->beat_type;
    t.bar         = pos->bar - 1;
    t.bar_start   = (double)(pos->bar - 1) * pos->beats_per_bar;
    t.beat        = t.bar_start + (double)(pos->beat - 1) +
             (pos->ticks_per_beat > 0.0 ? pos->tick / pos->ticks_per_beat : 0.0);
  } else {
    t.tempo = bpm;
    t.beat  = rate > 0.0f ? (double)pos->frame / rate * bpm / 60.0 : 0.0;
  }
  return t;
}

REALTIME static void
process_bypass(JalvProcess* proc, int bypass, jack_nframes_t nframes);

/// clapjack: run the CLAP plugin for a cycle: JACK's audio and MIDI in, its audio and MIDI out
REALTIME static void
process_clap(JalvBackend* const         backend,
             JalvProcess* const         proc,
             const TransportData* const xport,
             const jack_nframes_t       nframes)
{
  JalvClap* const clap = proc->clap;
  for (uint32_t c = 0U; c < clap->n_inputs; ++c) {
    clap->inputs[c] = (const float*)jack_port_get_buffer(
      proc->ports[clap->input_port[c]].sys_port, nframes);
  }
  for (uint32_t c = 0U; c < clap->n_outputs; ++c) {
    clap->outputs[c] = (float*)jack_port_get_buffer(
      proc->ports[clap->output_port[c]].sys_port, nframes);
  }

  // MIDI in, short messages at their frames
  uint32_t n = 0U;
  if (clap->midi_in != UINT32_MAX && proc->ports[clap->midi_in].sys_port) {
    void* const    buf   = jack_port_get_buffer(proc->ports[clap->midi_in].sys_port, nframes);
    const uint32_t count = jack_midi_get_event_count(buf);
    for (uint32_t i = 0U; i < count && n < JALV_CLAP_MAX_EVENTS; ++i) {
      jack_midi_event_t ev;
      if (jack_midi_event_get(&ev, buf, i) || ev.size < 1U || ev.size > 3U) {
        continue; // SysEx: not yet
      }
      ClapjackEvent* const e = &clap->events[n++];
      memset(e, 0, sizeof(*e));
      e->frame = ev.time;
      e->kind  = CLAPJACK_MIDI;
      e->size  = (uint32_t)ev.size;
      memcpy(e->data, ev.buffer, ev.size);
    }
  }

  // The note ring's notes due in this cycle, under their ids (before JACK MIDI's events of their frame)
  n = jalv_clap_notes_read(
    clap->notes, jack_last_frame_time(backend->client), nframes, clap->events, n, JALV_CLAP_MAX_EVENTS);

  // Timed automation: its parameter values at their frames, merged with the MIDI by frame
  const AutomationEvents aut = run_automation(backend, proc, nframes);
  for (uint32_t i = 0U; i < aut.n && n < JALV_CLAP_MAX_EVENTS; ++i) {
    const JalvAutomationEvent* const a = &aut.events[i];
    if (a->control >= clap->n_params) {
      continue;
    }
    ClapjackEvent e = {0};
    e.frame         = a->frame < nframes ? a->frame : nframes - 1U;
    e.kind          = a->mod ? CLAPJACK_PARAM_MOD : CLAPJACK_PARAM_VALUE;
    e.id            = clap->param_id[a->control];
    e.value         = (double)a->value;
    uint32_t j      = n++;
    for (; j > 0U && clap->events[j - 1U].frame > e.frame; --j) {
      clap->events[j] = clap->events[j - 1U];
    }
    clap->events[j] = e;
  }

  const ClapjackTransport t =
    clap_transport(xport, backend->settings->sample_rate, proc->transport.bpm);

  // Run it, unless bypassed (then its outputs are the inputs, crossfaded)
  const int bypass = __atomic_load_n(&proc->bypass, __ATOMIC_ACQUIRE);
  bool      ran    = false;
  if (bypass == JALV_BYPASS_ON) {
    jalv_automation_bypassed(proc); // its values are lost: again afterwards
  } else {
    ran = clapjack_process(clap->plugin,
                           clap->inputs,
                           clap->n_inputs,
                           clap->outputs,
                           clap->n_outputs,
                           nframes,
                           clap->events,
                           n,
                           &t);
    if (!ran) {
      for (uint32_t c = 0U; c < clap->n_outputs; ++c) {
        memset(clap->outputs[c], 0, sizeof(float) * nframes);
      }
    }
  }
  if (bypass != JALV_BYPASS_OFF) {
    process_bypass(proc, bypass, nframes);
  }

  // MIDI out, in time order
  if (clap->midi_out != UINT32_MAX && proc->ports[clap->midi_out].sys_port) {
    void* const buf = jack_port_get_buffer(proc->ports[clap->midi_out].sys_port, nframes);
    jack_midi_clear_buffer(buf);
    const uint32_t m =
      ran ? clapjack_output_events(clap->plugin, clap->out_events, JALV_CLAP_MAX_EVENTS) : 0U;
    jack_nframes_t last = 0U;
    for (uint32_t i = 0U; i < m; ++i) {
      const ClapjackEvent* const e = &clap->out_events[i];
      if (e->kind != CLAPJACK_MIDI || !e->size) {
        continue;
      }
      jack_nframes_t frame = e->frame < nframes ? e->frame : nframes - 1U;
      frame                = frame < last ? last : frame;
      last                 = frame;
      jack_midi_event_write(buf, frame, e->data, e->size);
    }
  }
}

/// Jack process callback
/// Size of the ring for the events the UI sends while bypassed (soft bypass)
#define BYPASS_DEFERRED_SIZE 65536U

/// While bypassed (the plugin doesn't run): apply the control port changes and
/// run state changes from the UI ring as jalv_run() would, and keep the events
/// for the plugin (property sets, the patch:Get after a state restore) until it
/// runs again, instead of consuming them into input buffers that are reset
static REALTIME void
bypass_apply_ui_events(JalvProcess* const proc, ZixRing* const deferred)
{
  ZixRing* const    ring   = proc->ui_to_plugin;
  JalvMessageHeader header = {NO_MESSAGE, 0U};
  const size_t      space  = zix_ring_read_space(ring);
  for (size_t i = 0; i < space; i += sizeof(header) + header.size) {
    if (zix_ring_read(ring, &header, sizeof(header)) != sizeof(header) ||
        header.size > proc->process_msg_size) {
      return;
    }

    void* const body = proc->process_msg;
    if (zix_ring_read(ring, body, header.size) != header.size) {
      return;
    }

    if (header.type == CONTROL_PORT_CHANGE) {
      const JalvControlChange* const msg = (const JalvControlChange*)body;
      if (msg->port_index < proc->num_ports) {
        proc->controls_buf[msg->port_index] = msg->value;
      }
    } else if (header.type == RUN_STATE_CHANGE) {
      const JalvRunStateChange* const msg = (const JalvRunStateChange*)body;
      proc->run_state                     = msg->state;
      if (msg->state == JALV_PAUSED) {
        zix_sem_post(&proc->paused);
      }
    } else if (deferred && zix_ring_write_space(deferred) >=
                             sizeof(header) + header.size) {
      // EVENT_TRANSFER, STATE_REQUEST: for when the plugin runs again (if the
      // ring is full, the event is lost as before)
      jalv_write_split_message(deferred, &header, sizeof(header), body, header.size);
    }
  }
}

/// After a bypass: the kept events into the plugin's input buffers (at the end
/// of the cycle, as jalv_run() writes the UI's events), before the new ones
static REALTIME void
bypass_deliver_deferred(JalvProcess* const proc,
                        ZixRing* const     deferred,
                        const uint32_t     nframes)
{
  JalvMessageHeader header = {NO_MESSAGE, 0U};
  while (zix_ring_read(deferred, &header, sizeof(header)) == sizeof(header)) {
    void* const body = proc->process_msg;
    if (header.size > proc->process_msg_size ||
        zix_ring_read(deferred, body, header.size) != header.size) {
      zix_ring_reset(deferred);
      return;
    }

    if (header.type == EVENT_TRANSFER) {
      const JalvEventTransfer* const msg = (const JalvEventTransfer*)body;
      if (msg->port_index < proc->num_ports && proc->ports[msg->port_index].evbuf) {
        LV2_Evbuf_Iterator e = lv2_evbuf_end(proc->ports[msg->port_index].evbuf);
        lv2_evbuf_write(&e,
                        nframes,
                        0U,
                        msg->atom.type,
                        msg->atom.size,
                        LV2_ATOM_BODY_CONST(&msg->atom));
      }
    } else if (header.type == STATE_REQUEST && proc->control_in != UINT32_MAX) {
      LV2_Evbuf_Iterator e = lv2_evbuf_end(proc->ports[proc->control_in].evbuf);
      lv2_evbuf_write(&e,
                      nframes,
                      0U,
                      proc->get_msg.atom.type,
                      proc->get_msg.atom.size,
                      &proc->get_msg.body);
    }
  }
}

/// Soft bypass: copy or crossfade the paired inputs to the audio outputs
static REALTIME void
process_bypass(JalvProcess* const proc, const int bypass, const jack_nframes_t nframes)
{
  for (uint32_t p = 0U; p < proc->num_ports; ++p) {
    const JalvProcessPort* const port = &proc->ports[p];
    if (port->type != TYPE_AUDIO || port->flow != FLOW_OUTPUT || !port->sys_port) {
      continue;
    }

    float* const out = (float*)jack_port_get_buffer(port->sys_port, nframes);
    if (!port->bypass_port) {
      if (bypass == JALV_BYPASS_ON) {
        memset(out, 0, nframes * sizeof(float)); // Not run: no garbage
      }
      continue;
    }

    const float* const in =
      (const float*)jack_port_get_buffer(port->bypass_port, nframes);
    if (bypass == JALV_BYPASS_ON) {
      memcpy(out, in, nframes * sizeof(float));
    } else {
      // From the plugin's output to the input (FADE_IN), or back (FADE_OUT)
      for (uint32_t i = 0U; i < nframes; ++i) {
        const float x = (float)i / (float)nframes;
        const float g = bypass == JALV_BYPASS_FADE_IN ? x : 1.0f - x;
        out[i]        = out[i] * (1.0f - g) + in[i] * g;
      }
    }
  }

  // A crossfade takes one block
  int expected = JALV_BYPASS_FADE_IN;
  if (!__atomic_compare_exchange_n(&proc->bypass, &expected, JALV_BYPASS_ON, false,
                                   __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) {
    expected = JALV_BYPASS_FADE_OUT;
    __atomic_compare_exchange_n(&proc->bypass, &expected, JALV_BYPASS_OFF, false,
                                __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE);
  }
}

static REALTIME int
process_cb(const jack_nframes_t nframes, void* const data)
{
  JalvBackend* const     backend = (JalvBackend*)data;
  const JalvURIDs* const urids   = backend->urids;
  JalvProcess* const     proc    = backend->process;
  TransportData          xport   = {{0U}, JackTransportStopped, {0U}, false};

  // If execution is paused, emit silence and return (soft-bypassed: keeping the
  // events from the UI for when the plugin runs again, e.g. the state request
  // after a restore)
  if (proc->run_state == JALV_PAUSED) {
    if (__atomic_load_n(&proc->bypass, __ATOMIC_ACQUIRE) == JALV_BYPASS_ON) {
      silence_outputs(proc, nframes);
      bypass_apply_ui_events(proc, backend->bypass_deferred);
      return 0;
    }
    return process_silent(proc, nframes);
  }

  // Process and update transport data
  process_transport(
    &proc->transport, &xport, &proc->forge, urids, backend->client, nframes);

  // clapjack: a CLAP plugin runs on the JACK buffers directly
  if (proc->clap) {
    process_clap(backend, proc, &xport, nframes);
    return 0;
  }

  // Timed automation: the records due in this cycle (control port values, and the
  // properties' patch:Set events merged into the control input)
  const AutomationEvents aut = run_automation(backend, proc, nframes);

  // Prepare ports
  for (uint32_t p = 0; p < proc->num_ports; ++p) {
    pre_process_port(proc, &aut, urids, &xport, &proc->ports[p], p, nframes);
  }

  // Run plugin for this cycle, unless bypassed
  const int bypass = __atomic_load_n(&proc->bypass, __ATOMIC_ACQUIRE);
  JalvProcessStatus pst = JALV_PROCESS_SUCCESS;
  if (bypass == JALV_BYPASS_ON) {
    bypass_apply_ui_events(proc, backend->bypass_deferred);
    jalv_automation_bypassed(proc); // its patch:Sets are lost: again afterwards
  } else {
    if (backend->bypass_deferred && zix_ring_read_space(backend->bypass_deferred)) {
      bypass_deliver_deferred(proc, backend->bypass_deferred, nframes);
    }
    pst = jalv_run(proc, nframes);
  }

  if (bypass != JALV_BYPASS_OFF) {
    process_bypass(proc, bypass, nframes);
  }

  // Automated control ports follow in the UI
  if (pst == JALV_PROCESS_SEND_UPDATES) {
    jalv_automation_update_ui(proc);
  }

  // Finish ports
  for (uint32_t p = 0; p < proc->num_ports; ++p) {
    JalvProcessPort* const port = &proc->ports[p];
    if (port->flow == FLOW_INPUT && port->type == TYPE_EVENT) {
      lv2_evbuf_reset(port->evbuf, true);
    } else if (port->flow == FLOW_OUTPUT) {
      post_process_output_port(
        proc, urids, port, p, nframes, pst == JALV_PROCESS_SEND_UPDATES);
    }
  }

  return 0;
}

/// Jack latency callback
static void
latency_cb(const jack_latency_callback_mode_t mode, void* const data)
{
  // Calculate latency assuming all ports depend on each other

  const JalvBackend* const backend = (JalvBackend*)data;
  const JalvProcess* const proc    = backend->process;
  const PortFlow           flow =
    ((mode == JackCaptureLatency) ? FLOW_INPUT : FLOW_OUTPUT);

  // First calculate the min/max latency of all feeding ports
  uint32_t             ports_found = 0;
  jack_latency_range_t range       = {UINT32_MAX, 0};
  for (uint32_t p = 0; p < proc->num_ports; ++p) {
    JalvProcessPort* const port = &proc->ports[p];
    if (port->sys_port && port->flow == flow) {
      jack_latency_range_t r;
      jack_port_get_latency_range(port->sys_port, mode, &r);
      if (r.min < range.min) {
        range.min = r.min;
      }
      if (r.max > range.max) {
        range.max = r.max;
      }
      ++ports_found;
    }
  }

  if (ports_found == 0) {
    range.min = 0;
  }

  // Add the plugin's own latency
  range.min += proc->plugin_latency;
  range.max += proc->plugin_latency;

  // Tell Jack about it: on the ports of the other direction (capture latency: the
  // outputs', from the inputs'; playback latency: the inputs', from the outputs'), as
  // JACK's latency callback asks. Set on the same ports, the plugin's latency never
  // reached the ports downstream of it.
  for (uint32_t p = 0; p < proc->num_ports; ++p) {
    const JalvProcessPort* const port = &proc->ports[p];
    if (port->sys_port && port->flow != flow && port->flow != FLOW_UNKNOWN) {
      jack_port_set_latency_range(port->sys_port, mode, &range);
    }
  }
}

static jack_client_t*
create_client(const char* const name, const bool exact_name)
{
  char* const jack_name = jalv_strdup(name);

  // Truncate client name to suit JACK if necessary
  if (strlen(jack_name) >= (unsigned)jack_client_name_size() - 1) {
    jack_name[jack_client_name_size() - 1] = '\0';
  }

  // Connect to JACK
  jack_client_t* const client = jack_client_open(
    jack_name, (exact_name ? JackUseExactName : JackNullOption), NULL);

  free(jack_name);

  return client;
}

JalvBackend*
jalv_backend_allocate(void)
{
  return (JalvBackend*)calloc(1, sizeof(JalvBackend));
}

void
jalv_backend_free(JalvBackend* const backend)
{
  if (backend) {
    zix_ring_free(backend->bypass_deferred);
  }
  free(backend);
}

int
jalv_backend_open(JalvBackend* const     backend,
                  const JalvLog* const   log,
                  const JalvURIDs* const urids,
                  JalvSettings* const    settings,
                  JalvProcess* const     process,
                  ZixSem* const          done,
                  const char* const      name,
                  const bool             exact_name)
{
  jack_client_t* const client =
    backend->client ? backend->client : create_client(name, exact_name);

  if (!client) {
    return 1;
  }

  jalv_log(log, JALV_LOG_INFO, "JACK name: %s", jack_get_client_name(client));

  // Set audio engine properties
  settings->sample_rate      = (float)jack_get_sample_rate(client);
  settings->min_block_length = jack_get_buffer_size(client);
  settings->max_block_length = settings->min_block_length;
  settings->midi_buf_size    = 4096;
#if USE_JACK_PORT_TYPE_GET_BUFFER_SIZE
  settings->midi_buf_size =
    jack_port_type_get_buffer_size(client, JACK_DEFAULT_MIDI_TYPE);
#endif

  // Set JACK callbacks
  void* const arg = (void*)backend;
  jack_set_process_callback(client, &process_cb, arg);
  jack_set_buffer_size_callback(client, &buffer_size_cb, arg);
  jack_on_shutdown(client, &shutdown_cb, arg);
  jack_set_latency_callback(client, &latency_cb, arg);

  backend->urids              = urids;
  backend->settings           = settings;
  backend->process            = process;
  backend->done               = done;
  backend->client             = client;
  backend->is_internal_client = false;
  return 0;
}

void
jalv_backend_close(JalvBackend* const backend)
{
  if (backend && backend->client && !backend->is_internal_client) {
    jack_client_close(backend->client);
  }
}

void
jalv_backend_activate(JalvBackend* const backend)
{
  jack_activate(backend->client);
}

void
jalv_backend_deactivate(JalvBackend* const backend)
{
  if (!backend->is_internal_client && backend->client) {
    jack_deactivate(backend->client);
  }
}

void
jalv_backend_activate_port(JalvBackend* const backend,
                           JalvProcess* const proc,
                           const uint32_t     port_index)
{
  jack_client_t* const   client = backend->client;
  JalvProcessPort* const port   = &proc->ports[port_index];

  // Connect unsupported ports to NULL (known to be optional by this point)
  if (port->flow == FLOW_UNKNOWN || port->type == TYPE_UNKNOWN) {
    if (proc->instance) {
      lilv_instance_connect_port(proc->instance, port_index, NULL);
    }
    return;
  }

  // Build Jack flags for port
  enum JackPortFlags jack_flags =
    (port->flow == FLOW_INPUT) ? JackPortIsInput : JackPortIsOutput;

  // Connect the port based on its type
  switch (port->type) {
  case TYPE_UNKNOWN:
    break;
  case TYPE_CONTROL:
    if (proc->instance) {
      lilv_instance_connect_port(
        proc->instance, port_index, &proc->controls_buf[port_index]);
    }
    break;
  case TYPE_AUDIO:
    port->sys_port = jack_port_register(
      client, port->symbol, JACK_DEFAULT_AUDIO_TYPE, jack_flags, 0);
    break;
#if USE_JACK_METADATA
  case TYPE_CV:
    port->sys_port = jack_port_register(
      client, port->symbol, JACK_DEFAULT_AUDIO_TYPE, jack_flags, 0);
    if (port->sys_port && backend->metadata) {
      jack_set_property(client,
                        jack_port_uuid(port->sys_port),
                        "http://jackaudio.org/metadata/signal-type",
                        "CV",
                        "text/plain");
    }
    break;
#endif
  case TYPE_EVENT:
    if (port->supports_midi) {
      port->sys_port = jack_port_register(
        client, port->symbol, JACK_DEFAULT_MIDI_TYPE, jack_flags, 0);
    }
    break;
  }

#if USE_JACK_METADATA
  // Only if asked for (--jack-metadata): jackd2 (1.9.22) notifies every client of each
  // removed property, also closing ones; several jalvs closing at once then stall jackd
  if (port->sys_port && backend->metadata) {
    // Set port order to index
    char index_str[16];
    snprintf(index_str, sizeof(index_str), "%u", port_index);
    jack_set_property(client,
                      jack_port_uuid(port->sys_port),
                      "http://jackaudio.org/metadata/order",
                      index_str,
                      "http://www.w3.org/2001/XMLSchema#integer");

    // Set port pretty name to label
    if (port->label) {
      jack_set_property(client,
                        jack_port_uuid(port->sys_port),
                        JACK_METADATA_PRETTY_NAME,
                        port->label,
                        "text/plain");
    }
  }
#endif
}

void
jalv_backend_recompute_latencies(JalvBackend* const backend)
{
  jack_recompute_total_latencies(backend->client);
}

void
jalv_backend_set_metadata(JalvBackend* const backend, const bool metadata)
{
  backend->metadata = metadata;
}

const char*
jalv_backend_register_order_port(JalvBackend* const backend)
{
  if (!backend || !backend->client) {
    return NULL;
  }
  if (!backend->order_port) {
    // An audio input (connections between audio ports order the graph on jackd2
    // and PipeWire alike); the process callback never gets its buffer
    backend->order_port = jack_port_register(
      backend->client, "automation_in", JACK_DEFAULT_AUDIO_TYPE, JackPortIsInput, 0);
#if USE_JACK_METADATA
    // Not audio: hosts that route audio by port leave it alone (with --jack-metadata)
    if (backend->order_port && backend->metadata) {
      jack_set_property(backend->client,
                        jack_port_uuid(backend->order_port),
                        "http://jackaudio.org/metadata/signal-type",
                        "order",
                        "text/plain");
    }
#endif
  }
  return backend->order_port ? jack_port_name(backend->order_port) : NULL;
}

/// Whether a port symbol contains a word, ignoring case
static bool
symbol_has(const char* const symbol, const char* const word)
{
  if (!symbol) {
    return false;
  }
  const size_t n = strlen(word);
  for (const char* s = symbol; *s; ++s) {
    size_t i = 0U;
    while (i < n && s[i] && tolower((unsigned char)s[i]) == word[i]) {
      ++i;
    }
    if (i == n) {
      return true;
    }
  }
  return false;
}

void
jalv_backend_setup_bypass(JalvBackend* const backend, JalvProcess* const proc)
{
  // The UI's events while bypassed, for the plugin when it runs again
  if (!backend->bypass_deferred) {
    backend->bypass_deferred = zix_ring_new(NULL, BYPASS_DEFERRED_SIZE);
    zix_ring_mlock(backend->bypass_deferred);
  }

  // Pair the audio outputs ("out" in the symbol) with the inputs ("in", not
  // "chain") in order; outputs beyond the inputs get the last input (mono to stereo)
  uint32_t               in_i  = 0U;
  const JalvProcessPort* input = NULL;
  for (uint32_t p = 0U; p < proc->num_ports; ++p) {
    JalvProcessPort* const out = &proc->ports[p];
    if (out->type != TYPE_AUDIO || out->flow != FLOW_OUTPUT || !out->sys_port ||
        !symbol_has(out->symbol, "out")) {
      continue;
    }

    for (; in_i < proc->num_ports; ++in_i) {
      const JalvProcessPort* const in = &proc->ports[in_i];
      if (in->type == TYPE_AUDIO && in->flow == FLOW_INPUT && in->sys_port &&
          symbol_has(in->symbol, "in") && !symbol_has(in->symbol, "chain")) {
        input = in;
        ++in_i;
        break;
      }
    }

    out->bypass_port = input ? input->sys_port : NULL;
  }
}
