/* SPDX-License-Identifier: MIT */
#pragma once
#include <clap/clap.h>
#ifdef __cplusplus
extern "C" {
#endif

/* Numbers a plugin computes for the custom widgets of its layout files
 * (docs/rfcs/0051-layout-widgets-and-tabs.md#data-from-the-plugin): an envelope's curve through the
 * plugin's own segment law, a filter's response, a wavetable's frame. A widget's language has
 * arithmetic but not the plugin's laws, so the plugin computes and the widget only draws.
 *
 * A feed is a named list of floats. A layout's `widget` element names the feeds it draws in `data`,
 * and the widget gets each one's numbers, in that order. What they mean (pairs, frames) is between
 * the plugin and its widget: the host does not interpret them, but a number that is not finite
 * reaches the widget as 0.
 *
 * The host reads a feed only while a widget that names it is shown, and at most 30 times a second,
 * so a feed costs nothing with no editor open. It asks feed_count and feed once, after init: the
 * feeds are the same for the plugin's whole life. It leaves out a feed with an empty name, a name or
 * an id another has already, a max_length of 0 or above OSCAIRN_WIDGET_DATA_MAX_LENGTH, or one that
 * takes the feeds' max_length together above OSCAIRN_WIDGET_DATA_MAX_TOTAL. A plugin that offers the
 * extension without all three functions is refused.
 *
 * Feeds are pictures, never state: what a Performance must keep is a parameter or in the state.
 * Positions that move with every block (a voice's place on its envelope, a playhead) are not feeds. */
static const char OSCAIRN_EXT_WIDGET_DATA[] = "oscairn.widget-data/draft-1";

static const uint32_t OSCAIRN_WIDGET_DATA_MAX_FEEDS = 16;    /* the host reads no more */
static const uint32_t OSCAIRN_WIDGET_DATA_MAX_LENGTH = 4096; /* floats in one feed */
static const uint32_t OSCAIRN_WIDGET_DATA_MAX_TOTAL = 16384; /* floats in all of a plugin's feeds */

/* What makes a feed's numbers change. Values a host does not know mean PARAMETERS. */
enum oscairn_feed_follows
{
    OSCAIRN_FEED_FOLLOWS_PARAMETERS = 0, /* the parameters: the host reads it again by itself while it is shown */
    OSCAIRN_FEED_FOLLOWS_STATE = 1,      /* the plugin's own state: read again only after feed_changed */
};

typedef struct oscairn_feed_info
{
    clap_id id;          /* the plugin's own, unique among its feeds */
    char name[64];       /* UTF-8, NUL-terminated: what a layout's `data` calls it */
    uint32_t max_length; /* the most floats feed_read gives, 1 to OSCAIRN_WIDGET_DATA_MAX_LENGTH */
    uint32_t follows;    /* enum oscairn_feed_follows */
} oscairn_feed_info_t;

typedef struct oscairn_plugin_widget_data
{
    /* [main-thread] How many feeds feed() has. */
    uint32_t(CLAP_ABI* feed_count)(const clap_plugin_t* plugin);
    /* [main-thread] Fill `info` for the feed at `index`, below feed_count(); false when it has none. */
    bool(CLAP_ABI* feed)(const clap_plugin_t* plugin, uint32_t index, oscairn_feed_info_t* info);
    /* [main-thread] Write the feed's current numbers to `out`, at most `capacity` (the feed's
     * max_length), and return how many. It may run beside process(): numbers process() writes need
     * the plugin's own hand-over. Quick: the host waits for it on the thread that serves the
     * plugin's other main-thread calls, and a reader that takes too long keeps its last numbers. */
    uint32_t(CLAP_ABI* feed_read)(const clap_plugin_t* plugin, clap_id feed_id, float* out, uint32_t capacity);
} oscairn_plugin_widget_data_t;

/* The host's side, from clap_host.get_extension(OSCAIRN_EXT_WIDGET_DATA). */
typedef struct oscairn_host_widget_data
{
    /* [thread-safe] The feed's numbers changed. It only sets a flag (no lock, no allocation), so
     * process() may call it; the host reads the feed later, once however often it was called. */
    void(CLAP_ABI* feed_changed)(const clap_host_t* host, clap_id feed_id);
} oscairn_host_widget_data_t;

#ifdef __cplusplus
}
#endif
