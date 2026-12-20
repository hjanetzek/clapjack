// Copyright 2026 zynthian contributors
// SPDX-License-Identifier: ISC

// See locale-probe.ttl: switches the process to the user's locale (as old
// JUCE plugins do) and copies its input control to its output.

#include <lv2/core/lv2.h>

#include <locale.h>
#include <stdlib.h>

typedef struct {
  const float* value;
  float*       echo;
} Probe;

static LV2_Handle
instantiate(const LV2_Descriptor*     descriptor,
            double                    rate,
            const char*               bundle_path,
            const LV2_Feature* const* features)
{
  (void)descriptor;
  (void)rate;
  (void)bundle_path;
  (void)features;

  // What juce::SystemStats::getUserLanguage() leaves behind
  setlocale(LC_ALL, "");

  return (LV2_Handle)calloc(1, sizeof(Probe));
}

static void
connect_port(LV2_Handle instance, uint32_t port, void* data)
{
  Probe* const probe = (Probe*)instance;
  if (port == 0U) {
    probe->value = (const float*)data;
  } else if (port == 1U) {
    probe->echo = (float*)data;
  }
}

static void
run(LV2_Handle instance, uint32_t n_samples)
{
  (void)n_samples;
  Probe* const probe = (Probe*)instance;
  if (probe->value && probe->echo) {
    *probe->echo = *probe->value;
  }
}

static void
cleanup(LV2_Handle instance)
{
  free(instance);
}

static const LV2_Descriptor descriptor = {"urn:jalv-test:locale-probe",
                                          instantiate,
                                          connect_port,
                                          NULL,
                                          run,
                                          NULL,
                                          cleanup,
                                          NULL};

LV2_SYMBOL_EXPORT const LV2_Descriptor*
lv2_descriptor(uint32_t index)
{
  return index == 0U ? &descriptor : NULL;
}
