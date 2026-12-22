/* SPDX-License-Identifier: MIT */
#pragma once
#include <clap/clap.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Sound assets as Performance dependencies (docs/rfcs/0009-sound-assets-and-dependencies.md).
 * A reference names a library, a path relative to it and the file's SHA-256 (64 lowercase hex
 * digits, or empty when not yet known). Plugin state stores references, never local paths. */
typedef struct oscairn_asset_ref {
    char library[64];
    char path[1024];
    char sha256[65];
} oscairn_asset_ref_t;

/* Host extension. Main thread. resolve writes a local, verified file path for ref. When
 * ref->sha256 is empty it is filled in with the file's hash; when given, the file must have
 * that content (identical bytes in another library also satisfy it). On failure returns false
 * and writes a NUL-terminated reason into message.
 *
 * Draft 2 adds library_root: the folder holding an installed asset library's files at their
 * paths, read-only, when a version at least min_version (NULL or "": any) is installed. It writes
 * the NUL-terminated path into path and returns true; false when the library is not installed,
 * is older, or the path does not fit. `owner` is what the table came from: the clap_host_t, or
 * the clap_preset_discovery_indexer_t, whose get_extension answers OSCAIRN_EXT_ASSETS too, so a
 * preset provider can declare the library's folder as a location in its init. From an indexer,
 * resolve is NULL. A host answers draft 1 with the same table (resolve only).
 *
 * Draft 3 adds create: store a file the plugin produced (a recording, an edited wavetable, a
 * converted waveform), given as a finished file at `file`, an absolute path. It fills ref with the
 * file's library, path and SHA-256 and returns true: a file already in a registered or installed
 * library is referenced where it is, and must stay there; any other is copied, and the plugin may
 * delete it once create returns. A host may accept less from a plugin it runs in another process:
 * Oscairn takes from a worker only a plain file (no link, folder or FIFO) in the temporary folder,
 * always copied, never referenced in place, read once and refused if it changes meanwhile. The copy goes into the user library (`user`, `<first 16 hex
 * digits of the SHA-256>/<name>`). The plugin then keeps ref in its state and lists it in oscairn.asset-dependencies. On failure it returns
 * false with a NUL-terminated reason in message. From an indexer, create is NULL. A host answers
 * drafts 1 and 2 with the same table.
 *
 * Draft 4: items kept by content and named by their id rather than files. A reference whose path
 * is "sample:<id>" or "waveform:<id>" (64 lowercase hex digits; library empty; sha256 empty or
 * that id, which is its digest) names a sample in an Oscairn Sample Pack or a waveform
 * (github.com/oscairn/samplepack). resolve answers a waveform reference with the path of its
 * .owf file, once every sample it names is installed, and a sample reference with its pack's
 * path. resolve_sample answers a sample reference with where its record is: the pack's path in
 * path, read-only, and in location the record's offset, length and preload span, which with
 * the id make the sp_index_entry the samplepack library's sp_record_* functions take. Both stay
 * valid while the plugin holds the sound prepared: packs are appended to, never rewritten. An
 * in-memory lookup, cheap enough for every sample of a sound. On failure it returns false with
 * a NUL-terminated reason in message. From an indexer, resolve_sample is NULL. A host answers
 * drafts 1 to 3 with the same table.
 *
 * Draft 5: the installed library items of a type (docs/rfcs/0052-models-as-library-items.md). Main
 * thread only. item_count takes a snapshot of the items of `type` (an item type's ID, at most 128
 * bytes) whose document version is at most max_version (0: any), ordered by name, then id, then
 * sha256, then library, bytewise; it returns how many it holds, at most OSCAIRN_ITEMS_MAX, and
 * replaces this instance's (this clap_host_t's) earlier snapshot. item_get copies entry `index` of the latest
 * snapshot into item and returns true; false when index is past its end or there is none. Called on
 * any other thread, item_count returns 0 and item_get false, doing nothing. An unknown or malformed
 * type gives 0. Paths are read-only and stay valid while the item is installed. From an indexer,
 * item_count and item_get are NULL. A host answers drafts 1 to 4 with the same table. */
static const char OSCAIRN_EXT_ASSETS[] = "oscairn.assets/draft-5";
static const char OSCAIRN_EXT_ASSETS_DRAFT_4[] = "oscairn.assets/draft-4";
static const char OSCAIRN_EXT_ASSETS_DRAFT_3[] = "oscairn.assets/draft-3";
static const char OSCAIRN_EXT_ASSETS_DRAFT_2[] = "oscairn.assets/draft-2";
static const char OSCAIRN_EXT_ASSETS_DRAFT_1[] = "oscairn.assets/draft-1";
typedef struct oscairn_sample_location {
    uint64_t offset;  /* the record's offset in the pack, bytes */
    uint64_t length;  /* the record's length, bytes */
    uint64_t preload; /* bytes from the record's start to the end of its preload window: read these first */
} oscairn_sample_location_t;
#define OSCAIRN_ITEMS_MAX 1024
typedef struct oscairn_item {
    char type[129];    /* the type's ID, as asked */
    char id[65];       /* the item's info id, at most 64 bytes */
    char name[257];    /* its info name, UTF-8, at most 256 bytes, no control characters */
    char sha256[65];   /* its contents' SHA-256 as the host computed it, 64 lowercase hex digits */
    char library[65];  /* the installed library holding it; empty: the user's own storage */
    char path[1024];   /* its document's absolute path, read-only */
    uint32_t version;  /* its document's version */
} oscairn_item_t;
typedef struct oscairn_host_assets {
    bool (CLAP_ABI *resolve)(const clap_host_t*, oscairn_asset_ref_t* ref, char* path, uint32_t path_capacity,
                             char* message, uint32_t message_capacity);
    bool (CLAP_ABI *library_root)(const void* owner, const char* library_id, const char* min_version, char* path, uint32_t path_capacity); /* draft 2 */
    bool (CLAP_ABI *create)(const clap_host_t*, const char* file, oscairn_asset_ref_t* ref, char* message, uint32_t message_capacity); /* draft 3 */
    bool (CLAP_ABI *resolve_sample)(const clap_host_t*, const oscairn_asset_ref_t* ref, char* path, uint32_t path_capacity,
                                    oscairn_sample_location_t* location, char* message, uint32_t message_capacity); /* draft 4 */
    uint32_t (CLAP_ABI *item_count)(const clap_host_t*, const char* type, uint32_t max_version); /* draft 5 */
    bool (CLAP_ABI *item_get)(const clap_host_t*, uint32_t index, oscairn_item_t* item);          /* draft 5 */
} oscairn_host_assets_t;

/* Plugin extension. Main thread. Lists every asset the plugin's current state uses, so a host
 * can record a Performance's dependencies and check them before loading it. Draft 2 adds
 * optional: true for an asset the plugin can do without (it keeps a fallback, as the arpeggiator
 * embeds its phrases), so a host loads the plugin with that asset missing, its resolve failing,
 * and reports a notice instead of refusing. A host also accepts draft 1 (count and get only:
 * every asset required). */
static const char OSCAIRN_EXT_ASSET_DEPENDENCIES[] = "oscairn.asset-dependencies/draft-2";
static const char OSCAIRN_EXT_ASSET_DEPENDENCIES_DRAFT_1[] = "oscairn.asset-dependencies/draft-1";
typedef struct oscairn_plugin_asset_dependencies {
    uint32_t (CLAP_ABI *count)(const clap_plugin_t*);
    bool (CLAP_ABI *get)(const clap_plugin_t*, uint32_t index, oscairn_asset_ref_t* ref);
    bool (CLAP_ABI *optional)(const clap_plugin_t*, uint32_t index); /* draft 2 only; null: every asset required */
} oscairn_plugin_asset_dependencies_t;

/* Plugin extension: the host's model picker (docs/rfcs/0052-models-as-library-items.md). Main thread
 * only, never while the host is inside another call to this plugin. picker is an item-picker's id in
 * the plugin's layout, type that picker's type.
 * set_item: item is a draft-5 item the host resolved (its path read-only, its sha256 the host's), or
 * NULL for the plugin's built-in model, Oscairn. Returns true when the plugin has read and checked the
 * item, plays it for that picker from one of its next process blocks and its state names
 * {picker, type, id, sha256}; it then calls clap_host_state.mark_dirty. Returns false to refuse (a picker
 * or type it does not have, a version above what it reads, a malformed document): nothing changes, and
 * a reason of at most message_capacity bytes, UTF-8, is written to message. NULL is never refused.
 * get_item: copies the picker's current choice into id and sha256 (each 65 bytes, NUL-terminated) and
 * returns true; false for the built-in model or a picker it does not have. */
static const char OSCAIRN_EXT_ITEM_CHOICE[] = "oscairn.item-choice/draft-1";
typedef struct oscairn_plugin_item_choice {
    bool (CLAP_ABI *set_item)(const clap_plugin_t*, const char* picker, const char* type,
                              const oscairn_item_t* item, char* message, uint32_t message_capacity);
    bool (CLAP_ABI *get_item)(const clap_plugin_t*, const char* picker, char* id, char* sha256);
} oscairn_plugin_item_choice_t;

#ifdef __cplusplus
}
#endif
