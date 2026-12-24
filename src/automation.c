// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: ISC

#define _GNU_SOURCE

#include "automation.h"

#include "any_value.h"
#include "comm.h"
#include "control.h"
#include "jalv.h"
#include "process.h"
#include "tpi.h"
#include "urids.h"

#include "lv2/atom/atom.h"
#include "lv2/atom/forge.h"
#include "lv2/atom/util.h"

#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

/// Most patch:Set events per cycle; more are applied in the next cycle
#define MAX_EVENTS 256U

/// clapjack: a CLAP parameter's ramp is a value every this many frames (its events are timed)
#define DENSE_FRAMES 32U

/// Most records read per cycle (bounds the time spent in the process thread)
#define MAX_RECORDS_PER_CYCLE 4096U

/// Largest patch:Put of the plugin split into its echoes and its news (bytes,
/// each part); a larger one goes to the frontend as it is
#define PUT_PART_SIZE 4096U

/// A control's automation state (process thread)
typedef struct {
  int64_t a0;         ///< Segment start (absolute frame)
  int64_t a1;         ///< Segment end (absolute frame; a SET: a1 = a0)
  int64_t hold_until; ///< Echoes not reported until this absolute frame
  float   v0;         ///< Value at a0
  float   v1;         ///< Value from a1 on
  float   sent;       ///< Properties: the value last sent as patch:Set
  bool    active;     ///< Has a segment (automated; read by the main thread too)
  bool    log;        ///< Geometric ramp
  bool    sent_valid; ///< sent is set
  bool    released;   ///< Ports: released in this cycle (its value goes to the frontend)
  bool    resend;     ///< Properties: released, the kept value not sent yet (bypassed)
  float   kept;       ///< Properties: the value kept at the RELEASE
  // What the target is (made in the main thread when the area is attached: the
  // process thread doesn't see the controls)
  bool     valid;     ///< A writable control port or numeric property
  bool     is_prop;   ///< A property (patch:Set), else a control port
  bool     dense;     ///< clapjack: a CLAP parameter (a property here): ramps sampled every
                      ///< DENSE_FRAMES frames of a block, not once at its start
  uint32_t port;      ///< The port index (a control port)
  LV2_URID property;  ///< The property (a property)
  float    plugin;    ///< Properties: the value last reported by the plugin (main thread;
                      ///< the process thread at a RELEASE: what it sent)
  bool     plugin_valid; ///< plugin is known (its default, a report or a host set)
  float    base;      ///< Ports: the value the host set (before or while automated;
                      ///< what presets and states store; read by the main thread,
                      ///< written by it too: jalv_automation_set_base())
  float    written;   ///< Ports: the value the automation wrote last
  // clapjack: CLAP's modulation (TPI_MOD), an offset around the value, apart from it
  bool    modulatable;  ///< A CLAP parameter that takes it
  bool    mod_active;   ///< Has an offset segment
  bool    mod_sent_valid; ///< mod_sent reached the plugin
  bool    mod_resend;   ///< Released while bypassed: the offset 0 not sent yet
  int64_t ma0;          ///< Offset segment start (absolute frame)
  int64_t ma1;          ///< Offset segment end (a step: ma1 = ma0)
  float   m0;           ///< Offset at ma0
  float   m1;           ///< Offset from ma1 on
  float   mod_sent;     ///< The offset last sent
} Target;

struct JalvAutomationImpl {
  void*         mem;     ///< The area
  size_t        size;    ///< Its size
  bool          private_area; ///< Allocated here (free), else mapped (munmap)
  tpi_header*   hdr;
  tpi_ring_view views[TPI_WRITERS];
  uint32_t      n_targets;
  Target*       targets;
  float*        controls_buf; ///< The process's control port values
  double        sample_rate;
  LV2_Atom_Forge forge;       ///< A copy for the process thread
  LV2_URID      patch_Set;
  LV2_URID      patch_property;
  LV2_URID      patch_value;
  LV2_URID      patch_Put;
  LV2_URID      patch_body;

  // Process thread
  int64_t             abs_f0;   ///< Frame time of the cycle, not wrapping
  uint32_t            last_f0;  ///< The last cycle's f0
  bool                have_f0;  ///< last_f0 is set
  uint32_t            invalid;  ///< Records with an invalid target or kind
  uint64_t            cycles;   ///< Cycles read
  JalvAutomationEvent events[MAX_EVENTS];
  uint32_t            n_events;

  // Command line thread
  bool cli_claimed;

  // Process thread: a patch:Put of the plugin, split (aligned as atoms)
  uint64_t put_parts[2][PUT_PART_SIZE / sizeof(uint64_t)];
};

static JalvAutomation*
get_automation(const Jalv* const jalv)
{
  return __atomic_load_n(&jalv->process.automation, __ATOMIC_ACQUIRE);
}

static JalvAutomation*
proc_automation(const JalvProcess* const proc)
{
  return __atomic_load_n(&proc->automation, __ATOMIC_ACQUIRE);
}

int64_t
jalv_monotonic_us(void)
{
  struct timespec ts;
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return (int64_t)ts.tv_sec * 1000000 + ts.tv_nsec / 1000;
}

//-----------------------------------------------------------------------------
// Opening and closing
//-----------------------------------------------------------------------------

/// Attach to a checked area: targets, n_targets, reader pid
static JalvAutomation*
automation_new(Jalv* const       jalv,
               void* const       mem,
               const size_t      size,
               const bool        private_area,
               const char** const error)
{
  tpi_header* const hdr = tpi_check(mem, size);
  if (!hdr) {
    *error = "not a TPI v1 area (magic, version or layout)";
    return NULL;
  }

  JalvAutomation* const aut = (JalvAutomation*)calloc(1, sizeof(JalvAutomation));
  const uint32_t        n   = (uint32_t)jalv->controls.n_controls;
  aut->targets = (Target*)calloc(n ? n : 1U, sizeof(Target));
  if (!aut->targets) {
    free(aut);
    *error = "out of memory";
    return NULL;
  }

  for (uint32_t i = 0U; i < n; ++i) {
    const Control* const control = jalv->controls.controls[i];
    Target* const        t       = &aut->targets[i];
    if (control->type == PORT) {
      const JalvProcessPort* const port = &jalv->process.ports[control->id.index];
      t->port  = control->id.index;
      t->valid = port->type == TYPE_CONTROL && port->flow == FLOW_INPUT;
    } else {
      t->is_prop  = true;
      t->property = control->id.property; // a CLAP parameter's id (the same union)
      t->dense    = control->type == CLAP_PARAM;
      t->modulatable = t->dense && control->is_modulatable;
      t->valid    = control->is_writable && control->value_type != jalv->forge.Path &&
                 control->value_type != jalv->forge.String &&
                 control->value_type != jalv->forge.URID &&
                 control->value_type != 0;
      // Where a first ramp starts before the plugin reports the property: the value
      // the host knows (reported, set, or the lv2:default from its description)
      if (control->value.type && control->value.type != jalv->forge.String &&
          control->value.type != jalv->forge.Path) {
        t->plugin       = (float)any_value_number(&control->value, &jalv->forge);
        t->plugin_valid = true;
      }
    }
  }
  aut->controls_buf   = jalv->process.controls_buf;
  aut->sample_rate    = jalv->settings.sample_rate;
  aut->forge          = jalv->forge;
  aut->patch_Set      = jalv->urids.patch_Set;
  aut->patch_property = jalv->urids.patch_property;
  aut->patch_value    = jalv->urids.patch_value;
  aut->patch_Put      = jalv->urids.patch_Put;
  aut->patch_body     = jalv->urids.patch_body;

  aut->mem          = mem;
  aut->size         = size;
  aut->private_area = private_area;
  aut->hdr          = hdr;
  aut->n_targets    = n;
  for (uint32_t i = 0U; i < TPI_WRITERS; ++i) {
    aut->views[i] = tpi_view(hdr, i);
  }

  // The memory is read in the process thread: keep it in RAM
  mlock(mem, size);
  mlock(aut->targets, (n ? n : 1U) * sizeof(Target));
  mlock(aut, sizeof(*aut));

  atomic_store(&hdr->reader_pid, (uint32_t)getpid());
  atomic_store(&hdr->n_targets, n);
  return aut;
}

static void
automation_free(JalvAutomation* const aut)
{
  if (!aut) {
    return;
  }
  if (aut->private_area) {
    free(aut->mem);
  } else if (aut->mem) {
    munmap(aut->mem, aut->size);
  }
  free(aut->targets);
  free(aut);
}

/// Map a shared memory object (fd), read and write
static void*
map_fd(const int fd, size_t* const size, const char** const error)
{
  struct stat st;
  if (fstat(fd, &st) || st.st_size <= 0) {
    *error = "can't stat the area (bad fd?)";
    return NULL;
  }
  void* const mem =
    mmap(NULL, (size_t)st.st_size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  if (mem == MAP_FAILED) {
    *error = "can't map the area";
    return NULL;
  }
  *size = (size_t)st.st_size;
  return mem;
}

void
jalv_automation_open(Jalv* const jalv)
{
  const int         fd       = jalv->opts.automation_fd;
  const char* const shm_name = jalv->opts.automation_shm;
  if (fd <= 0 && !shm_name) {
    return;
  }

  const char* error = NULL;
  size_t      size  = 0U;
  void*       mem   = NULL;
  if (fd > 0) {
    mem = map_fd(fd, &size, &error);
    close(fd); // the mapping stays
  } else {
    const int shm_fd = shm_open(shm_name, O_RDWR, 0);
    if (shm_fd < 0) {
      error = "can't open the shared memory object";
    } else {
      mem = map_fd(shm_fd, &size, &error);
      close(shm_fd);
    }
  }

  JalvAutomation* aut = NULL;
  if (mem) {
    if (!(aut = automation_new(jalv, mem, size, false, &error))) {
      munmap(mem, size);
    }
  }

  if (!aut) {
    fprintf(stdout, "#AUT> error %s\n", error ? error : "unknown");
    fflush(stdout);
    return;
  }

  __atomic_store_n(&jalv->process.automation, aut, __ATOMIC_RELEASE);
  fprintf(stdout, "#AUT> ready v%u %u\n", TPI_VERSION, aut->n_targets);
  fflush(stdout);
}

/// The area for the command line, made on its first use
static JalvAutomation*
automation_for_cli(Jalv* const jalv)
{
  JalvAutomation* aut = get_automation(jalv);
  if (aut) {
    return aut;
  }

  const size_t size = tpi_area_size(256U);
  void*        mem  = NULL;
  if (posix_memalign(&mem, TPI_ALIGN, size)) {
    return NULL;
  }
  memset(mem, 0, size);
  tpi_init(mem, size, 256U);

  const char* error = NULL;
  if (!(aut = automation_new(jalv, mem, size, true, &error))) {
    free(mem);
    fprintf(stderr, "error: automation: %s\n", error);
    return NULL;
  }

  // Published to the process thread with all its contents
  __atomic_store_n(&jalv->process.automation, aut, __ATOMIC_RELEASE);
  return aut;
}

void
jalv_automation_close(Jalv* const jalv)
{
  JalvAutomation* const aut = get_automation(jalv);
  __atomic_store_n(&jalv->process.automation, NULL, __ATOMIC_RELEASE);
  automation_free(aut);
}

//-----------------------------------------------------------------------------
// Process thread
//-----------------------------------------------------------------------------

static float
segment_value(const Target* const t, const int64_t x)
{
  if (x >= t->a1 || t->a1 <= t->a0) {
    return x < t->a0 ? t->v0 : t->v1;
  }
  if (x <= t->a0) {
    return t->v0;
  }
  return tpi_ramp_value(
    t->v0, t->v1, (double)(x - t->a0) / (double)(t->a1 - t->a0), t->log);
}

/// The control's value now: of its segment at x, else the plugin's (known: false
/// for a property without a default the plugin never reported)
static float
current_value(const JalvAutomation* const aut,
              const Target* const         t,
              const int64_t               x,
              bool* const                 known)
{
  *known = true;
  if (t->active) {
    return segment_value(t, x);
  }
  if (!t->is_prop) {
    return aut->controls_buf[t->port];
  }
  if (t->sent_valid) {
    return t->sent;
  }
  // (the main thread writes them: the value first, then that it is valid)
  *known = __atomic_load_n(&t->plugin_valid, __ATOMIC_ACQUIRE);
  float plugin = 0.0f;
  __atomic_load(&t->plugin, &plugin, __ATOMIC_RELAXED);
  return plugin;
}

/// Set an automated control port (process thread)
static void
write_port(JalvAutomation* const aut, Target* const t, const float value)
{
  aut->controls_buf[t->port] = value;
  t->written                 = value;
}

/// The host's value of a control port (a set, a preset or state, the plugin UI)
/// is its base: before the automation starts, and while it runs (the host's
/// values reach the port between the automation's: a value it didn't write)
static void
take_base(JalvAutomation* const aut, Target* const t)
{
  const float value = aut->controls_buf[t->port];
  if (!t->active || value != t->written) {
    __atomic_store(&t->base, &value, __ATOMIC_RELAXED);
    t->written = value;
  }
}

/// A control port's value to the frontend, as the echo of automation (no #CTR>)
static void
write_automated_control(JalvProcess* const proc,
                        const uint32_t     port,
                        const float        value)
{
  typedef struct {
    JalvMessageHeader message;
    JalvControlChange control;
  } Message;

  const Message msg = {{AUTOMATED_CONTROL_CHANGE, sizeof(JalvControlChange)},
                       {port, value}};
  zix_ring_write(proc->plugin_to_ui, &msg, sizeof(msg));
}

static void
add_any_event(JalvAutomation* const aut,
              const uint32_t        frame,
              const uint32_t        control,
              const float           value,
              const bool            mod)
{
  if (aut->n_events < MAX_EVENTS) {
    JalvAutomationEvent* const ev = &aut->events[aut->n_events++];
    ev->frame                     = frame;
    ev->control                   = control;
    ev->value                     = value;
    ev->mod                       = mod;
  }
}

static void
add_event(JalvAutomation* const aut,
          const uint32_t        frame,
          const uint32_t        control,
          const float           value)
{
  add_any_event(aut, frame, control, value, false);
}

/// clapjack: a CLAP parameter's offset (its modulation) at x
static float
mod_value(const Target* const t, const int64_t x)
{
  if (!t->mod_active) {
    return t->mod_sent_valid ? t->mod_sent : 0.0f;
  }
  if (x >= t->ma1 || t->ma1 <= t->ma0) {
    return x < t->ma0 ? t->m0 : t->m1;
  }
  if (x <= t->ma0) {
    return t->m0;
  }
  return tpi_ramp_value(t->m0, t->m1, (double)(x - t->ma0) / (double)(t->ma1 - t->ma0), false);
}

/// clapjack: the offset sent to the plugin at a frame of the block
static void
send_mod(JalvAutomation* const aut, const uint32_t frame, const uint32_t control, const float offset)
{
  Target* const t = &aut->targets[control];
  add_any_event(aut, frame, control, offset, true);
  t->mod_sent       = offset;
  t->mod_sent_valid = true;
}

/// Apply a record due at frame (of the cycle; < 0: before it)
static void
apply_record(JalvAutomation* const  aut,
             const tpi_event* const ev,
             const int64_t          frame,
             const uint32_t         nframes)
{
  Target* const          t       = &aut->targets[ev->target];
  const bool             is_prop = t->is_prop;
  const int64_t          at      = aut->abs_f0 + frame;
  bool                   known   = true;

  switch (ev->kind) {
  case TPI_SET:
  case TPI_RAMP:
    if (!is_prop) {
      take_base(aut, t);
    }
    t->v0 = current_value(aut, t, at, &known);
    if (ev->kind == TPI_RAMP && ev->dur_us && known) {
      // From the value it has at the ramp's start to the record's value (a
      // property nobody knows the value of: a step to it, a SET)
      const int64_t dur =
        (int64_t)((double)ev->dur_us * aut->sample_rate / 1e6 + 0.5);
      t->v1 = ev->value;
      t->a0 = at;
      t->a1 = at + (dur > 0 ? dur : 0);
    } else {
      t->v0 = t->v1 = ev->value;
      t->a0 = t->a1 = at;
    }
    t->log = (ev->flags & TPI_LOG) != 0;
    __atomic_store_n(&t->active, true, __ATOMIC_RELAXED);
    if (t->a1 == t->a0) {
      // A step: a property's patch:Set at its frame, a port's value in this block
      // (from its start: the block its time falls in)
      if (is_prop) {
        add_event(aut, frame < 0 ? 0U : (uint32_t)frame, ev->target, ev->value);
        t->sent       = ev->value;
        t->sent_valid = true;
      } else {
        write_port(aut, t, ev->value);
      }
    }
    // A ramp starts from where the target is at its start, and is sampled at the
    // block starts from then on (a late one at this block's start, by now)
    break;
  case TPI_MOD:
    // clapjack: CLAP's modulation, an offset around the parameter's value (which it doesn't
    // change: presets, states and the plugin's UI keep it); only where the plugin takes it
    if (!t->modulatable) {
      ++aut->invalid;
      return;
    }
    {
      const float   now = mod_value(t, at);
      const int64_t dur = (int64_t)((double)ev->dur_us * aut->sample_rate / 1e6 + 0.5);
      t->m0             = ev->dur_us ? now : ev->value;
      t->m1             = ev->value;
      t->ma0            = at;
      t->ma1            = at + (ev->dur_us && dur > 0 ? dur : 0);
      t->mod_active     = true;
      t->mod_resend     = false;
      if (t->ma1 == t->ma0) {
        send_mod(aut, frame < 0 ? 0U : (uint32_t)frame, ev->target, ev->value);
      }
    }
    return;
  case TPI_RELEASE:
    if (t->mod_active || (t->mod_sent_valid && t->mod_sent != 0.0f)) {
      // Its modulation ends too: the offset back to 0
      t->mod_active = false;
      t->mod_resend = false;
      send_mod(aut, frame < 0 ? 0U : (uint32_t)frame, ev->target, 0.0f);
    }
    if (t->active && is_prop) {
      // Released: from now on the property is the plugin's (a set, a preset, the
      // plugin UI change it and the plugin reports it), and the next ramp starts
      // from what it reported last, not from the last automated value. It keeps
      // the value sent last; if that was lost (bypassed: the plugin didn't run),
      // its value now, sent when the plugin runs again
      t->kept   = t->sent_valid ? t->sent : current_value(aut, t, at, &known);
      t->resend = !t->sent_valid;
      __atomic_store(&t->plugin, &t->kept, __ATOMIC_RELAXED);
      __atomic_store_n(&t->plugin_valid, true, __ATOMIC_RELEASE);
      t->sent_valid = false;
    }
    if (t->active) {
      t->v0 = t->v1 = current_value(aut, t, at, &known);
      t->a0 = t->a1 = at;
      t->released = !is_prop;
    }
    __atomic_store_n(&t->active, false, __ATOMIC_RELAXED);
    // The plugin's echoes of the last automated value come in this block or the
    // next one (the process thread marks them as it forwards them)
    t->hold_until = aut->abs_f0 + 2 * (int64_t)nframes;
    break;
  default:
    ++aut->invalid;
    return;
  }

  if (t->active) {
    t->hold_until = INT64_MAX;
  }
}

/// The automated targets' values at the cycle start: control ports set, ramping
/// properties a patch:Set at frame 0 (if their value changed), released ones the
/// value they keep if the plugin didn't get it
static void
sample_segments(JalvAutomation* const aut, const uint32_t nframes)
{
  for (uint32_t i = 0U; i < aut->n_targets; ++i) {
    Target* const t = &aut->targets[i];
    if (t->mod_resend && !t->mod_active) {
      send_mod(aut, 0U, i, 0.0f); // released while bypassed
      t->mod_resend = false;
    }
    if (t->mod_active) {
      // Its offset: a ramp's every DENSE_FRAMES frames of the block, a step the plugin
      // didn't get (bypassed) at its start
      for (uint32_t x = 0U; x < nframes; x += DENSE_FRAMES) {
        const int64_t at = aut->abs_f0 + x;
        if (at < t->ma0 || (at == t->ma0 && t->ma1 > t->ma0)) {
          continue;
        }
        const float m = mod_value(t, at);
        if (!t->mod_sent_valid || m != t->mod_sent) {
          send_mod(aut, x, i, m);
        }
        if (at >= t->ma1) {
          break;
        }
      }
    }
    if (t->resend && !t->active) {
      add_event(aut, 0U, i, t->kept);
      t->resend     = false;
      t->hold_until = aut->abs_f0 + 2 * (int64_t)nframes; // its echo isn't news
    }
    if (!t->active) {
      continue;
    }
    if (!t->is_prop) {
      write_port(aut, t, segment_value(t, aut->abs_f0));
    } else if (t->dense && t->a1 > t->a0) {
      // A CLAP parameter's ramp: its value every DENSE_FRAMES frames of the block, from its
      // start to its end (then it holds)
      for (uint32_t x = 0U; x < nframes; x += DENSE_FRAMES) {
        const int64_t at = aut->abs_f0 + x;
        if (at <= t->a0) {
          continue;
        }
        const float v = segment_value(t, at);
        if (!t->sent_valid || v != t->sent) {
          add_event(aut, x, i, v);
          t->sent       = v;
          t->sent_valid = true;
        }
        if (at >= t->a1) {
          break;
        }
      }
    } else if ((t->a1 > t->a0 && aut->abs_f0 > t->a0) ||
               (!t->sent_valid && aut->abs_f0 >= t->a0)) {
      // A ramp's value, or a held value the plugin didn't get (bypassed)
      const float v = segment_value(t, aut->abs_f0);
      if (!t->sent_valid || v != t->sent) {
        add_event(aut, 0U, i, v);
        t->sent       = v;
        t->sent_valid = true;
      }
    }
  }
}

static void
sort_events(JalvAutomation* const aut)
{
  // Insertion sort, stable: few events, nearly sorted
  for (uint32_t i = 1U; i < aut->n_events; ++i) {
    const JalvAutomationEvent ev = aut->events[i];
    uint32_t                  j  = i;
    for (; j > 0U && aut->events[j - 1U].frame > ev.frame; --j) {
      aut->events[j] = aut->events[j - 1U];
    }
    aut->events[j] = ev;
  }
}

/// The value a released control port keeps, to the frontend (without a UI it got
/// no automated values): an AUTOMATED_CONTROL_CHANGE, not reported (#CTR>)
static void
report_released_ports(JalvProcess* const proc, JalvAutomation* const aut)
{
  for (uint32_t i = 0U; i < aut->n_targets; ++i) {
    Target* const t = &aut->targets[i];
    if (t->released) {
      t->released = false;
      write_automated_control(proc, t->port, aut->controls_buf[t->port]);
    }
  }
}

void
jalv_automation_run(JalvProcess* const proc,
                    const uint32_t     f0,
                    const int64_t      t0_us,
                    const uint32_t     nframes)
{
  JalvAutomation* const aut = proc_automation(proc);
  if (!aut) {
    return;
  }

  // Frame times wrap at 2^32: count on in 64 bits
  if (aut->have_f0) {
    aut->abs_f0 += (uint32_t)(f0 - aut->last_f0);
  } else {
    aut->abs_f0  = f0;
    aut->have_f0 = true;
  }
  aut->last_f0  = f0;
  aut->n_events = 0U;
  ++aut->cycles;

  // The host's values of the automated ports since the last cycle: their bases
  for (uint32_t i = 0U; i < aut->n_targets; ++i) {
    Target* const t = &aut->targets[i];
    if (t->active && !t->is_prop) {
      take_base(aut, t);
    }
  }
  atomic_fetch_add_explicit(&aut->hdr->reader_alive, 1U, memory_order_relaxed);

  // The records due in this cycle, merged by time: first those due at or before its
  // start (late, ASAP), then the segments are sampled at the start, then the records
  // due within the cycle (a ramp starting there must not move the value at the start)
  const tpi_cycle cycle   = {f0, nframes, t0_us, aut->sample_rate};
  bool            sampled = false;
  for (uint32_t n = 0U; n < MAX_RECORDS_PER_CYCLE; ++n) {
    if (aut->n_events >= MAX_EVENTS) {
      break; // the rest in the next cycle
    }
    int64_t   frame = 0;
    const int slot  = tpi_next_due(aut->views, TPI_WRITERS, &cycle, &frame);
    if (!sampled && (slot < 0 || frame > 0)) {
      sample_segments(aut, nframes);
      sampled = true;
    }
    if (slot < 0) {
      break;
    }

    const tpi_event ev   = *tpi_peek(aut->views[slot]); // a copy: the writer may reuse it
    tpi_ring* const ring = aut->views[slot].ring;
    tpi_pop(aut->views[slot]);
    if (ev.target >= aut->n_targets || !aut->targets[ev.target].valid) {
      ++aut->invalid;
      continue;
    }
    if (frame < 0 && !(ev.flags & TPI_ASAP)) {
      atomic_fetch_add_explicit(&ring->late, 1U, memory_order_relaxed);
    }
    apply_record(aut, &ev, frame, nframes);
    atomic_fetch_add_explicit(&ring->applied, 1U, memory_order_relaxed);
  }
  if (!sampled) {
    sample_segments(aut, nframes);
  }

  sort_events(aut);
  report_released_ports(proc, aut);
}

void
jalv_automation_bypassed(JalvProcess* const proc)
{
  JalvAutomation* const aut = proc_automation(proc);
  if (!aut) {
    return;
  }
  for (uint32_t i = 0U; i < aut->n_targets; ++i) {
    Target* const t = &aut->targets[i];
    if (t->active && t->is_prop) {
      t->sent_valid = false; // Sent again when the plugin runs
    }
    if (t->mod_active) {
      t->mod_sent_valid = false; // its offset too
    }
  }
  // Released in this cycle (or kept values sent again in it): what they keep is
  // sent when the plugin runs
  for (uint32_t e = 0U; e < aut->n_events; ++e) {
    Target* const t = &aut->targets[aut->events[e].control];
    if (aut->events[e].mod) {
      if (!t->mod_active) {
        t->mod_resend = true; // the offset 0 of a release
      }
    } else if (!t->active) {
      t->resend = true;
    }
  }
}

const JalvAutomationEvent*
jalv_automation_events(const JalvProcess* const proc, uint32_t* const n)
{
  const JalvAutomation* const aut = proc_automation(proc);
  *n                              = aut ? aut->n_events : 0U;
  return aut ? aut->events : NULL;
}

const LV2_Atom*
jalv_automation_forge(const JalvProcess* const          proc,
                      const JalvAutomationEvent* const ev,
                      void* const                      buf)
{
  const JalvAutomation* const aut = proc_automation(proc);
  if (ev->mod) {
    return NULL; // clapjack's CLAP modulation: no LV2 property has it
  }
  LV2_Atom_Forge              forge = aut->forge;
  LV2_Atom_Forge_Frame        frame;
  lv2_atom_forge_set_buffer(&forge, (uint8_t*)buf, JALV_AUTOMATION_ATOM_SIZE);

  if (!lv2_atom_forge_object(&forge, &frame, 0, aut->patch_Set)) {
    return NULL;
  }
  lv2_atom_forge_key(&forge, aut->patch_property);
  lv2_atom_forge_urid(&forge, aut->targets[ev->control].property);
  lv2_atom_forge_key(&forge, aut->patch_value);
  // A float, as "set N V" sends
  lv2_atom_forge_float(&forge, ev->value);
  lv2_atom_forge_pop(&forge, &frame);
  return (const LV2_Atom*)buf;
}

void
jalv_automation_plugin_value(const Jalv* const jalv,
                             const uint32_t    control_index,
                             const float       value)
{
  JalvAutomation* const aut = get_automation(jalv);
  if (aut && control_index < aut->n_targets) {
    float v = value;
    __atomic_store(&aut->targets[control_index].plugin, &v, __ATOMIC_RELAXED);
    __atomic_store_n(&aut->targets[control_index].plugin_valid, true, __ATOMIC_RELEASE);
  }
}

void
jalv_automation_host_value(const Jalv* const jalv, const Control* const control)
{
  const JalvAutomation* const aut  = get_automation(jalv);
  const uint32_t              type = control->value.type;
  if (!aut || (control->type != PROPERTY && control->type != CLAP_PARAM) || !type ||
      type == jalv->forge.String ||
      type == jalv->forge.Path || type == jalv->forge.URI) {
    return;
  }
  for (uint32_t i = 0U; i < aut->n_targets; ++i) {
    if (jalv->controls.controls[i] == control) {
      jalv_automation_plugin_value(
        jalv, i, (float)any_value_number(&control->value, &jalv->forge));
      return;
    }
  }
}

/// Whether a value of the target now is the echo of an automated one (process thread)
static bool
echoes_automation(const JalvAutomation* const aut, const Target* const t)
{
  return t->active || aut->abs_f0 < t->hold_until;
}

/// The property target of a property, or NULL
static const Target*
property_target(const JalvAutomation* const aut, const LV2_URID property)
{
  for (uint32_t i = 0U; i < aut->n_targets; ++i) {
    const Target* const t = &aut->targets[i];
    if (t->is_prop && t->property == property) {
      return t;
    }
  }
  return NULL;
}

/// Whether a property's value from the plugin now is the echo of an automated one
static bool
echoes_property(const JalvAutomation* const aut, const LV2_URID property)
{
  const Target* const t = property_target(aut, property);
  return t && echoes_automation(aut, t);
}

/// The automated property a patch:Set of the plugin is about, or NULL
static const Target*
patch_set_target(const JalvAutomation* const aut,
                 const LV2_Atom_Object_Body* obj,
                 const uint32_t              size)
{
  LV2_URID property = 0U;
  LV2_ATOM_OBJECT_BODY_FOREACH (obj, size, prop) {
    if (prop->key == aut->patch_property && prop->value.type == aut->forge.URID) {
      property = ((const LV2_Atom_URID*)&prop->value)->body;
      break;
    }
  }
  return property ? property_target(aut, property) : NULL;
}

/// The body of a patch:Put, or NULL
static const LV2_Atom_Object*
patch_put_body(const JalvAutomation* const aut,
               const LV2_Atom_Object_Body* obj,
               const uint32_t              size)
{
  LV2_ATOM_OBJECT_BODY_FOREACH (obj, size, prop) {
    if (prop->key == aut->patch_body && prop->value.type == aut->forge.Object) {
      return (const LV2_Atom_Object*)&prop->value;
    }
  }
  return NULL;
}

/// A copy of a patch:Put with the properties of its body that are echoes
/// (echo), or the others, into buf (PUT_PART_SIZE); NULL if it doesn't fit
static const LV2_Atom*
forge_put_part(const JalvAutomation* const aut,
               const LV2_Atom_Object_Body* obj,
               const uint32_t              size,
               const LV2_Atom_Object*      body,
               const bool                  echo,
               void* const                 buf)
{
  LV2_Atom_Forge       forge = aut->forge;
  LV2_Atom_Forge_Frame frame;
  LV2_Atom_Forge_Frame body_frame;
  lv2_atom_forge_set_buffer(&forge, (uint8_t*)buf, PUT_PART_SIZE);

  bool ok = lv2_atom_forge_object(&forge, &frame, obj->id, obj->otype);
  LV2_ATOM_OBJECT_BODY_FOREACH (obj, size, prop) {
    if (ok && prop->key != aut->patch_body) {
      ok = lv2_atom_forge_property_head(&forge, prop->key, prop->context) &&
           lv2_atom_forge_write(&forge, &prop->value, lv2_atom_total_size(&prop->value));
    }
  }
  ok = ok && lv2_atom_forge_property_head(&forge, aut->patch_body, 0) &&
       lv2_atom_forge_object(&forge, &body_frame, body->body.id, body->body.otype);
  LV2_ATOM_OBJECT_FOREACH (body, prop) {
    if (ok && echoes_property(aut, prop->key) == echo) {
      ok = lv2_atom_forge_property_head(&forge, prop->key, prop->context) &&
           lv2_atom_forge_write(&forge, &prop->value, lv2_atom_total_size(&prop->value));
    }
  }
  if (!ok) {
    return NULL;
  }
  lv2_atom_forge_pop(&forge, &body_frame);
  lv2_atom_forge_pop(&forge, &frame);
  return (const LV2_Atom*)buf;
}

/// An event for the UI that the frontend doesn't report (echoes)
static ZixStatus
write_automated_event(JalvProcess* const proc,
                      const uint32_t     port_index,
                      const uint32_t     size,
                      const LV2_URID     type,
                      const void* const  body)
{
  typedef struct {
    JalvMessageHeader message;
    JalvEventTransfer event;
  } Header;

  const Header header = {
    {AUTOMATED_EVENT_TRANSFER, (uint32_t)sizeof(JalvEventTransfer) + size},
    {port_index, {size, type}}};

  return jalv_write_split_message(
    proc->plugin_to_ui, &header, sizeof(header), body, size);
}

/// A patch:Put with automated properties: the UI gets all of them, the frontend
/// reports the others only (two patch:Puts, the echoes unreported)
static ZixStatus
write_put(JalvProcess* const          proc,
          JalvAutomation* const       aut,
          const uint32_t              port_index,
          const uint32_t              size,
          const LV2_URID              type,
          const LV2_Atom_Object_Body* obj)
{
  const LV2_Atom_Object* const put_body = patch_put_body(aut, obj, size);
  uint32_t                     n_echoes = 0U;
  uint32_t                     n_others = 0U;
  if (put_body) {
    LV2_ATOM_OBJECT_FOREACH (put_body, prop) {
      if (echoes_property(aut, prop->key)) {
        ++n_echoes;
      } else {
        ++n_others;
      }
    }
  }
  if (!n_echoes) {
    return jalv_write_event(proc->plugin_to_ui, port_index, size, type, obj);
  }
  if (!n_others) {
    return write_automated_event(proc, port_index, size, type, obj);
  }

  const LV2_Atom* const others =
    forge_put_part(aut, obj, size, put_body, false, aut->put_parts[0]);
  const LV2_Atom* const echoes =
    forge_put_part(aut, obj, size, put_body, true, aut->put_parts[1]);
  if (!others || !echoes) {
    return jalv_write_event(proc->plugin_to_ui, port_index, size, type, obj);
  }
  const ZixStatus st = jalv_write_event(
    proc->plugin_to_ui, port_index, others->size, others->type, others + 1);
  return st ? st
            : write_automated_event(
                proc, port_index, echoes->size, echoes->type, echoes + 1);
}

ZixStatus
jalv_automation_write_event(JalvProcess* const proc,
                            const uint32_t     port_index,
                            const uint32_t     size,
                            const LV2_URID     type,
                            const void* const  body)
{
  JalvAutomation* const aut = proc_automation(proc);
  if (!aut || type != aut->forge.Object || size < sizeof(LV2_Atom_Object_Body)) {
    return jalv_write_event(proc->plugin_to_ui, port_index, size, type, body);
  }

  const LV2_Atom_Object_Body* const obj = (const LV2_Atom_Object_Body*)body;
  if (obj->otype == aut->patch_Put) {
    return write_put(proc, aut, port_index, size, type, obj);
  }

  const Target* const t =
    obj->otype == aut->patch_Set ? patch_set_target(aut, obj, size) : NULL;
  return t && echoes_automation(aut, t)
           ? write_automated_event(proc, port_index, size, type, body)
           : jalv_write_event(proc->plugin_to_ui, port_index, size, type, body);
}

void
jalv_automation_update_ui(JalvProcess* const proc)
{
  const JalvAutomation* const aut = proc_automation(proc);
  if (!aut || !(__atomic_load_n(&proc->ui_wants_midi, __ATOMIC_RELAXED) ||
                __atomic_load_n(&proc->ui_shows_controls, __ATOMIC_RELAXED))) {
    return; // Without a UI nobody shows them (and the console doesn't print them)
  }

  for (uint32_t i = 0U; i < aut->n_targets; ++i) {
    const Target* const t = &aut->targets[i];
    if (t->active && !t->is_prop) {
      write_automated_control(proc, t->port, proc->controls_buf[t->port]);
    }
  }
}

bool
jalv_automation_drives(const Jalv* const jalv, const uint32_t control_index)
{
  const JalvAutomation* const aut = get_automation(jalv);
  return aut && control_index < aut->n_targets &&
         __atomic_load_n(&aut->targets[control_index].active, __ATOMIC_RELAXED);
}

bool
jalv_automation_port_base(const Jalv* const jalv,
                          const uint32_t    port_index,
                          float* const      value)
{
  const JalvAutomation* const aut = get_automation(jalv);
  for (uint32_t i = 0U; aut && i < aut->n_targets; ++i) {
    const Target* const t = &aut->targets[i];
    if (!t->is_prop && t->valid && t->port == port_index) {
      if (!__atomic_load_n(&t->active, __ATOMIC_RELAXED)) {
        return false;
      }
      __atomic_load(&t->base, value, __ATOMIC_RELAXED);
      return true;
    }
  }
  return false;
}

bool
jalv_automation_set_base(const Jalv* const jalv,
                         const uint32_t    control_index,
                         const float       value)
{
  JalvAutomation* const aut = get_automation(jalv);
  if (!aut || control_index >= aut->n_targets) {
    return false;
  }
  Target* const t = &aut->targets[control_index];
  if (!t->valid || !__atomic_load_n(&t->active, __ATOMIC_RELAXED)) {
    return false;
  }
  if (t->is_prop) {
    return true;
  }
  // The process thread takes a new base only from a host value it finds in the
  // port (take_base()), so this one stays until the host's next. Released
  // meanwhile: the port keeps the automated value; set it, as when not driven
  __atomic_store(&t->base, &value, __ATOMIC_RELAXED);
  return __atomic_load_n(&t->active, __ATOMIC_RELAXED);
}

//-----------------------------------------------------------------------------
// Command line
//-----------------------------------------------------------------------------

/// Parse a time: CLOCK_MONOTONIC us, +us from now, or @frames. Returns the number of chars read, 0 on error
static int
parse_time(const char* const s, tpi_event* const ev)
{
  int                n = 0;
  unsigned long long v = 0;
  if (s[0] == '@') {
    if (sscanf(s + 1, "%llu%n", &v, &n) != 1) {
      return 0;
    }
    ev->t_frames = (uint32_t)v;
    ev->flags |= TPI_FRAMES;
    return n + 1;
  }
  if (s[0] == '+') {
    if (sscanf(s + 1, "%llu%n", &v, &n) != 1) {
      return 0;
    }
    ev->t_us = (uint64_t)jalv_monotonic_us() + v;
    return n + 1;
  }
  if (sscanf(s, "%llu%n", &v, &n) != 1) {
    return 0;
  }
  ev->t_us = v;
  return n;
}

static void
print_stats(const JalvAutomation* const aut)
{
  if (!aut) {
    fprintf(stdout, "#AUT> stats none\n");
    return;
  }
  uint32_t applied = 0U;
  uint32_t late    = 0U;
  uint32_t dropped = 0U;
  char     slots[256];
  int      len = 0;
  for (uint32_t i = 0U; i < TPI_WRITERS; ++i) {
    const tpi_ring* const r = aut->views[i].ring;
    const uint32_t        a = atomic_load(&r->applied);
    const uint32_t        l = atomic_load(&r->late);
    const uint32_t        d = atomic_load(&r->dropped);
    applied += a;
    late += l;
    dropped += d;
    len += snprintf(slots + len,
                    sizeof(slots) - (size_t)len,
                    " s%u=%u/%u/%u",
                    i,
                    a,
                    l,
                    d);
  }
  fprintf(stdout,
          "#AUT> stats applied=%u late=%u dropped=%u invalid=%u cycles=%" PRIu64
          "%s\n",
          applied,
          late,
          dropped,
          aut->invalid,
          aut->cycles,
          slots);
}

bool
jalv_automation_command(Jalv* const jalv, const char* const cmd)
{
  if (!strcmp(cmd, "automation stats")) {
    print_stats(get_automation(jalv));
    fflush(stdout);
    return true;
  }

  tpi_event   ev   = {0U, 0U, 0U, TPI_ASAP, 0U, 0.0f, 0U, 0U};
  const char* s    = cmd;
  bool        at   = false;
  unsigned    index = 0U;
  float       value = 0.0f;
  unsigned    dur   = 0U;
  int         n     = 0;

  // "at T " prefix
  if (!strncmp(s, "at ", 3)) {
    const int len = parse_time(s + 3, &ev);
    if (!len || s[3 + len] != ' ') {
      fprintf(stderr, "error: automation: bad time\n");
      return true;
    }
    ev.flags &= (uint16_t)~TPI_ASAP;
    at = true;
    s += 3 + len + 1;
  }

  if (at && sscanf(s, "set %u %f%n", &index, &value, &n) == 2) {
    ev.kind = TPI_SET;
  } else if (sscanf(s, "ramp %u %f %u%n", &index, &value, &dur, &n) == 3) {
    ev.kind = TPI_RAMP;
  } else if (sscanf(s, "mod %u %f %u%n", &index, &value, &dur, &n) == 3 ||
             (dur = 0U, sscanf(s, "mod %u %f%n", &index, &value, &n) == 2)) {
    ev.kind = TPI_MOD; // clapjack: a CLAP parameter's modulation (an offset), ramped over DUR us
  } else if (sscanf(s, "release %u%n", &index, &n) == 1) {
    ev.kind = TPI_RELEASE;
  } else if (at) {
    fprintf(stderr, "error: automation: expected set, ramp, mod or release after the time\n");
    return true;
  } else {
    return false; // not an automation command
  }
  s += n;

  // "ramp ... at T" / "release N at T" suffix
  if (!at && !strncmp(s, " at ", 4)) {
    const int len = parse_time(s + 4, &ev);
    if (!len) {
      fprintf(stderr, "error: automation: bad time\n");
      return true;
    }
    ev.flags &= (uint16_t)~TPI_ASAP;
    s += 4 + len;
  }
  if (!strncmp(s, " log", 4)) {
    ev.flags |= TPI_LOG;
    s += 4;
  }
  if (*s != '\n' && *s != '\0') {
    fprintf(stderr, "error: automation: unexpected `%s'\n", s);
    return true;
  }

  if (index >= jalv->controls.n_controls) {
    fprintf(stderr, "error: control index out of range\n");
    return true;
  }
  if (ev.kind == TPI_MOD && !jalv->controls.controls[index]->is_modulatable) {
    fprintf(stderr, "error: automation: control %u takes no modulation\n", index);
    return true;
  }

  JalvAutomation* const aut = automation_for_cli(jalv);
  if (!aut) {
    fprintf(stderr, "error: automation: no ring\n");
    return true;
  }
  if (!aut->cli_claimed) {
    if (tpi_claim(aut->hdr, TPI_SLOT_CLI, (uint32_t)getpid())) {
      fprintf(stderr, "error: automation: the command line ring is taken\n");
      return true;
    }
    aut->cli_claimed = true;
  }

  ev.target = index;
  ev.value  = value;
  ev.dur_us = dur;
  if (tpi_write(aut->views[TPI_SLOT_CLI], &ev, 1U) != 1U) {
    fprintf(stderr, "error: automation: ring full\n");
  }
  return true;
}
