// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: ISC

// AnyValue (src/any_value.c): every transition between inline values (at most
// sizeof(void*) bytes) and allocated ones. An inline value growing into an
// allocated one realloc()ed the inline bytes as a pointer (jalv crashed when
// zynthian set Ratatouille's model path after the plugin had reported "None").
// Run under valgrind or ASan to see leaks too.

#undef NDEBUG

#include "any_value.h"

#include <assert.h>
#include <stdint.h>
#include <string.h>

enum { STRING = 1U, FLOAT = 2U, LONG = 3U };

static const char* const LONG_PATH =
  "/usr/share/zynthian/zynthian-data/files/Neural Models/Jason Z/"
  "Jason Z KSR CERES - light blue channel - all noon EQ.nam";

static void
set_string(AnyValue* const value, const char* const string)
{
  const uint32_t size = (uint32_t)strlen(string) + 1U;
  assert(!any_value_set(value, size, STRING, string));
  assert(value->size == size);
  assert(value->type == STRING);
  assert(!strcmp((const char*)any_value_data(value), string));
}

static void
set_float(AnyValue* const value, const float number)
{
  assert(!any_value_set(value, sizeof(float), FLOAT, &number));
  float out = 0.0f;
  memcpy(&out, any_value_data(value), sizeof(float));
  assert(out == number);
}

static void
set_long(AnyValue* const value, const int64_t number)
{
  assert(!any_value_set(value, sizeof(int64_t), LONG, &number));
  int64_t out = 0;
  memcpy(&out, any_value_data(value), sizeof(int64_t));
  assert(out == number);
}

int
main(void)
{
  AnyValue value = {0U, 0U, {0U}};

  // Null to allocated (the case that always worked: realloc(NULL))
  set_string(&value, LONG_PATH);
  any_value_reset(&value);

  // Inline strings to allocated: zynthian's "None" and "_" paths, then a file
  set_string(&value, "None");
  set_string(&value, LONG_PATH);
  set_string(&value, "_");
  set_string(&value, LONG_PATH);

  // A float to allocated, and back
  set_float(&value, 0.75f);
  set_string(&value, LONG_PATH);
  set_float(&value, -16.0f);

  // Exactly sizeof(void*) bytes after an allocated value: inline, the
  // allocation freed (else a leak)
  set_string(&value, LONG_PATH);
  set_long(&value, INT64_C(0x0123456789ABCDEF));
  set_string(&value, "1234567"); // 8 bytes with the terminator
  set_string(&value, LONG_PATH);
  set_string(&value, "1234567");

  // Growing and shrinking allocated values
  set_string(&value, "/a/path/longer.wav");
  set_string(&value, LONG_PATH);
  set_string(&value, "/a/path/longer.wav");
  set_string(&value, LONG_PATH);

  any_value_reset(&value);
  assert(!value.size && !value.type && !value.value.number);
  return 0;
}
