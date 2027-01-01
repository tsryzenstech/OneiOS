/* SPDX-License-Identifier: MIT */
/* An iPhone's screen has round corners of 62 points. This panel is a rectangle. SpringBoard takes the radius from a table
 * by screen type, not from MobileGestalt, and hands it to every app, to the keyboard and to its own transitions. Lower
 * it there to the panel's own radius (MobileGestalt's DeviceCornerRadius, which ikernel answers from
 * `ikernel-corner-radius`). That radius stays above 0: SpringBoard and UIKit read 0 as a phone with a home button. */
#import <Foundation/Foundation.h>
#import <UIKit/UIKit.h>
#import <objc/message.h>

#include <dlfcn.h>
#include <math.h>
#include <stdatomic.h>
#include <stdlib.h>
#include "ScreenCorners.h"
#include "ultra_island_geometry.h"
#include "island_methods.h"

typedef struct { double a, b, c, d; } CornerRadii; /* UIRectCornerRadii: four doubles in d0-d3 */

/* SpringBoardHome. Looked up in whatever the program has loaded: SpringBoard has it, InputUI does not. */
extern double SBHDisplayCornerRadiusForScreenType(NSUInteger type) __attribute__((weak_import));
extern CornerRadii SBHDisplayCornerMetricsForScreenType(NSUInteger type) __attribute__((weak_import));
extern NSUInteger SBHScreenTypeForCurrentDevice(void) __attribute__((weak_import));

static double panelRadius(void)
{
    static double panel;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        float (*answer)(CFStringRef, float) = (float (*)(CFStringRef, float))dlsym(RTLD_DEFAULT, "MGGetFloat32Answer");
        panel = answer ? answer(CFSTR("DeviceCornerRadius"), 0) : 0;
    });
    return panel;
}

/* The table's radius for this phone. dyld leaves this library's own calls alone, so this is the stock answer. */
static double stockRadius(void)
{
    static double stock;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        if (SBHDisplayCornerRadiusForScreenType && SBHScreenTypeForCurrentDevice)
            stock = SBHDisplayCornerRadiusForScreenType(SBHScreenTypeForCurrentDevice());
    });
    return stock;
}

typedef enum { FromTable, FromContext, FromSwitcher, FromScene, FromCoverSheet, FromApp, SourceCount } CornerSource;

static double lowered(double stock, CornerSource source)
{
    static const char *const names[SourceCount] = {"table", "device context", "switcher", "scene", "cover sheet", "app view"};
    static atomic_bool logged[SourceCount];
    double radius = ultra_scene_corner(stock, panelRadius());
    if (radius != stock && !atomic_exchange(&logged[source], true))
        NSLog(@"oneios-corners: display corners %.1f -> %.1f (%s)", stock, radius, names[source]);
    return radius;
}

static CornerRadii loweredAll(CornerRadii r, CornerSource source)
{
    return (CornerRadii){lowered(r.a, source), lowered(r.b, source), lowered(r.c, source), lowered(r.d, source)};
}

/* The source. SpringBoard calls both through its import table, where dyld puts these instead. */
static double tableRadius(NSUInteger type)
{
    return lowered(SBHDisplayCornerRadiusForScreenType(type), FromTable);
}

static CornerRadii tableRadii(NSUInteger type)
{
    return loweredAll(SBHDisplayCornerMetricsForScreenType(type), FromTable);
}

__attribute__((used, section("__DATA,__interpose"))) static const struct {
    const void *replacement, *original;
} cornerTable[] = {
    {(const void *)tableRadius, (const void *)SBHDisplayCornerRadiusForScreenType},
    {(const void *)tableRadii, (const void *)SBHDisplayCornerMetricsForScreenType},
};

/* The methods that pass the table's answer on. They do nothing once the table itself is lowered, and each logs its own
 * line when it was not. */
static void (*originalDeviceInfo)(id, SEL, id, id);
static CornerRadii (*originalSwitcherRadii)(id, SEL);
static CornerRadii (*originalCoverRadii)(id, SEL);
static CornerRadii (*originalAppRadii)(id, SEL);
static void *(*originalSceneRadii)(void *, SEL, CornerRadii);

/* What UIScreen reports in SpringBoard and in every app it starts. */
static void setDeviceInfo(id context, SEL selector, id value, id key)
{
    if ([key isKindOfClass:NSString.class] && [key isEqualToString:@"UISDeviceContextDeviceCornerRadiusKey"] &&
        [value isKindOfClass:NSNumber.class]) {
        double stock = [value doubleValue], radius = lowered(stock, FromContext);
        if (radius != stock)
            value = @(radius);
    }
    originalDeviceInfo(context, selector, value, key);
}

static CornerRadii switcherRadii(id controller, SEL selector)
{
    return loweredAll(originalSwitcherRadii(controller, selector), FromSwitcher);
}

static CornerRadii coverRadii(id controller, SEL selector)
{
    return loweredAll(originalCoverRadii(controller, selector), FromCoverSheet);
}

static CornerRadii appRadii(id controller, SEL selector)
{
    return loweredAll(originalAppRadii(controller, selector), FromApp);
}

static double sceneCorner(double radius)
{
    double stock = stockRadius();
    return stock > 0 && fabs(radius - stock) < 0.01 ? lowered(radius, FromScene) : radius;
}

/* The corner radii in a scene's settings: an app's, the keyboard's, a system window's. Only a corner that is the
 * display's counts. A smaller one is a shape of its own. */
static void *sceneRadii(void *configuration, SEL selector, CornerRadii r)
{
    r = (CornerRadii){sceneCorner(r.a), sceneCorner(r.b), sceneCorner(r.c), sceneCorner(r.d)};
    return originalSceneRadii(configuration, selector, r);
}

/* Cards. With square display corners SpringBoard would move square cards. Keep the iPhone's radius on a card that is
 * smaller than the screen and let it go to 0 as the card reaches the edges. At 0 SpringBoard sets no mask on a full
 * screen app. These run where SpringBoard already asks for the radius, never by themselves per frame. */
typedef CornerRadii (*CardRadii)(id, SEL, NSUInteger);
typedef CGFloat (*CardScale)(id, SEL, NSUInteger);
typedef struct { const char *name; BOOL scales; CardRadii original; } Card;
static Card cards[] = {
    {"SBHomeGestureSwitcherModifier", YES, NULL},
    {"SBHomeGestureToHomeSwitcherModifier", YES, NULL},
    {"SBHomeToFullScreenCenterZoomSwitcherModifier", YES, NULL},
    {"SBFullScreenToHomeCenterZoomDownSwitcherModifier", YES, NULL},
    {"SBDeckToFullScreenSwitcherModifier", NO, NULL},
    {"SBDosidoSwitcherModifier", NO, NULL},
    {"SBArcSwipeSwitcherModifier", NO, NULL},
    {"_SBFullScreenAppFloorSwitcherModifier", NO, NULL},
};

static CornerRadii cardRadii(const Card *card, id modifier, SEL selector, NSUInteger index)
{
    CornerRadii r = card->original(modifier, selector, index);
    double panel = panelRadius();
    if (!ultra_square_panel(panel) || fmax(fmax(r.a, r.b), fmax(r.c, r.d)) > panel)
        return r;
    double scale = card->scales ?
        ((CardScale)objc_msgSend)(modifier, sel_registerName("scaleForIndex:"), index) : 1;
    double radius = ultra_card_corner(scale, stockRadius());
    return (CornerRadii){radius, radius, radius, radius};
}

#define CARD(n) static CornerRadii card##n(id modifier, SEL selector, NSUInteger index) \
    { return cardRadii(&cards[n], modifier, selector, index); }
CARD(0) CARD(1) CARD(2) CARD(3) CARD(4) CARD(5) CARD(6) CARD(7)
static const CardRadii cardMethods[] = {card0, card1, card2, card3, card4, card5, card6, card7};
_Static_assert(sizeof cards / sizeof *cards == sizeof cardMethods / sizeof *cardMethods, "one method for each card");

static double (*originalDeckCorner)(id, SEL);
static double (*originalAddWidgetCorner)(id, SEL);

static double deckCorner(id modifier, SEL selector)
{
    double radius = originalDeckCorner(modifier, selector), panel = panelRadius();
    return ultra_square_panel(panel) && radius <= panel ? fmax(radius, stockRadius()) : radius;
}

/* SpringBoard takes 24 from the display's radius here, without a lower limit. */
static double addWidgetCorner(id button, SEL selector)
{
    double radius = originalAddWidgetCorner(button, selector);
    return radius < 0 ? ultra_add_widget_corner(stockRadius(), ((UIView *)button).bounds.size.height) : radius;
}

/* The Dynamic Island. Its largest corner is the display's radius less the distance to the screen's edge, 62 - 14, and its
 * margins are differences of the same radii. With the panel's 2 that corner is negative, so the island is a rectangle, at
 * rest and expanded. It hangs free of the screen's edges: give the island alone the iPhone's radius back. */
static double (*originalIslandDisplay)(id, SEL);
static double (*originalIslandLargest)(id, SEL);
static void (*originalIslandContext)(id, SEL, double);

static double islandDisplay(id metrics, SEL selector)
{
    return ultra_island_display_corner(originalIslandDisplay(metrics, selector), stockRadius());
}

static double islandLargest(id metrics, SEL selector)
{
    double radius = originalIslandLargest(metrics, selector);
    double display = originalIslandDisplay(metrics, sel_registerName("displayCornerRadiusIgnoringZoom"));
    double round = radius + ultra_island_display_corner(display, stockRadius()) - display;
    static atomic_bool logged;
    if (round != radius && !atomic_exchange(&logged, true))
        NSLog(@"oneios-corners: Dynamic Island round (largest corner %.1f -> %.1f)", radius, round);
    return round;
}

static void islandContext(id context, SEL selector, double radius)
{
    originalIslandContext(context, selector, ultra_island_display_corner(radius, stockRadius()));
}

static void (*originalKeyboardCorners)(id, SEL, double, BOOL);

/* Every shape of the keyboard (letters, emoji, dictation, a third-party one) lies on one UIKBBackdropView in InputUI. UIKit
 * gives it 27 points at the top and, docked, the display's radius at the bottom. Docked it touches three screen edges, so
 * make it a rectangle. The floating and the minimized keyboard pass NO and keep their round shape. */
static void keyboardCorners(id backdrop, SEL selector, double top, BOOL deviceCorners)
{
    if (deviceCorners && ultra_square_panel(panelRadius())) {
        static atomic_bool logged;
        if (!atomic_exchange(&logged, true))
            NSLog(@"oneios-corners: docked keyboard square (top %.1f -> 0)", top);
        top = 0;
        deviceCorners = NO;
    }
    originalKeyboardCorners(backdrop, selector, top, deviceCorners);
}

/* A hook only where class, method and every type are the ones read in 24C69. */
static BOOL hook(const char *className, const char *name, const char *result, const char *const *arguments,
    unsigned count, IMP replacement, void *original)
{
    Class cls = objc_getClass(className);
    Method method = exactMethod(cls, name, result, arguments, count);
    if (!method) {
        NSLog(@"oneios-corners: stock -[%s %s] retained (class=%d)", className, name, cls != Nil);
        return NO;
    }
    *(IMP *)original = method_getImplementation(method);
    class_replaceMethod(cls, sel_registerName(name), replacement, method_getTypeEncoding(method));
    return YES;
}

void oneios_install_screen_corners(void)
{
    static const char *const info[] = {@encode(id), @encode(id)}, *const radii[] = {ISLAND_CORNER_RADII};
    static const char *const index[] = {@encode(NSUInteger)};
    static const char *const number[] = {@encode(CGFloat)};
    unsigned sources = 0, moving = 0, island = 0;
    sources += hook("UISMutableDeviceContext", "setDeviceInfoValue:forKey:", @encode(void), info, 2,
        (IMP)setDeviceInfo, &originalDeviceInfo);
    sources += hook("SBFluidSwitcherViewController", "displayCornerRadii", ISLAND_CORNER_RADII, NULL, 0,
        (IMP)switcherRadii, &originalSwitcherRadii);
    sources += hook("SBCoverSheetSlidingViewController", "_displayCornerMetrics", ISLAND_CORNER_RADII, NULL, 0,
        (IMP)coverRadii, &originalCoverRadii);
    sources += hook("SBDeviceApplicationSceneViewController", "_displayCornerRadii", ISLAND_CORNER_RADII, NULL, 0,
        (IMP)appRadii, &originalAppRadii);
    sources += hook("BSCornerRadiusConfiguration", "sbh_initWithCornerMetrics:", @encode(id), radii, 1,
        (IMP)sceneRadii, &originalSceneRadii);
    for (unsigned i = 0; i < sizeof cards / sizeof *cards; ++i) {
        if (cards[i].scales &&
            !exactMethod(objc_getClass(cards[i].name), "scaleForIndex:", @encode(CGFloat), index, 1))
            continue;
        moving += hook(cards[i].name, "cornerRadiiForIndex:", ISLAND_CORNER_RADII, index, 1, (IMP)cardMethods[i],
            &cards[i].original);
    }
    moving += hook("SBDeckSwitcherModifier", "_unscaledCardCornerRadius", @encode(CGFloat), NULL, 0, (IMP)deckCorner,
        &originalDeckCorner);
    hook("SBHAddWidgetButton", "_buttonCornerRadius", @encode(CGFloat), NULL, 0, (IMP)addWidgetCorner,
        &originalAddWidgetCorner);
    /* The margins are differences of these, so the largest corner changes only together with the display's. */
    island += hook("SBUISystemApertureLayoutMetrics", "displayCornerRadiusIgnoringZoom", @encode(CGFloat), NULL, 0,
        (IMP)islandDisplay, &originalIslandDisplay);
    if (island)
        island += hook("SBUISystemApertureLayoutMetrics", "maximumContinuousCornerRadius", @encode(CGFloat), NULL, 0,
            (IMP)islandLargest, &originalIslandLargest);
    island += hook("SBSAPlatformMetricsContextMutator", "setDisplayCornerRadius:", @encode(void), number, 1,
        (IMP)islandContext, &originalIslandContext);
    NSLog(@"oneios-corners: SpringBoard corner adapter installed (table=%d sources=%u/5 cards=%u/9 island=%u/3)",
        SBHDisplayCornerRadiusForScreenType && SBHDisplayCornerMetricsForScreenType, sources, moving,
        island);
}

void oneios_install_keyboard_corners(void)
{
    static const char *const arguments[] = {@encode(CGFloat), @encode(BOOL)};
    if (hook("UIKBBackdropView", "_updateCornerRadiiIfNecessaryWithTopRadius:useDeviceCorners:", @encode(void),
            arguments, 2, (IMP)keyboardCorners, &originalKeyboardCorners))
        NSLog(@"oneios-corners: keyboard adapter installed in %s", getprogname());
}
