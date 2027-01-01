/* SPDX-License-Identifier: MIT */
/* ScreenCorners.m in a process like SpringBoard (or, without TABLE, like InputUI), on macOS: its dyld does the interposing.
 * One file, three parts; README.md "Host checks" has the commands. */
#import <Foundation/Foundation.h>
#import <objc/message.h>
#include <assert.h>
#include <dlfcn.h>

typedef struct UIRectCornerRadii { double a, b, c, d; } UIRectCornerRadii;
NSUInteger SBHScreenTypeForCurrentDevice(void);
double SBHDisplayCornerRadiusForScreenType(NSUInteger type);
UIRectCornerRadii SBHDisplayCornerMetricsForScreenType(NSUInteger type);

#if defined(TABLE)
/* SpringBoardHome. Metrics calls its neighbour directly, as in 24C69. */
NSUInteger SBHScreenTypeForCurrentDevice(void) { return 27; }
__attribute__((noinline)) double SBHDisplayCornerRadiusForScreenType(NSUInteger type) { return type == 27 ? 62 : 0; }
UIRectCornerRadii SBHDisplayCornerMetricsForScreenType(NSUInteger type)
{
    double r = type == 27 ? 62 : 0;
    return (UIRectCornerRadii){r, r, r, r};
}

#elif defined(INSERT)
#import <objc/runtime.h>
#include "ScreenCorners.h"
UIRectCornerRadii sceneRadii;
static void *initScene(void *self, SEL selector, UIRectCornerRadii r) { (void)selector; sceneRadii = r; return self; }

/* A category of SpringBoardHome's on a class of BaseBoard's. macOS may have the class loaded, but not the method. */
static void addSceneMethod(void)
{
    Class cls = objc_getClass("BSCornerRadiusConfiguration");
    if (!cls)
        objc_registerClassPair(cls = objc_allocateClassPair(NSObject.class, "BSCornerRadiusConfiguration", 0));
    class_addMethod(cls, sel_registerName("sbh_initWithCornerMetrics:"), (IMP)initScene, "@48@0:8{UIRectCornerRadii=dddd}16");
}

__attribute__((constructor)) static void install(void)
{
    addSceneMethod();
    if (strcmp(getprogname(), "InputUI"))
        oneios_install_screen_corners();
    oneios_install_keyboard_corners();
}

#else
static float panel = 2;
__attribute__((visibility("default"))) float MGGetFloat32Answer(CFStringRef key, float other)
{
    return CFEqual(key, CFSTR("DeviceCornerRadius")) ? panel : other;
}

static const UIRectCornerRadii kStock = {62, 62, 62, 62};
static double scale = 1;
static double displayRadius = 2;

#define CARD_CLASS(name) @interface name : NSObject @end @implementation name \
    - (UIRectCornerRadii)cornerRadiiForIndex:(NSUInteger)index \
        { double r = index ? 62 : displayRadius; return (UIRectCornerRadii){r, r, r, r}; } \
    - (double)scaleForIndex:(NSUInteger)index { (void)index; return scale; } @end
CARD_CLASS(SBHomeGestureSwitcherModifier)
CARD_CLASS(SBHomeGestureToHomeSwitcherModifier)
CARD_CLASS(SBHomeToFullScreenCenterZoomSwitcherModifier)
CARD_CLASS(SBFullScreenToHomeCenterZoomDownSwitcherModifier)
CARD_CLASS(SBDeckToFullScreenSwitcherModifier)
CARD_CLASS(SBDosidoSwitcherModifier)
CARD_CLASS(SBArcSwipeSwitcherModifier)
CARD_CLASS(_SBFullScreenAppFloorSwitcherModifier)

@interface UISMutableDeviceContext : NSObject { @public id last; } @end
@implementation UISMutableDeviceContext
- (void)setDeviceInfoValue:(id)value forKey:(id)key { (void)key; last = value; }
@end
@interface SBFluidSwitcherViewController : NSObject @end
@implementation SBFluidSwitcherViewController
- (UIRectCornerRadii)displayCornerRadii { return kStock; }
@end
@interface SBCoverSheetSlidingViewController : NSObject @end
@implementation SBCoverSheetSlidingViewController
- (UIRectCornerRadii)_displayCornerMetrics { return kStock; }
@end
@interface SBDeviceApplicationSceneViewController : NSObject @end
@implementation SBDeviceApplicationSceneViewController
- (UIRectCornerRadii)_displayCornerRadii { return kStock; }
@end
@interface SBDeckSwitcherModifier : NSObject @end
@implementation SBDeckSwitcherModifier
- (double)_unscaledCardCornerRadius { return displayRadius; }
@end
@interface SBHAddWidgetButton : NSObject @end
@implementation SBHAddWidgetButton
- (CGRect)bounds { return CGRectMake(0, 0, 60, 44); }
- (double)_buttonCornerRadius { return displayRadius - 24; }
@end
/* 24C69: the largest corner is the screen's radius less a margin of 14. */
@interface SBUISystemApertureLayoutMetrics : NSObject @end
@implementation SBUISystemApertureLayoutMetrics
- (double)displayCornerRadiusIgnoringZoom { return displayRadius; }
- (double)maximumContinuousCornerRadius { return displayRadius - 14; }
@end
@interface SBSAPlatformMetricsContextMutator : NSObject { @public double radius; } @end
@implementation SBSAPlatformMetricsContextMutator
- (void)setDisplayCornerRadius:(double)value { radius = value; }
@end
@interface UIKBBackdropView : NSObject { @public double top; BOOL device; } @end
@implementation UIKBBackdropView
- (void)_updateCornerRadiiIfNecessaryWithTopRadius:(double)radius useDeviceCorners:(BOOL)corners
{
    top = radius;
    device = corners;
}
@end

#ifdef SPRINGBOARD
static void all(UIRectCornerRadii r, double want)
{
    assert(r.a == want && r.b == want && r.c == want && r.d == want);
}

static UIRectCornerRadii radii(NSString *name, SEL selector)
{
    return ((UIRectCornerRadii (*)(id, SEL))objc_msgSend)([NSClassFromString(name) new], selector);
}

static UIRectCornerRadii card(NSString *name, NSUInteger index)
{
    return ((UIRectCornerRadii (*)(id, SEL, NSUInteger))objc_msgSend)([NSClassFromString(name) new],
        @selector(cornerRadiiForIndex:), index);
}
#endif

static void keyboard(BOOL square)
{
    UIKBBackdropView *tray = [UIKBBackdropView new];
    [tray _updateCornerRadiiIfNecessaryWithTopRadius:27 useDeviceCorners:YES];
    assert(square ? tray->top == 0 && !tray->device : tray->top == 27 && tray->device);
    [tray _updateCornerRadiiIfNecessaryWithTopRadius:27 useDeviceCorners:NO];
    assert(tray->top == 27 && !tray->device);
}

int main(int argc, char **argv)
{
    @autoreleasepool {
        BOOL stock = argc > 1 && !strcmp(argv[1], "iphone");
        if (stock)
            panel = displayRadius = 62;
#ifdef SPRINGBOARD
        const double want = stock ? 62 : 2;
        assert(SBHDisplayCornerRadiusForScreenType(27) == want && SBHDisplayCornerRadiusForScreenType(1) == 0);
        all(SBHDisplayCornerMetricsForScreenType(27), want);
        UISMutableDeviceContext *context = [UISMutableDeviceContext new];
        [context setDeviceInfoValue:@62.0 forKey:@"UISDeviceContextDeviceCornerRadiusKey"];
        assert([context->last doubleValue] == want);
        [context setDeviceInfoValue:@62.0 forKey:@"UISDeviceContextDeviceClassKey"];
        assert([context->last doubleValue] == 62);
        all(radii(@"SBFluidSwitcherViewController", @selector(displayCornerRadii)), want);
        all(radii(@"SBCoverSheetSlidingViewController", @selector(_displayCornerMetrics)), want);
        all(radii(@"SBDeviceApplicationSceneViewController", @selector(_displayCornerRadii)), want);
        void *scene = &panel;
        UIRectCornerRadii *seen = dlsym(RTLD_DEFAULT, "sceneRadii");
        IMP init = class_getMethodImplementation(NSClassFromString(@"BSCornerRadiusConfiguration"),
            sel_registerName("sbh_initWithCornerMetrics:"));
        assert(((void *(*)(void *, SEL, UIRectCornerRadii))init)(scene, NULL, (UIRectCornerRadii){62, 0, 30, 62}) == scene);
        assert(seen->a == want && seen->b == 0 && seen->c == 30 && seen->d == want);
        for (NSString *name in @[@"SBHomeGestureSwitcherModifier", @"SBHomeGestureToHomeSwitcherModifier",
                 @"SBHomeToFullScreenCenterZoomSwitcherModifier", @"SBFullScreenToHomeCenterZoomDownSwitcherModifier"]) {
            scale = 1;
            all(card(name, 0), stock ? 62 : 0);
            scale = 0.5;
            all(card(name, 0), 62);
            all(card(name, 1), 62);
        }
        for (NSString *name in @[@"SBDeckToFullScreenSwitcherModifier", @"SBDosidoSwitcherModifier",
                 @"SBArcSwipeSwitcherModifier", @"_SBFullScreenAppFloorSwitcherModifier"]) {
            all(card(name, 0), stock ? 62 : 0);
            all(card(name, 1), 62);
        }
        assert([[SBDeckSwitcherModifier new] _unscaledCardCornerRadius] == 62);
        SBUISystemApertureLayoutMetrics *island = [SBUISystemApertureLayoutMetrics new];
        SBSAPlatformMetricsContextMutator *aperture = [SBSAPlatformMetricsContextMutator new];
        [aperture setDisplayCornerRadius:displayRadius];
        assert([island maximumContinuousCornerRadius] == 48 && [island displayCornerRadiusIgnoringZoom] == 62);
        assert(aperture->radius == 62);
        assert([[SBHAddWidgetButton new] _buttonCornerRadius] == (stock ? 38 : 22));
#endif
        keyboard(!stock);
        printf("screen corners: %s %s passed\n", getprogname(), stock ? "iphone" : "square");
    }
    return 0;
}
#endif
