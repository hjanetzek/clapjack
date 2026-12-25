# Copyright 2019-2025 David Robillard <d@drobilla.net>
# SPDX-License-Identifier: 0BSD OR ISC

########
# Lint #
########

all_sources = (
  common_sources + files(
    '../src/attributes.h',
    '../src/backend.h',
    '../src/comm.h',
    '../src/console/jalv_console.c',
    '../src/control.h',
    '../src/dumper.h',
    '../src/features.h',
    '../src/frontend.h',
    '../src/gtk/jalv_gtk.c',
    '../src/jack.c',
    '../src/jack_impl.h',
    '../src/jack_internal.c',
    '../src/jalv.h',
    '../src/jalv_config.h',
    '../src/log.h',
    '../src/lv2_evbuf.h',
    '../src/macros.h',
    '../src/mapper.h',
    '../src/nodes.h',
    '../src/options.h',
    '../src/port.h',
    '../src/portaudio.c',
    '../src/process.h',
    '../src/process_setup.h',
    '../src/qt/jalv_qt.cpp',
    '../src/qt/jalv_qt.hpp',
    '../src/query.h',
    '../src/settings.h',
    '../src/state.h',
    '../src/string_utils.h',
    '../src/symap.h',
    '../src/types.h',
    '../src/urids.h',
    '../src/worker.h',
  )
)

if get_option('lint')
  if not meson.is_subproject()
    # Check release metadata
    autoship = find_program('autoship', required: get_option('tests'))
    if autoship.found()
      test(
        'autoship',
        autoship,
        args: ['test', jalv_src_root],
        suite: 'data',
      )
    endif

    # Validate MetaInfo file
    metainfo_file = files('../net.drobilla.jalv.metainfo.xml')
    appstreamcli = find_program('appstreamcli', required: false)
    if appstreamcli.found()
      test(
        'metainfo',
        appstreamcli,
        args: ['validate', '--no-net', '--pedantic', metainfo_file],
      )
    endif

    # Check code with cppcheck
    cppcheck = find_program('cppcheck', required: false)
    if cppcheck.found()
      compdb_path = join_paths(jalv_build_root, 'compile_commands.json')
      suppress_path = join_paths(jalv_src_root, '.suppress.cppcheck')
      test(
        'cppcheck',
        cppcheck,
        args: [
          '--enable=warning,style,performance,portability',
          '--error-exitcode=1',
          '--project=' + compdb_path,
          '--suppressions-list=' + suppress_path,
          '-DZIX_DISABLE_EFFECT_WARNINGS=',
          '-DZIX_RESTORE_WARNINGS=',
          '-q',
          ['-i', jalv_build_root],
        ],
        suite: 'code',
      )
    endif
  endif

  # Check licensing metadata
  reuse = find_program('reuse', required: false)
  if reuse.found()
    test(
      'REUSE',
      reuse,
      args: ['--root', jalv_src_root, 'lint'],
      suite: 'data',
    )
  endif

  # Check code formatting
  clang_format = find_program('clang-format', required: false)
  if clang_format.found()
    test(
      'format',
      clang_format,
      args: ['--Werror', '--dry-run'] + all_sources,
      suite: 'code',
    )
  endif
endif

##############
# Unit Tests #
##############

test(
  'test_symap',
  executable(
    'test_symap',
    files('../src/symap.c'),
    c_args: c_suppressions + ['-DSYMAP_STANDALONE'],
    dependencies: [zix_dep],
  ),
)

# AnyValue: the transitions between inline and allocated values
test(
  'test_any_value',
  executable(
    'test_any_value',
    files('test_any_value.c', '../src/any_value.c'),
    # -iquote: src/features.h would shadow glibc's <features.h>
    c_args: c_suppressions + ['-iquote', meson.project_source_root() / 'src'],
    dependencies: [lilv_dep, lv2_dep],
  ),
  suite: 'unit',
)

# zynthian: timed parameter input (src/tpi.h): rings and time mapping, plain C11
foreach test_name : ['test_tpi_ring', 'test_tpi_time']
  test(
    test_name,
    executable(
      test_name,
      files(test_name + '.c'),
      # -iquote: src/features.h would shadow glibc's <features.h>
      c_args: ['-std=c11', '-D_POSIX_C_SOURCE=200809L',
               '-iquote', meson.project_source_root() / 'src'],
      dependencies: [m_dep, thread_dep],
    ),
    suite: 'unit',
    timeout: 120,
  )
endforeach

# The test plugin of the timed automation, for the end-to-end test
subdir('tpi-probe.lv2')
subdir('locale-probe.lv2')

# clapjack: the note ring's reader (src/clap_notes.c) against zynring.h's own producer and encoders
if build_clap
  test(
    'test_clap_notes',
    executable(
      'test_clap_notes',
      files('test_clap_notes.c', '../src/clap_notes.c'),
      c_args: ['-D_GNU_SOURCE', '-iquote', meson.project_source_root() / 'src'],
      dependencies: [clapjack_host_dep, m_dep, thread_dep],
    ),
    suite: 'unit',
  )
endif
