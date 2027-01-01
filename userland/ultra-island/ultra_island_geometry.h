/* SPDX-License-Identifier: MIT */
#ifndef ONEIOS_ULTRA_ISLAND_GEOMETRY_H
#define ONEIOS_ULTRA_ISLAND_GEOMETRY_H

#include <stdbool.h>

#define ULTRA_ISLAND_DEFAULT_OFFSET (-5.5)
#define ULTRA_ISLAND_DEFAULT_SCALE 0.50

typedef enum {
    ULTRA_ISLAND_STANDARD,
    ULTRA_ISLAND_PUNCH_DOT,
    ULTRA_ISLAND_OFF,
} ultra_island_mode;

typedef struct { double x, y, width, height; } ultra_island_rect;

typedef struct {
    ultra_island_mode mode;
    double top_offset_pt;
    double compact_scale;
    bool hide_active;
} ultra_island_preferences;

typedef struct {
    ultra_island_rect frame;
    double alpha;
} ultra_island_layout;

bool ultra_island_supported_model(const char *model);
bool ultra_home_grid_enabled(const char *model, const char *enabled);

/* A root page's column pitch is the icon width plus the intervening gap.
 * Return the amount to move each outer column outwards, or zero for stock. */
double ultra_home_grid_expansion(double width, double height, unsigned long columns,
    unsigned long rows, double icon_width, double spacing, double left, double right);
/* The volume slider shown by the volume keys. SpringBoard puts it at the left edge, beside an iPhone's keys. The S24 Ultra
 * has both keys on the right. Portrait alone: in landscape the slider lies along the top edge, where "trailing" would
 * mean the bottom. */
bool ultra_volume_enabled(const char *model, const char *enabled);
bool ultra_volume_trailing(long orientation);
/* The slider's center from the top, in points; `stock` on a screen that is not this panel in portrait. */
double ultra_volume_center(double width, double height, double stock);
/* The display's corner radius as SpringBoard takes it from its table of iPhones. `panel` is this phone's own radius from
 * the registry; a smaller one wins. Without a usable one the stock radius stays. */
double ultra_scene_corner(double stock, double panel);
/* A panel whose corners look square. What fills such a screen gets 0. */
bool ultra_square_panel(double panel);
/* The radius of an app's card on a square panel, before its scale is applied: 0 at full size, where it touches the screen's
 * edges, and the iPhone's `card` from 92% down. */
double ultra_card_corner(double scale, double card);
/* The Home Screen editor's add button. SpringBoard's own formula is the smaller of half the height and the display's
 * radius less 24. With a square panel that is negative. */
double ultra_add_widget_corner(double stock, double height);
/* The display radius the Dynamic Island computes its shape and margins from: the iPhone's, whatever the panel has. */
double ultra_island_display_corner(double display, double stock);
ultra_island_rect ultra_island_cutout(double width, double height);
ultra_island_layout ultra_island_compute(double width, double height, ultra_island_rect stock,
    double alpha, bool active, ultra_island_preferences preferences);

#endif
