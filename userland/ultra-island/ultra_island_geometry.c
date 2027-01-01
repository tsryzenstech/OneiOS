/* SPDX-License-Identifier: MIT */
#include "ultra_island_geometry.h"

#include <math.h>
#include <string.h>

static double clamp(double value, double lo, double hi)
{
    return fmax(lo, fmin(value, hi));
}

bool ultra_island_supported_model(const char *model)
{
    return model && (strncmp(model, "SM-S928", 7) == 0 ||
        strncmp(model, "SM-S938", 7) == 0 || strncmp(model, "SM-S948", 7) == 0);
}

bool ultra_home_grid_enabled(const char *model, const char *enabled)
{
    return model && strncmp(model, "SM-S928", 7) == 0 && enabled && !strcmp(enabled, "1");
}

/* On unless the guest preparation says 0 (ikernel-volume-right=0). */
bool ultra_volume_enabled(const char *model, const char *enabled)
{
    return model && strncmp(model, "SM-S928", 7) == 0 && !(enabled && !strcmp(enabled, "0"));
}

bool ultra_volume_trailing(long orientation)
{
    return orientation == 1; /* UIInterfaceOrientationPortrait */
}

double ultra_volume_center(double width, double height, double stock)
{
    /* One UI's own overlay for this phone (e3q) puts the side key's center 1330 pixels down the 3120 pixel panel. The
     * volume rocker's center is 24 mm above it at 505 pixels an inch: an estimate, not a measurement. */
    const double rocker = (1330.0 - 24.0 / 25.4 * 505.0) / 3120.0;
    if (!(width > 0) || !(fabs(height / width - 3120.0 / 1440.0) < 0.01))
        return stock;
    return height * rocker;
}

double ultra_scene_corner(double stock, double panel)
{
    return panel >= 1 && stock > panel ? panel : stock;
}

bool ultra_square_panel(double panel)
{
    return panel >= 1 && panel <= 5;
}

double ultra_card_corner(double scale, double card)
{
    if (!(card > 0) || !(scale < 1))
        return 0;
    double lifted = (1 - scale) / 0.08;
    return lifted < 1 ? card * lifted : card;
}

double ultra_add_widget_corner(double stock, double height)
{
    double capsule = height > 0 ? height / 2 : 0;
    return stock - 24 > 0 && stock - 24 < capsule ? stock - 24 : capsule;
}

double ultra_island_display_corner(double display, double stock)
{
    return stock > 0 && display < stock ? stock : display;
}

double ultra_home_grid_expansion(double width, double height, unsigned long columns,
    unsigned long rows, double icon_width, double spacing, double left, double right)
{
    if (width != 480 || height != 1040 || columns != 4 || (rows != 6 && rows != 7))
        return 0;
    /* At 3x the S24 Ultra's normal first and last centers are 69 and
     * 411 points. Only recover the centered compact layout measured at
     * ~89 and ~391 points. Leave custom, inset and expanded pages alone. */
    const double pitch = icon_width + spacing;
    /* SpringBoard may center a 440 pt page on the 480 pt display. The
     * other 20 pt on either side then belongs to the parent view, not to
     * iconInsets. Never apply this to a real 440 pt display. */
    const double page = left + 3 * pitch + icon_width + right;
    if (!(icon_width > 0 && spacing > 0 && pitch >= 98 && pitch <= 103 &&
          fabs(left - right) <= 1 && (fabs(page - width) <= 2 || fabs(page - 440) <= 2)))
        return 0;
    const double expansion = (114 - pitch) * 1.5;
    return fmin(left, right) > expansion ? expansion : 0;
}

ultra_island_rect ultra_island_cutout(double width, double height)
{
    /* SM-S938U survey in s25u-ui, with the same QHD+ geometry on SM-S928.
     * Smaller tiers scale the physical lens. SM-S948 uses this family profile. */
    double ratio;
    if (fabs(width - 480.0) <= 2.0 && fabs(height - 1040.0) <= 2.0)
        ratio = 1.0;
    else if (fabs(width - 440.0) <= 2.0 &&
        (fabs(height - 2860.0 / 3.0) <= 2.5 || fabs(height - 956.0) <= 2.0))
        ratio = 440.0 / 480.0;
    else if (fabs(width - 360.0) <= 2.0 && fabs(height - 780.0) <= 2.0)
        ratio = 0.75;
    else
        return (ultra_island_rect){0};

    double diameter = 23.0 * ratio;
    return (ultra_island_rect){(width - diameter) * 0.5, 6.7 * ratio, diameter, diameter};
}

ultra_island_layout ultra_island_compute(double width, double height, ultra_island_rect stock,
    double alpha, bool active, ultra_island_preferences preferences)
{
    ultra_island_layout result = {stock, alpha};
    ultra_island_rect lens = ultra_island_cutout(width, height);
    if (lens.width == 0.0 || preferences.mode == ULTRA_ISLAND_STANDARD)
        return result;

    if (preferences.mode == ULTRA_ISLAND_OFF) {
        if (!active || preferences.hide_active)
            result.alpha = 0.0;
        return result;
    }

    if (preferences.mode != ULTRA_ISLAND_PUNCH_DOT || (active && !preferences.hide_active) ||
        !isfinite(stock.y) || !isfinite(stock.width) || !isfinite(stock.height) ||
        stock.width <= 0.0 || stock.height <= 0.0)
        return result;

    double scale = isfinite(preferences.compact_scale) ? preferences.compact_scale : ULTRA_ISLAND_DEFAULT_SCALE;
    double offset = isfinite(preferences.top_offset_pt) ? preferences.top_offset_pt : ULTRA_ISLAND_DEFAULT_OFFSET;
    scale = clamp(scale, 0.30, 1.0);
    // Use the same reference top for both curtains and the activity container. A
    // 24 pt pill over a 23 pt lens used to leave just 1 pt of slider travel.
    double top = clamp(11.0 + offset, 0.0, lens.y);
    double pill_height = clamp(stock.height * scale, fmax(24.0, lens.y + lens.height - top), height);
    double pill_width = clamp(stock.width * scale, pill_height, width);
    result.frame = (ultra_island_rect){(width - pill_width) * 0.5, top, pill_width, pill_height};
    return result;
}
