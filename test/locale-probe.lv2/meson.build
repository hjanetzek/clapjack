# Copyright 2026 zynthian contributors
# SPDX-License-Identifier: ISC

# locale-probe.lv2: a test plugin that switches the process locale (built here as a
# bundle: LV2_PATH=<build>/test)

probe_module = shared_module(
  'locale_probe',
  files('locale_probe.c'),
  dependencies: [lv2_dep],
  name_prefix: '',
  install: false,
)

probe_config = configuration_data()
probe_config.set('LIB_EXT', '.' + probe_module.full_path().split('.')[-1])

configure_file(
  configuration: probe_config,
  input: files('manifest.ttl.in'),
  output: 'manifest.ttl',
)

configure_file(
  copy: true,
  input: files('locale-probe.ttl'),
  output: 'locale-probe.ttl',
)
