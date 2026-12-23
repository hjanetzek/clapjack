// Copyright 2007-2025 David Robillard <d@drobilla.net>
// SPDX-License-Identifier: ISC

#include "backend.h"
#include "frontend.h"
#include "jalv.h"
#include "jalv_config.h"
#include "types.h"
#include "zynthian.h"

#include "clap_plugin.h"

#include <zix/sem.h>

#include <signal.h>
#include <stdlib.h>

static ZixSem* exit_sem = NULL;

static void
signal_handler(const int sig)
{
  if (exit_sem && (sig == SIGINT || sig == SIGTERM)) {
    zyn_exit_timeout_start(); // zynthian: the exit may take 2 s
    zix_sem_post(exit_sem);
  }
}

static void
setup_signals(Jalv* const jalv)
{
  exit_sem = &jalv->done;
  zyn_exit_timeout_init();

#if !defined(_WIN32) && USE_SIGACTION
  struct sigaction action;
  sigemptyset(&action.sa_mask);
  action.sa_flags   = 0;
  action.sa_handler = signal_handler;
  sigaction(SIGINT, &action, NULL);
  sigaction(SIGTERM, &action, NULL);
#else
  // May not work in combination with fgets in the console interface
  signal(SIGINT, signal_handler);
  signal(SIGTERM, signal_handler);
#endif
}

int
main(int argc, char** argv)
{
  // zynthian: numbers in the C locale in this thread, whatever plugins do to
  // the process locale
  zyn_use_c_numeric_locale();

  // clapjack: --scan, --describe and the scan's helper run without a plugin or JACK
  const int tool = clapjack_tool(argc, (const char* const*)argv);
  if (tool >= 0) {
    return tool;
  }

  Jalv jalv = {.backend = jalv_backend_allocate()};
  jalv_init(&jalv, argc, argv);
  setup_signals(&jalv);

  int rc = jalv_frontend_init(&jalv);
  if (!rc) {
    rc = jalv_frontend_run(&jalv);
  }

  jalv_frontend_close(&jalv);

  // -h, -V: done, not failed (the frontend's early exit marker is negative: _exit() made it 81)
  if (rc == JALV_EARLY_EXIT_STATUS) {
    rc = 0;
  }

  // zynthian: stop what has effects outside the process and _exit(), without
  // freeing everything (jalv_close(), as the internal client does)
  zyn_quick_exit(&jalv, rc);
}
