// The CLAP host's C types (first made by bindgen from the C++ host's header, deleted since; kept by hand now).
#![allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    unused_imports,
    clippy::all,
    clippy::undocumented_unsafe_blocks,
    unpredictable_function_pointer_comparisons
)]
use clap_sys::entry::clap_plugin_entry as clap_plugin_entry_t;
use clap_sys::events::clap_event_transport as clap_event_transport_t;
use oscairn_clap_sys::{
    oscairn_asset_ref_t, oscairn_hardware_accelerator_t, oscairn_hardware_job_t, oscairn_hardware_lease_t, oscairn_hardware_request_t,
    oscairn_hardware_result_t, oscairn_item_t, oscairn_sample_location_t,
};
use oscairn_clap_sys::{oscairn_effect_resources_t, oscairn_memory_t, oscairn_sound_context_info_t, oscairn_sound_parameter_t};
use oscairn_clap_sys::{oscairn_voice_budget_context_t, oscairn_voice_budget_note_t};
pub type oscairn_clap_host = crate::Host;
/// kick::clap::Statistics, field for field (Host.h says what each counts).
#[repr(C)]
#[derive(Copy, Clone, PartialEq)]
pub struct oscairn_clap_statistics {
    pub blocks: u64,
    pub droppedEvents: u64,
    pub processErrors: u64,
    pub lastMicroseconds: f64,
    pub maximumMicroseconds: f64,
    pub deadlineMisses: u64,
    pub controlSilences: u64,
    pub idleBlocks: u64,
    pub restarts: u64,
    pub lateBlocks: u64,
    pub silentBlocks: u64,
    pub allowanceMicroseconds: f64,
    pub busyBlocks: u64,
    pub missPanics: u64,
    pub minorFaults: u64,
    pub majorFaults: u64,
    pub involuntarySwitches: u64,
    pub calledBlocks: u64,
    pub restedBlocks: u64,
    pub cpuMicroseconds: f64,
}
#[allow(clippy::unnecessary_operation, clippy::identity_op)]
const _: () = {
    ["Size of oscairn_clap_statistics"][::core::mem::size_of::<oscairn_clap_statistics>() - 160usize];
    ["Alignment of oscairn_clap_statistics"][::core::mem::align_of::<oscairn_clap_statistics>() - 8usize];
    ["Offset of field: oscairn_clap_statistics::blocks"][::core::mem::offset_of!(oscairn_clap_statistics, blocks) - 0usize];
    ["Offset of field: oscairn_clap_statistics::droppedEvents"][::core::mem::offset_of!(oscairn_clap_statistics, droppedEvents) - 8usize];
    ["Offset of field: oscairn_clap_statistics::processErrors"][::core::mem::offset_of!(oscairn_clap_statistics, processErrors) - 16usize];
    ["Offset of field: oscairn_clap_statistics::lastMicroseconds"][::core::mem::offset_of!(oscairn_clap_statistics, lastMicroseconds) - 24usize];
    ["Offset of field: oscairn_clap_statistics::maximumMicroseconds"][::core::mem::offset_of!(oscairn_clap_statistics, maximumMicroseconds) - 32usize];
    ["Offset of field: oscairn_clap_statistics::deadlineMisses"][::core::mem::offset_of!(oscairn_clap_statistics, deadlineMisses) - 40usize];
    ["Offset of field: oscairn_clap_statistics::controlSilences"][::core::mem::offset_of!(oscairn_clap_statistics, controlSilences) - 48usize];
    ["Offset of field: oscairn_clap_statistics::idleBlocks"][::core::mem::offset_of!(oscairn_clap_statistics, idleBlocks) - 56usize];
    ["Offset of field: oscairn_clap_statistics::restarts"][::core::mem::offset_of!(oscairn_clap_statistics, restarts) - 64usize];
    ["Offset of field: oscairn_clap_statistics::lateBlocks"][::core::mem::offset_of!(oscairn_clap_statistics, lateBlocks) - 72usize];
    ["Offset of field: oscairn_clap_statistics::silentBlocks"][::core::mem::offset_of!(oscairn_clap_statistics, silentBlocks) - 80usize];
    ["Offset of field: oscairn_clap_statistics::allowanceMicroseconds"][::core::mem::offset_of!(oscairn_clap_statistics, allowanceMicroseconds) - 88usize];
    ["Offset of field: oscairn_clap_statistics::busyBlocks"][::core::mem::offset_of!(oscairn_clap_statistics, busyBlocks) - 96usize];
    ["Offset of field: oscairn_clap_statistics::missPanics"][::core::mem::offset_of!(oscairn_clap_statistics, missPanics) - 104usize];
    ["Offset of field: oscairn_clap_statistics::minorFaults"][::core::mem::offset_of!(oscairn_clap_statistics, minorFaults) - 112usize];
    ["Offset of field: oscairn_clap_statistics::majorFaults"][::core::mem::offset_of!(oscairn_clap_statistics, majorFaults) - 120usize];
    ["Offset of field: oscairn_clap_statistics::involuntarySwitches"][::core::mem::offset_of!(oscairn_clap_statistics, involuntarySwitches) - 128usize];
    ["Offset of field: oscairn_clap_statistics::calledBlocks"][::core::mem::offset_of!(oscairn_clap_statistics, calledBlocks) - 136usize];
    ["Offset of field: oscairn_clap_statistics::restedBlocks"][::core::mem::offset_of!(oscairn_clap_statistics, restedBlocks) - 144usize];
    ["Offset of field: oscairn_clap_statistics::cpuMicroseconds"][::core::mem::offset_of!(oscairn_clap_statistics, cpuMicroseconds) - 152usize];
};
/// Where plugins resolve sound assets (kick::clap::AssetResolver, RFC 0009), as oscairn.assets answers a plugin (oscairn-
/// clap/assets.h) once the host checked the thread and the arguments: a failure's reason written into message.
#[repr(C)]
#[derive(Copy, Clone, PartialEq)]
pub struct oscairn_clap_assets {
    pub context: *mut ::core::ffi::c_void,
    pub resolve: ::core::option::Option<
        unsafe extern "C" fn(
            context: *mut ::core::ffi::c_void,
            ref_: *mut oscairn_asset_ref_t,
            path: *mut ::core::ffi::c_char,
            path_capacity: u32,
            message: *mut ::core::ffi::c_char,
            message_capacity: u32,
        ) -> bool,
    >,
    pub library_root: ::core::option::Option<
        unsafe extern "C" fn(
            context: *mut ::core::ffi::c_void,
            library: *const ::core::ffi::c_char,
            min_version: *const ::core::ffi::c_char,
            path: *mut ::core::ffi::c_char,
            path_capacity: u32,
        ) -> bool,
    >,
    pub create: ::core::option::Option<
        unsafe extern "C" fn(
            context: *mut ::core::ffi::c_void,
            file: *const ::core::ffi::c_char,
            ref_: *mut oscairn_asset_ref_t,
            message: *mut ::core::ffi::c_char,
            message_capacity: u32,
        ) -> bool,
    >,
    pub resolve_sample: ::core::option::Option<
        unsafe extern "C" fn(
            context: *mut ::core::ffi::c_void,
            ref_: *const oscairn_asset_ref_t,
            path: *mut ::core::ffi::c_char,
            path_capacity: u32,
            location: *mut oscairn_sample_location_t,
            message: *mut ::core::ffi::c_char,
            message_capacity: u32,
        ) -> bool,
    >,
    /// RFC 0052 (draft 5's list): the installed library items of `type` (1 to 128 bytes) whose document version is at
    /// most max_version (0: any), as the control layer's assets.items lists them, written into items, at most capacity;
    /// returns how many it wrote. Any thread (a worker's request may come from a restart's), so it reads what the control
    /// layer published, never the library itself. Its own context: the control layer's, not the store's. Null: no items.
    /// Each other member null: that call fails, as with no store.
    pub items_context: *mut ::core::ffi::c_void,
    pub items: ::core::option::Option<
        unsafe extern "C" fn(
            items_context: *mut ::core::ffi::c_void,
            type_: *const ::core::ffi::c_char,
            max_version: u32,
            items: *mut oscairn_item_t,
            capacity: u32,
        ) -> u32,
    >,
}
#[allow(clippy::unnecessary_operation, clippy::identity_op)]
const _: () = {
    ["Size of oscairn_clap_assets"][::core::mem::size_of::<oscairn_clap_assets>() - 56usize];
    ["Alignment of oscairn_clap_assets"][::core::mem::align_of::<oscairn_clap_assets>() - 8usize];
    ["Offset of field: oscairn_clap_assets::context"][::core::mem::offset_of!(oscairn_clap_assets, context) - 0usize];
    ["Offset of field: oscairn_clap_assets::resolve"][::core::mem::offset_of!(oscairn_clap_assets, resolve) - 8usize];
    ["Offset of field: oscairn_clap_assets::library_root"][::core::mem::offset_of!(oscairn_clap_assets, library_root) - 16usize];
    ["Offset of field: oscairn_clap_assets::create"][::core::mem::offset_of!(oscairn_clap_assets, create) - 24usize];
    ["Offset of field: oscairn_clap_assets::resolve_sample"][::core::mem::offset_of!(oscairn_clap_assets, resolve_sample) - 32usize];
    ["Offset of field: oscairn_clap_assets::items_context"][::core::mem::offset_of!(oscairn_clap_assets, items_context) - 40usize];
    ["Offset of field: oscairn_clap_assets::items"][::core::mem::offset_of!(oscairn_clap_assets, items) - 48usize];
};
/// The process's accelerators (oscairn.hardware, RFC 0004), kick::clap::HardwareAccess's calls on its context: owner is
/// the plugin's host, epoch its activation.
#[repr(C)]
#[derive(Copy, Clone, PartialEq)]
pub struct oscairn_clap_hardware {
    pub context: *mut ::core::ffi::c_void,
    pub count: ::core::option::Option<unsafe extern "C" fn(context: *mut ::core::ffi::c_void) -> u32>,
    pub get:
        ::core::option::Option<unsafe extern "C" fn(context: *mut ::core::ffi::c_void, index: u32, accelerator: *mut oscairn_hardware_accelerator_t) -> bool>,
    pub supports: ::core::option::Option<unsafe extern "C" fn(context: *mut ::core::ffi::c_void, index: u32, operation: *const ::core::ffi::c_char) -> bool>,
    pub reserve: ::core::option::Option<
        unsafe extern "C" fn(
            context: *mut ::core::ffi::c_void,
            owner: *const ::core::ffi::c_void,
            index: u32,
            request: *const oscairn_hardware_request_t,
            lease: *mut oscairn_hardware_lease_t,
        ) -> i32,
    >,
    pub release: ::core::option::Option<unsafe extern "C" fn(context: *mut ::core::ffi::c_void, owner: *const ::core::ffi::c_void, lease: u32)>,
    pub release_all: ::core::option::Option<unsafe extern "C" fn(context: *mut ::core::ffi::c_void, owner: *const ::core::ffi::c_void)>,
    pub submit: ::core::option::Option<
        unsafe extern "C" fn(
            context: *mut ::core::ffi::c_void,
            owner: *const ::core::ffi::c_void,
            epoch: u32,
            lease: u32,
            job: *const oscairn_hardware_job_t,
        ) -> i32,
    >,
    pub collect: ::core::option::Option<
        unsafe extern "C" fn(
            context: *mut ::core::ffi::c_void,
            owner: *const ::core::ffi::c_void,
            epoch: u32,
            lease: u32,
            result: *mut oscairn_hardware_result_t,
        ) -> i32,
    >,
}
#[allow(clippy::unnecessary_operation, clippy::identity_op)]
const _: () = {
    ["Size of oscairn_clap_hardware"][::core::mem::size_of::<oscairn_clap_hardware>() - 72usize];
    ["Alignment of oscairn_clap_hardware"][::core::mem::align_of::<oscairn_clap_hardware>() - 8usize];
    ["Offset of field: oscairn_clap_hardware::context"][::core::mem::offset_of!(oscairn_clap_hardware, context) - 0usize];
    ["Offset of field: oscairn_clap_hardware::count"][::core::mem::offset_of!(oscairn_clap_hardware, count) - 8usize];
    ["Offset of field: oscairn_clap_hardware::get"][::core::mem::offset_of!(oscairn_clap_hardware, get) - 16usize];
    ["Offset of field: oscairn_clap_hardware::supports"][::core::mem::offset_of!(oscairn_clap_hardware, supports) - 24usize];
    ["Offset of field: oscairn_clap_hardware::reserve"][::core::mem::offset_of!(oscairn_clap_hardware, reserve) - 32usize];
    ["Offset of field: oscairn_clap_hardware::release"][::core::mem::offset_of!(oscairn_clap_hardware, release) - 40usize];
    ["Offset of field: oscairn_clap_hardware::release_all"][::core::mem::offset_of!(oscairn_clap_hardware, release_all) - 48usize];
    ["Offset of field: oscairn_clap_hardware::submit"][::core::mem::offset_of!(oscairn_clap_hardware, submit) - 56usize];
    ["Offset of field: oscairn_clap_hardware::collect"][::core::mem::offset_of!(oscairn_clap_hardware, collect) - 64usize];
};
pub const OSCAIRN_CLAP_RUNTIME_ERROR: _bindgen_ty_23 = 1;
pub const OSCAIRN_CLAP_INVALID_ARGUMENT: _bindgen_ty_23 = 2;
pub type _bindgen_ty_23 = ::core::ffi::c_uint;
/// kick::clap::Preset: kind 1 inside the plugin, 0 a file at location.
#[repr(C)]
#[derive(Copy, Clone, PartialEq)]
pub struct oscairn_clap_preset {
    pub name: *const ::core::ffi::c_char,
    pub kind: u32,
    pub location: *const ::core::ffi::c_char,
    pub load_key: *const ::core::ffi::c_char,
}
#[allow(clippy::unnecessary_operation, clippy::identity_op)]
const _: () = {
    ["Size of oscairn_clap_preset"][::core::mem::size_of::<oscairn_clap_preset>() - 32usize];
    ["Alignment of oscairn_clap_preset"][::core::mem::align_of::<oscairn_clap_preset>() - 8usize];
    ["Offset of field: oscairn_clap_preset::name"][::core::mem::offset_of!(oscairn_clap_preset, name) - 0usize];
    ["Offset of field: oscairn_clap_preset::kind"][::core::mem::offset_of!(oscairn_clap_preset, kind) - 8usize];
    ["Offset of field: oscairn_clap_preset::location"][::core::mem::offset_of!(oscairn_clap_preset, location) - 16usize];
    ["Offset of field: oscairn_clap_preset::load_key"][::core::mem::offset_of!(oscairn_clap_preset, load_key) - 24usize];
};
/// kick::clap::AssetReference.
#[repr(C)]
#[derive(Copy, Clone, PartialEq)]
pub struct oscairn_clap_asset {
    pub library: *const ::core::ffi::c_char,
    pub path: *const ::core::ffi::c_char,
    pub sha256: *const ::core::ffi::c_char,
    pub optional: bool,
}
#[allow(clippy::unnecessary_operation, clippy::identity_op)]
const _: () = {
    ["Size of oscairn_clap_asset"][::core::mem::size_of::<oscairn_clap_asset>() - 32usize];
    ["Alignment of oscairn_clap_asset"][::core::mem::align_of::<oscairn_clap_asset>() - 8usize];
    ["Offset of field: oscairn_clap_asset::library"][::core::mem::offset_of!(oscairn_clap_asset, library) - 0usize];
    ["Offset of field: oscairn_clap_asset::path"][::core::mem::offset_of!(oscairn_clap_asset, path) - 8usize];
    ["Offset of field: oscairn_clap_asset::sha256"][::core::mem::offset_of!(oscairn_clap_asset, sha256) - 16usize];
    ["Offset of field: oscairn_clap_asset::optional"][::core::mem::offset_of!(oscairn_clap_asset, optional) - 24usize];
};
/// kick::clap::Port.
#[repr(C)]
#[derive(Copy, Clone, PartialEq)]
pub struct oscairn_clap_port {
    pub id: u32,
    pub name: *const ::core::ffi::c_char,
    pub channels: u32,
    pub flags: u32,
}
#[allow(clippy::unnecessary_operation, clippy::identity_op)]
const _: () = {
    ["Size of oscairn_clap_port"][::core::mem::size_of::<oscairn_clap_port>() - 24usize];
    ["Alignment of oscairn_clap_port"][::core::mem::align_of::<oscairn_clap_port>() - 8usize];
    ["Offset of field: oscairn_clap_port::id"][::core::mem::offset_of!(oscairn_clap_port, id) - 0usize];
    ["Offset of field: oscairn_clap_port::name"][::core::mem::offset_of!(oscairn_clap_port, name) - 8usize];
    ["Offset of field: oscairn_clap_port::channels"][::core::mem::offset_of!(oscairn_clap_port, channels) - 16usize];
    ["Offset of field: oscairn_clap_port::flags"][::core::mem::offset_of!(oscairn_clap_port, flags) - 20usize];
};
/// kick::clap::Parameter (Host.h says what each hint means).
#[repr(C)]
#[derive(Copy, Clone, PartialEq)]
pub struct oscairn_clap_parameter {
    pub id: u32,
    pub name: *const ::core::ffi::c_char,
    pub module: *const ::core::ffi::c_char,
    pub minimum: f64,
    pub maximum: f64,
    pub default_value: f64,
    pub flags: u32,
    pub widget: u32,
    pub priority: u32,
    pub range_high: u32,
    pub group: u32,
    pub role: u32,
    pub view: u32,
    pub field: u32,
    pub index: u32,
    pub algorithms: *const [::core::ffi::c_uchar; 11usize],
    pub algorithm_count: u32,
    pub seconds: *const f64,
    pub second_count: u32,
}
#[allow(clippy::unnecessary_operation, clippy::identity_op)]
const _: () = {
    ["Size of oscairn_clap_parameter"][::core::mem::size_of::<oscairn_clap_parameter>() - 120usize];
    ["Alignment of oscairn_clap_parameter"][::core::mem::align_of::<oscairn_clap_parameter>() - 8usize];
    ["Offset of field: oscairn_clap_parameter::id"][::core::mem::offset_of!(oscairn_clap_parameter, id) - 0usize];
    ["Offset of field: oscairn_clap_parameter::name"][::core::mem::offset_of!(oscairn_clap_parameter, name) - 8usize];
    ["Offset of field: oscairn_clap_parameter::module"][::core::mem::offset_of!(oscairn_clap_parameter, module) - 16usize];
    ["Offset of field: oscairn_clap_parameter::minimum"][::core::mem::offset_of!(oscairn_clap_parameter, minimum) - 24usize];
    ["Offset of field: oscairn_clap_parameter::maximum"][::core::mem::offset_of!(oscairn_clap_parameter, maximum) - 32usize];
    ["Offset of field: oscairn_clap_parameter::default_value"][::core::mem::offset_of!(oscairn_clap_parameter, default_value) - 40usize];
    ["Offset of field: oscairn_clap_parameter::flags"][::core::mem::offset_of!(oscairn_clap_parameter, flags) - 48usize];
    ["Offset of field: oscairn_clap_parameter::widget"][::core::mem::offset_of!(oscairn_clap_parameter, widget) - 52usize];
    ["Offset of field: oscairn_clap_parameter::priority"][::core::mem::offset_of!(oscairn_clap_parameter, priority) - 56usize];
    ["Offset of field: oscairn_clap_parameter::range_high"][::core::mem::offset_of!(oscairn_clap_parameter, range_high) - 60usize];
    ["Offset of field: oscairn_clap_parameter::group"][::core::mem::offset_of!(oscairn_clap_parameter, group) - 64usize];
    ["Offset of field: oscairn_clap_parameter::role"][::core::mem::offset_of!(oscairn_clap_parameter, role) - 68usize];
    ["Offset of field: oscairn_clap_parameter::view"][::core::mem::offset_of!(oscairn_clap_parameter, view) - 72usize];
    ["Offset of field: oscairn_clap_parameter::field"][::core::mem::offset_of!(oscairn_clap_parameter, field) - 76usize];
    ["Offset of field: oscairn_clap_parameter::index"][::core::mem::offset_of!(oscairn_clap_parameter, index) - 80usize];
    ["Offset of field: oscairn_clap_parameter::algorithms"][::core::mem::offset_of!(oscairn_clap_parameter, algorithms) - 88usize];
    ["Offset of field: oscairn_clap_parameter::algorithm_count"][::core::mem::offset_of!(oscairn_clap_parameter, algorithm_count) - 96usize];
    ["Offset of field: oscairn_clap_parameter::seconds"][::core::mem::offset_of!(oscairn_clap_parameter, seconds) - 104usize];
    ["Offset of field: oscairn_clap_parameter::second_count"][::core::mem::offset_of!(oscairn_clap_parameter, second_count) - 112usize];
};
/// kick::clap::Descriptor's own fields; its lists come one by one.
#[repr(C)]
#[derive(Copy, Clone, PartialEq)]
pub struct oscairn_clap_descriptor {
    pub path: *const ::core::ffi::c_char,
    pub id: *const ::core::ffi::c_char,
    pub name: *const ::core::ffi::c_char,
    pub vendor: *const ::core::ffi::c_char,
    pub version: *const ::core::ffi::c_char,
    pub description: *const ::core::ffi::c_char,
    pub preset_discovery: bool,
}
#[allow(clippy::unnecessary_operation, clippy::identity_op)]
const _: () = {
    ["Size of oscairn_clap_descriptor"][::core::mem::size_of::<oscairn_clap_descriptor>() - 56usize];
    ["Alignment of oscairn_clap_descriptor"][::core::mem::align_of::<oscairn_clap_descriptor>() - 8usize];
    ["Offset of field: oscairn_clap_descriptor::path"][::core::mem::offset_of!(oscairn_clap_descriptor, path) - 0usize];
    ["Offset of field: oscairn_clap_descriptor::id"][::core::mem::offset_of!(oscairn_clap_descriptor, id) - 8usize];
    ["Offset of field: oscairn_clap_descriptor::name"][::core::mem::offset_of!(oscairn_clap_descriptor, name) - 16usize];
    ["Offset of field: oscairn_clap_descriptor::vendor"][::core::mem::offset_of!(oscairn_clap_descriptor, vendor) - 24usize];
    ["Offset of field: oscairn_clap_descriptor::version"][::core::mem::offset_of!(oscairn_clap_descriptor, version) - 32usize];
    ["Offset of field: oscairn_clap_descriptor::description"][::core::mem::offset_of!(oscairn_clap_descriptor, description) - 40usize];
    ["Offset of field: oscairn_clap_descriptor::preset_discovery"][::core::mem::offset_of!(oscairn_clap_descriptor, preset_discovery) - 48usize];
};
/// What oscairn_clap_describe tells: the descriptor first, then its features, presets and param-target lanes, the audio
/// ports (inputs, then outputs) and the parameters, each list in order.
#[repr(C)]
#[derive(Copy, Clone, PartialEq)]
pub struct oscairn_clap_description {
    pub context: *mut ::core::ffi::c_void,
    pub descriptor: ::core::option::Option<unsafe extern "C" fn(context: *mut ::core::ffi::c_void, descriptor: *const oscairn_clap_descriptor)>,
    pub feature: ::core::option::Option<unsafe extern "C" fn(context: *mut ::core::ffi::c_void, feature: *const ::core::ffi::c_char)>,
    pub preset: ::core::option::Option<unsafe extern "C" fn(context: *mut ::core::ffi::c_void, preset: *const oscairn_clap_preset)>,
    pub lane: ::core::option::Option<unsafe extern "C" fn(context: *mut ::core::ffi::c_void, number: u32, name: *const ::core::ffi::c_char)>,
    pub port: ::core::option::Option<unsafe extern "C" fn(context: *mut ::core::ffi::c_void, input: bool, port: *const oscairn_clap_port)>,
    pub parameter: ::core::option::Option<unsafe extern "C" fn(context: *mut ::core::ffi::c_void, parameter: *const oscairn_clap_parameter)>,
    pub tab: ::core::option::Option<unsafe extern "C" fn(context: *mut ::core::ffi::c_void, id: u32, parent: u32, name: *const ::core::ffi::c_char)>,
    pub editor: ::core::option::Option<unsafe extern "C" fn(context: *mut ::core::ffi::c_void, parameter: u32, tab: u32, icons: *const u8, icon_count: u32)>,
}
#[allow(clippy::unnecessary_operation, clippy::identity_op)]
const _: () = {
    ["Size of oscairn_clap_description"][::core::mem::size_of::<oscairn_clap_description>() - 72usize];
    ["Alignment of oscairn_clap_description"][::core::mem::align_of::<oscairn_clap_description>() - 8usize];
    ["Offset of field: oscairn_clap_description::context"][::core::mem::offset_of!(oscairn_clap_description, context) - 0usize];
    ["Offset of field: oscairn_clap_description::descriptor"][::core::mem::offset_of!(oscairn_clap_description, descriptor) - 8usize];
    ["Offset of field: oscairn_clap_description::feature"][::core::mem::offset_of!(oscairn_clap_description, feature) - 16usize];
    ["Offset of field: oscairn_clap_description::preset"][::core::mem::offset_of!(oscairn_clap_description, preset) - 24usize];
    ["Offset of field: oscairn_clap_description::lane"][::core::mem::offset_of!(oscairn_clap_description, lane) - 32usize];
    ["Offset of field: oscairn_clap_description::port"][::core::mem::offset_of!(oscairn_clap_description, port) - 40usize];
    ["Offset of field: oscairn_clap_description::parameter"][::core::mem::offset_of!(oscairn_clap_description, parameter) - 48usize];
    ["Offset of field: oscairn_clap_description::tab"][::core::mem::offset_of!(oscairn_clap_description, tab) - 56usize];
    ["Offset of field: oscairn_clap_description::editor"][::core::mem::offset_of!(oscairn_clap_description, editor) - 64usize];
};
pub type oscairn_clap_text = ::core::option::Option<unsafe extern "C" fn(context: *mut ::core::ffi::c_void, text: *const ::core::ffi::c_char, size: usize)>;
