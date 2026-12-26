// SPDX-License-Identifier: AGPL-3.0-or-later
// The checks of core/clap-host/tests/HostTests.cpp that the Rust host's own tests had not: the fixture binary's catalog and its wire, the scan
// helper's isolation (presets, a hung index, a crash, a timeout, the memory limit), a helper that ends itself once its launcher is killed,
// the memory a plugin declares, and the oscairn.ui hints of each draft.
//
// The fixtures are the ones HostTests.cpp is given (core/clap-host/tests/Fixture.cpp, built by CMake): OSCAIRN_TEST_MEMORY is the normal one,
// OSCAIRN_TEST_SCAN the scan helper; the crash, hang and hog fixtures sit beside the normal one. Without them the tests are skipped. One test
// function runs the whole sequence, as the C++ main does, because the fixture reads its switches from the environment.
#![cfg(unix)]
use oscairn_clap_host::discovery::{decode, encode, index_presets_with_helper, inspect, scan, Plugin, Scan};
use oscairn_clap_host::Instance;
use oscairn_clap_sys::oscairn_field::*;
use oscairn_clap_sys::oscairn_icon::*;
use oscairn_clap_sys::oscairn_role::*;
use oscairn_clap_sys::oscairn_widget::*;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CLAP_PARAM_IS_HIDDEN: u32 = 1 << 2;
fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

fn fixtures() -> Option<(PathBuf, PathBuf)> {
    let normal = PathBuf::from(std::env::var_os("OSCAIRN_TEST_MEMORY")?);
    let helper = PathBuf::from(std::env::var_os("OSCAIRN_TEST_SCAN")?);
    Some((normal, helper))
}

fn beside(normal: &Path, kind: &str) -> PathBuf {
    normal.with_file_name(format!("kick-clap-fixture-{kind}.clap"))
}

fn names(plugin: &Plugin) -> String {
    plugin.presets.iter().map(|preset| format!("{};", preset.name)).collect()
}

fn scanned(roots: &[&Path], helper: &Path, timeout: Duration, preset_timeout: Duration) -> Scan {
    let roots: Vec<PathBuf> = roots.iter().map(|root| root.to_path_buf()).collect();
    scan(&roots, helper, timeout, None, ".clap", preset_timeout)
}

fn load(plugin: &Plugin, rate: f64, room: u64) -> Result<Instance, String> {
    Instance::load(&plugin.path, &plugin.id, rate, 128, false, room).map_err(|failure| failure.message)
}

/// A state folder as the C++ test makes one: the plugin's id, and one double.
fn state_of(folder: &Path, name: &str, id: &str, value: f64) -> PathBuf {
    let folder = folder.join(name);
    std::fs::create_dir_all(&folder).expect("a folder");
    std::fs::write(folder.join("plugin.id"), id).expect("the id");
    std::fs::write(folder.join("state.clap"), value.to_ne_bytes()).expect("the state");
    folder
}

#[test]
fn the_fixture_catalog_the_isolated_scan_and_the_hints_of_each_draft() {
    let Some((normal, helper)) = fixtures() else {
        eprintln!("skipped: OSCAIRN_TEST_MEMORY and OSCAIRN_TEST_SCAN name the fixture and the scan helper");
        return;
    };
    // Keeps the fixture's diagnostics alive through every unload, as the C++ test does.
    // SAFETY: dlopen of the fixture, which the host loads again below.
    unsafe {
        extern "C" {
            fn dlopen(file: *const std::ffi::c_char, flags: i32) -> *mut std::ffi::c_void;
        }
        let file = std::ffi::CString::new(normal.to_str().expect("UTF-8")).expect("no NUL");
        assert!(!dlopen(file.as_ptr(), 2).is_null(), "the fixture opens");
    }
    let scratch = std::env::temp_dir().join(format!("oscairn-host-fixtures-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).expect("a scratch folder");

    let catalog = inspect(&normal, false, None);
    assert!(catalog.failures.is_empty() && catalog.plugins.len() == 14, "every descriptor in one binary: {} plugins, {:?}", catalog.plugins.len(), catalog.failures);
    let wire = encode(&catalog).expect("encodes");
    assert_eq!(decode(&wire).expect("decodes").plugins[2].id, catalog.plugins[2].id, "the catalog's wire round trip");
    assert!(decode(b"broken").is_none() && decode(&wire[..20]).is_none(), "malformed scanner output is rejected");

    let isolated = scanned(&[&normal], &helper, ms(10_000), ms(10_000));
    assert!(isolated.plugins.len() == 14 && isolated.failures.is_empty(), "isolated scanner enumeration: {:?}", isolated.failures);
    // A scan indexes each plugin's presets, in a second helper process with its own timeout.
    let plugins = &isolated.plugins;
    assert!(plugins[2].preset_discovery && names(&plugins[2]) == "Quiet;Bright;" && plugins[2].presets[0].load_key == "quiet" && plugins[2].presets[0].kind == 1);
    assert!(names(&plugins[0]) == "Synth only;" && plugins[1].presets.is_empty(), "only the presets for each plugin");
    let decoded = decode(&encode(&isolated).expect("encodes")).expect("decodes");
    assert!(names(&decoded.plugins[2]) == "Quiet;Bright;" && decoded.plugins[2].presets[1].load_key == "bright", "presets survive the scanner's wire");

    std::env::set_var("KICK_FIXTURE_PRESETS_HANG", "1");
    let hung = scanned(&[&normal], &helper, ms(5000), ms(500));
    std::env::remove_var("KICK_FIXTURE_PRESETS_HANG");
    assert!(hung.plugins.len() == 14 && hung.plugins[2].presets.is_empty() && hung.failures.len() == 1, "a preset index that hangs leaves the plugins listed");
    assert_eq!(hung.failures[0].message, "Presets not indexed: Plugin scan timed out");

    // A loaded host indexes its own library's presets in this process; a fresh index runs in the helper, whose timeout stops a hung provider.
    let plain = load(&catalog.plugins[2], 48000.0, 0).expect("loads");
    assert_eq!(plain.presets().iter().map(|(_, name)| format!("{name};")).collect::<String>(), "Quiet;Bright;");
    std::env::set_var("KICK_FIXTURE_PRESETS_HANG", "1");
    let fresh = index_presets_with_helper(&helper, &normal, ms(500));
    std::env::remove_var("KICK_FIXTURE_PRESETS_HANG");
    assert!(fresh.as_ref().is_err_and(|why| why.contains("timed out")), "a fresh index runs in the helper, and its timeout ends it: {fresh:?}");
    let fresh = index_presets_with_helper(&helper, &normal, ms(5000)).expect("a healthy helper indexes");
    assert_eq!(names(&fresh.plugins[2]), "Quiet;Bright;");
    drop(plain);

    // A hung helper does not outlive the process that started it: killed outright, that process never runs the helper's timeout, so the
    // helper ends itself when the stdin pipe it was given closes. The fixture notes the helper's pid when the provider is asked.
    helper_ends_with_its_launcher(&normal, &helper, &scratch);

    let crashed = scanned(&[&beside(&normal, "crash")], &helper, ms(1000), ms(1000));
    assert_eq!(crashed.failures.len(), 1, "scanner crash isolation");
    assert!(crashed.failures[0].message.contains("fixture: crashing during scan"), "the plugin's error output is kept: {}", crashed.failures[0].message);
    assert_eq!(scanned(&[&beside(&normal, "hang")], &helper, ms(100), ms(100)).failures.len(), 1, "scanner timeout isolation");
    if cfg!(target_os = "linux") {
        // The scan helper limits memory on Linux (and Windows) only.
        assert_eq!(scanned(&[&beside(&normal, "hog")], &helper, ms(10_000), ms(10_000)).failures.len(), 1, "a plugin allocating 2 GiB is stopped");
    }

    // oscairn.memory (RFC 0025): asked after the state loads and before activating; refused before activating when it declares more than the room.
    let memory = load(&catalog.plugins[13], 48000.0, 0).expect("loads the memory fixture");
    let id = &catalog.plugins[13].id;
    let declared = memory.declared_memory().expect("declares");
    assert!(declared.shared_bytes == 1 << 20 && declared.context_bytes == 8 << 20 && declared.asset_bytes == 0, "its declaration at 48 kHz for its default state");
    memory.load_state(state_of(&scratch, "a", id, 0.75).to_str().expect("UTF-8")).unwrap_or_else(|failure| panic!("loads another state: {}", failure.message));
    assert_eq!(memory.declared_memory().expect("declares").context_bytes, 12 << 20, "another state, another declaration");
    memory.set_memory_room(10 << 20);
    let refused = memory.load_state(state_of(&scratch, "b", id, 1.0).to_str().expect("UTF-8")).expect_err("does not fit");
    assert!(refused.message.contains("17 MiB of memory where 10 MiB is left"), "{}", refused.message);
    assert!(load(&catalog.plugins[13], 48000.0, 4 << 20).err().is_some_and(|why| why.contains("MiB of memory")), "and so is a load");
    let wide = load(&catalog.plugins[13], 96000.0, 32 << 20).expect("loads at 96 kHz");
    assert_eq!(wide.declared_memory().expect("declares").context_bytes, 16 << 20, "at 96 kHz it declares twice the context");
    assert!(load(&catalog.plugins[0], 48000.0, 0).expect("loads").declared_memory().is_none(), "a plugin without the extension declares nothing");

    // state.cpp's CLAP part: the common state API saves a queued parameter and restores it.
    let clap = Instance::load(&normal.to_string_lossy(), "", 48000.0, 512, false, 0).unwrap_or_else(|failure| panic!("loads: {}", failure.message));
    assert!(clap.supports_state() && clap.set_parameter(7, 0.375), "CLAP state and a queued parameter");
    let saved = scratch.join("clap");
    clap.save_state(saved.to_str().expect("UTF-8")).unwrap_or_else(|failure| panic!("saves: {}", failure.message));
    assert!(clap.set_parameter(7, 0.9));
    clap.load_state(saved.to_str().expect("UTF-8")).unwrap_or_else(|failure| panic!("restores: {}", failure.message));
    assert_eq!(clap.parameter_value(7), 0.375, "CLAP opaque state restored through the common API");

    hints(&catalog.plugins[8]);
    let _ = std::fs::remove_dir_all(&scratch);
}

fn helper_ends_with_its_launcher(normal: &Path, helper: &Path, scratch: &Path) {
    extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
        fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
        #[cfg(target_os = "linux")]
        fn prctl(option: i32, argument: u64, ...) -> i32;
    }
    let log = scratch.join("asked");
    #[cfg(target_os = "linux")]
    // SAFETY: PR_SET_CHILD_SUBREAPER, so the orphaned helper comes to this process, which reaps it (a container's PID 1 may never).
    assert_eq!(unsafe { prctl(36, 1) }, 0, "become the orphaned helper's reaper");
    let mut launcher = Command::new(std::env::current_exe().expect("this program"))
        .args(["--exact", "launches_a_hung_preset_index", "--nocapture"])
        .env("OSCAIRN_LAUNCHER", "1")
        .env("OSCAIRN_LAUNCHER_BINARY", normal)
        .env("OSCAIRN_LAUNCHER_HELPER", helper)
        .env("KICK_FIXTURE_PRESETS_HANG", "1")
        .env("KICK_FIXTURE_PRESETS_LOG", &log)
        .env("OSCAIRN_PLUGIN_WRITES", scratch)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("starts a launcher");
    let began = Instant::now();
    let mut helper_pid = 0;
    while helper_pid == 0 && began.elapsed() < Duration::from_secs(5) {
        match std::fs::read_to_string(&log).ok().and_then(|text| text.split_whitespace().nth(1).and_then(|pid| pid.parse::<i32>().ok())) {
            Some(pid) => helper_pid = pid,
            None => std::thread::sleep(ms(20)),
        }
    }
    assert_ne!(helper_pid, 0, "the hung listing reached the fixture's provider");
    launcher.kill().expect("kills the launcher outright");
    let _ = launcher.wait();
    let ended = || {
        let mut status = 0;
        // SAFETY: plain calls on a pid.
        unsafe {
            if cfg!(target_os = "linux") {
                waitpid(helper_pid, &mut status, 1) == helper_pid // WNOHANG: reaped here, it has exited
            } else {
                kill(helper_pid, 0) != 0 // launchd reaps the orphan: it answers until it is gone
            }
        }
    };
    let gone = (0..50).any(|_| {
        let done = ended();
        if !done {
            std::thread::sleep(ms(100));
        }
        done
    });
    #[cfg(target_os = "linux")]
    // SAFETY: as above, turned off again.
    unsafe {
        prctl(36, 0);
    }
    assert!(gone, "the helper ends itself once its launcher is killed");
}

/// The launcher the test above kills: it asks the helper for a hung index and waits for it.
#[test]
fn launches_a_hung_preset_index() {
    if std::env::var_os("OSCAIRN_LAUNCHER").is_none() {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("OSCAIRN_LAUNCHER_BINARY").expect("the binary"));
    let helper = PathBuf::from(std::env::var_os("OSCAIRN_LAUNCHER_HELPER").expect("the helper"));
    let _ = index_presets_with_helper(&helper, &binary, Duration::from_secs(30));
}

/// oscairn.ui hints, kept only where they fit their parameter; each draft the fixture offers is still read.
fn hints(stepped: &Plugin) {
    fn hint(plugin: &Instance, id: u32) -> oscairn_clap_host::Parameter {
        plugin.parameters(|all| all.iter().find(|parameter| parameter.id == id).cloned()).unwrap_or_else(|| panic!("no parameter {id}"))
    }
    let missing = |plugin: &Instance, id: u32| plugin.parameters(|all| !all.iter().any(|parameter| parameter.id == id));
    let hinted = load(stepped, 48000.0, 0).expect("loads the stepped fixture");
    let (seven, eight, nine) = (hint(&hinted, 7), hint(&hinted, 8), hint(&hinted, 9));
    assert!(seven.widget == OSCAIRN_WIDGET_RANGE && seven.range_high == 99 && seven.priority == 1, "a range with its high parameter");
    assert!(eight.widget == OSCAIRN_WIDGET_SWITCH && eight.priority == 2 && eight.group == 5 && nine.group == 5, "a switch on two values; a group kept");
    assert!(nine.widget == OSCAIRN_WIDGET_AUTO && nine.priority == 3, "a switch on five values is the host's choice; its priority stays");
    assert!(seven.role == OSCAIRN_ROLE_CUTOFF && eight.role == OSCAIRN_ROLE_NONE, "a declared role");
    assert!(eight.view == 1 && eight.field == OSCAIRN_FIELD_TIME_1 && eight.index == 2 && nine.view == 1 && nine.field == OSCAIRN_FIELD_ALGORITHM, "views");
    assert!(eight.seconds == [0.25, 2.0] && nine.seconds.is_empty() && seven.seconds.is_empty(), "a time field's seconds at each of its values");
    assert!(seven.view == 0 && seven.field == 0, "no view where none is declared");
    assert!(nine.algorithms.len() == 5 && nine.algorithms[1][0] == 2 && nine.algorithms[1][8] == 1 && nine.algorithms[0][8] == 3, "the algorithm's routing");
    assert!(nine.algorithms[0][9] == 2 && nine.algorithms[0][10] == 2 && eight.algorithms.is_empty());
    assert!(missing(&hinted, 99) || hint(&hinted, 99).widget == OSCAIRN_WIDGET_AUTO, "an unknown widget is the host's choice");

    // A mode that hides a parameter: an info rescan, taken in place.
    let revision = hinted.revision();
    let (mut left, mut right) = ([0f32; 64], [0f32; 64]);
    let outputs = [left.as_mut_ptr(), right.as_mut_ptr()];
    assert!(hinted.set_parameter(9, 3.0));
    // SAFETY: this thread is the one audio thread; two output buffers of 64 frames, no inputs or events.
    assert!(unsafe { hinted.process(std::ptr::null(), 0, outputs.as_ptr(), 2, 64, std::ptr::null(), 0, std::ptr::null()) }, "chooses the mode");
    for _ in 0..4 {
        hinted.service();
        std::thread::sleep(ms(2));
    }
    let eight = hint(&hinted, 8);
    assert!(eight.flags & CLAP_PARAM_IS_HIDDEN != 0 && eight.group == 5 && hinted.revision() > revision && hinted.parameter_value(9) == 3.0, "an info rescan hides the toggle and keeps its hint and the values");
    // SAFETY: as above.
    assert!(unsafe { hinted.process(std::ptr::null(), 0, outputs.as_ptr(), 2, 64, std::ptr::null(), 0, std::ptr::null()) }, "and the plugin plays on");
    drop(hinted);

    // Built against draft 3: its hints and roles, and no views.
    std::env::set_var("KICK_FIXTURE_UI_DRAFT_3", "1");
    let older = load(stepped, 48000.0, 0).expect("loads the stepped fixture offering draft 3");
    std::env::remove_var("KICK_FIXTURE_UI_DRAFT_3");
    let (seven, eight, nine) = (hint(&older, 7), hint(&older, 8), hint(&older, 9));
    assert!(seven.widget == OSCAIRN_WIDGET_RANGE && seven.role == OSCAIRN_ROLE_CUTOFF && eight.group == 5 && eight.view == 0 && nine.field == 0 && nine.algorithms.is_empty(), "draft 3");
    // Built against draft 4: views, and no seconds(); the times from its value texts' units.
    std::env::set_var("KICK_FIXTURE_UI_DRAFT_4", "1");
    let four = load(stepped, 48000.0, 0).expect("loads the stepped fixture offering draft 4");
    std::env::remove_var("KICK_FIXTURE_UI_DRAFT_4");
    let (eight, nine) = (hint(&four, 8), hint(&four, 9));
    assert!(eight.field == OSCAIRN_FIELD_TIME_1 && nine.algorithms.len() == 5 && eight.seconds == [0.25, 1.5], "draft 4: its views, and its times from value texts with units");
    // Indexes past eight: a zone's or an element's, up to 32, stay in their view; an operator's, and any past 32, leave it.
    std::env::set_var("KICK_FIXTURE_UI_INDEX", "1");
    let wide = load(stepped, 48000.0, 0).expect("loads the stepped fixture with indexes past eight");
    std::env::remove_var("KICK_FIXTURE_UI_INDEX");
    let (seven, eight, nine) = (hint(&wide, 7), hint(&wide, 8), hint(&wide, 9));
    assert!(seven.view == 3 && seven.field == OSCAIRN_FIELD_KEY_LOW && seven.index == 12 && eight.view == 3 && eight.index == 32, "a zone's index 12 and 32 are kept");
    assert!(nine.view == 0 && nine.field == 0 && nine.index == 0, "an operator's 12 leaves the view");
    // Built against draft 5: seconds(), and no tabs or icons.
    std::env::set_var("KICK_FIXTURE_UI_DRAFT_5", "1");
    let five = load(stepped, 48000.0, 0).expect("loads the stepped fixture offering draft 5");
    let (eight, nine) = (hint(&five, 8), hint(&five, 9));
    assert!(eight.field == OSCAIRN_FIELD_TIME_1 && nine.algorithms.len() == 5 && eight.seconds == [0.25, 2.0], "draft 5: its views and its times from seconds()");
    // The pages, tabs and icons it declares are draft 6's: a draft 5 plugin's members past seconds() are not read.
    std::env::set_var("KICK_FIXTURE_UI_TABS", "1");
    let prefix = load(stepped, 48000.0, 0).expect("loads the stepped fixture offering draft 5 and tabs");
    assert!(prefix.descriptor(|d| d.editor.tabs.is_empty() && d.editor.params.is_empty()), "draft 5 has no tabs or icons to read");
    std::env::remove_var("KICK_FIXTURE_UI_DRAFT_5");
    let six = load(stepped, 48000.0, 0).expect("loads the stepped fixture declaring tabs and icons");
    let tabs = || six.descriptor(|d| d.editor.tabs.iter().map(|(id, parent, name)| format!("{id}<{parent} {};", name.to_string_lossy())).collect::<String>());
    assert_eq!(tabs(), "1<0 Tone;11<1 Switch;2<0 Drive;12<1 Modes;", "the pages and tabs in the plugin's order, without the entry it has none for");
    let icons = [OSCAIRN_ICON_SINE, OSCAIRN_ICON_SAW, 0, OSCAIRN_ICON_NOISE, 0].map(|i| i as u8).to_vec();
    assert_eq!(
        six.descriptor(|d| d.editor.params.clone()),
        [(7, 1, vec![]), (8, 11, vec![]), (9, 12, icons)],
        "on a page, on a tab, and an icon per value (none for one unknown or not given); none asked for a continuous one, one placed nowhere left out"
    );
    // An info rescan, as a model load makes: the new default and tab name are taken in place, the value kept.
    assert_eq!(hint(&six, 8).default_value, 0.0, "the Toggle's default at first");
    let was = six.revision();
    assert!(six.set_parameter(9, 3.0));
    // SAFETY: as above.
    assert!(unsafe { six.process(std::ptr::null(), 0, outputs.as_ptr(), 2, 64, std::ptr::null(), 0, std::ptr::null()) }, "chooses mode 3");
    for _ in 0..4 {
        six.service();
        std::thread::sleep(ms(2));
    }
    assert!(six.revision() > was && hint(&six, 8).default_value == 1.0 && six.parameter_value(8) == 0.0, "an info rescan brings the mode's default and keeps the value");
    assert_eq!(tabs(), "1<0 Tone;11<1 Switch;2<0 Drive;12<1 Mode 3;", "and the tabs are read again");
    std::env::remove_var("KICK_FIXTURE_UI_TABS");
}
