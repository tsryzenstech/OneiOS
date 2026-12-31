/* SPDX-License-Identifier: MIT */
#ifndef ONEIOS_ULTRA_ISLAND_TARGETS_H
#define ONEIOS_ULTRA_ISLAND_TARGETS_H

#import <objc/runtime.h>
#include <string.h>

typedef id (*IslandGetter)(id, SEL);

/* GNU libobjc includes the argument frame size/offset after the type. */
static BOOL islandTypeMatches(const char *type, const char *expected)
{
    size_t len = strlen(expected);
    return !strncmp(type, expected, len) && type[len + strspn(type + len, "0123456789")] == '\0';
}

static Method checkedMethod(Class cls, SEL selector, const char *result, const char *argument)
{
    Method method = cls ? class_getInstanceMethod(cls, selector) : NULL;
    if (!method || method_getNumberOfArguments(method) != (argument ? 3 : 2))
        return NULL;
    char type[129] = {0};
    method_getReturnType(method, type, sizeof type - 1);
    if (!islandTypeMatches(type, result))
        return NULL;
    if (argument) {
        method_getArgumentType(method, 2, type, sizeof type - 1);
        if (!islandTypeMatches(type, argument))
            return NULL;
    }
    return method;
}

/* The library's constructor installs these adapters before SpringBoard's main. A message to a UIKit class there runs its
 * +initialize, and UIScreen's asks the render server for the displays. backboardd refuses that until its window server is
 * ready, and QuartzCore aborts the process after 5 s of refusals. SpringBoard's own main asks only later. So look
 * classes up by name and walk them with the runtime's functions, which run no +initialize for a method that exists. */
static BOOL islandInherits(Class cls, Class base)
{
    for (Class c = cls; c && base; c = class_getSuperclass(c))
        if (c == base)
            return YES;
    return NO;
}

static Method screenCornerRadiusMethod(void)
{
    return checkedMethod(objc_getClass("UIScreen"), sel_registerName("_displayCornerRadius"), @encode(CGFloat), NULL);
}

/* Only install if each argument and result used by the grid adapter still
 * matches. A change to the return convention for either struct is fatal. */
static BOOL homeGridMethods(Class list, Class metrics)
{
    return checkedMethod(list, sel_registerName("iconLocation"), @encode(id), NULL) &&
        checkedMethod(list, sel_registerName("layoutMetrics"), @encode(id), NULL) &&
        checkedMethod(metrics, sel_registerName("columns"), @encode(NSUInteger), NULL) &&
        checkedMethod(metrics, sel_registerName("rows"), @encode(NSUInteger), NULL) &&
        checkedMethod(metrics, sel_registerName("iconSize"), @encode(CGSize), NULL) &&
        checkedMethod(metrics, sel_registerName("iconSpacing"), @encode(CGSize), NULL) &&
        checkedMethod(metrics, sel_registerName("setIconSpacing:"), @encode(void), @encode(CGSize)) &&
        checkedMethod(metrics, sel_registerName("iconInsets"), @encode(UIEdgeInsets), NULL) &&
        checkedMethod(metrics, sel_registerName("setIconInsets:"), @encode(void), @encode(UIEdgeInsets));
}

static BOOL methodTakes(Method method, const char *result, const char *const *arguments, unsigned count)
{
    if (!method || method_getNumberOfArguments(method) != count + 2)
        return NO;
    char type[129] = {0};
    method_getReturnType(method, type, sizeof type - 1);
    if (!islandTypeMatches(type, result))
        return NO;
    for (unsigned i = 0; i < count; ++i) {
        method_getArgumentType(method, i + 2, type, sizeof type - 1);
        if (!islandTypeMatches(type, arguments[i]))
            return NO;
    }
    return YES;
}

/* majorAxisCenterWithButtons:forInterfaceOrientation:bounds: takes a struct and returns a double, so every type counts. */
static Method volumeCenterMethod(Class slider)
{
    static const char *const arguments[] = {@encode(CGFloat), @encode(NSInteger), @encode(CGRect)};
    Method method = slider ? class_getInstanceMethod(slider,
        sel_registerName("majorAxisCenterWithButtons:forInterfaceOrientation:bounds:")) : NULL;
    return methodTakes(method, @encode(CGFloat), arguments, 3) ? method : NULL;
}

/* The method that makes an app scene's corner radii, if it and the value class still have the 24C69 signatures. */
static Method sceneCornersMethod(Class handle, Class corners)
{
    static const char *const arguments[] = {@encode(id), @encode(id), @encode(BOOL), @encode(id)};
    static const char *const radii[] = {@encode(CGFloat), @encode(CGFloat), @encode(CGFloat), @encode(CGFloat)};
    static const char *const getters[] = {"topLeft", "bottomLeft", "bottomRight", "topRight"};
    if (!handle || !corners)
        return NULL;
    for (unsigned i = 0; i < 4; ++i)
        if (!checkedMethod(corners, sel_registerName(getters[i]), @encode(CGFloat), NULL))
            return NULL;
    SEL init = sel_registerName("initWithTopLeft:bottomLeft:bottomRight:topRight:");
    if (!methodTakes(class_getInstanceMethod(corners, init), @encode(id), radii, 4))
        return NULL;
    Method method = class_getInstanceMethod(handle, sel_registerName(
        "_sceneCornerRadiusConfigurationForLayoutWindowScene:displayIdentity:isPrimary:splitPIPContext:"));
    return methodTakes(method, @encode(id), arguments, 4) ? method : NULL;
}

/* On 24B156 the regular and super-high-level sensor covers belong to the same
 * controller. They need not share a window or have a primary container. */
typedef struct {
    Class window;
    Class controller;
    Class curtain;
    Class container;
    Ivar regular;
    Ivar highLevel;
    IslandGetter primary;
    Class preferences;
    IslandGetter indicator;
    IslandGetter elements;
} OneiOSIslandTargets;

static Ivar islandObjectIvar(Class cls, const char *name)
{
    Ivar ivar = cls ? class_getInstanceVariable(cls, name) : NULL;
    const char *type = ivar ? ivar_getTypeEncoding(ivar) : NULL;
    return type && type[0] == '@' ? ivar : NULL;
}

static IslandGetter islandGetter(Class cls, const char *name)
{
    Method method = checkedMethod(cls, sel_registerName(name), @encode(id), NULL);
    return method ? (IslandGetter)method_getImplementation(method) : NULL;
}

static OneiOSIslandTargets islandTargets(void)
{
    Class controller = objc_getClass("SBSystemApertureViewController");
    Class preferences = objc_getClass("SBSAPreferences");
    return (OneiOSIslandTargets){
        objc_getClass("SBSystemApertureWindow"),
        controller,
        objc_getClass("_SBSystemApertureMagiciansCurtainView"),
        objc_getClass("SBSystemApertureContainerView"),
        islandObjectIvar(controller, "_magiciansCurtainView"),
        islandObjectIvar(controller, "_highLevelMagiciansCurtainView"),
        islandGetter(controller, "_primaryContainerView"),
        preferences,
        islandGetter(preferences, "indicatorContainerViewDescription"),
        islandGetter(preferences, "elementDescriptions"),
    };
}

/* 24B156 puts a capture-visibility shim at the root of each Jindo window.
 * Its loaded child owns the real views. Do not load unrelated controllers or
 * walk the entire SpringBoard view tree on layout or on each slider tick. */
static UIViewController *islandControllerInWindow(OneiOSIslandTargets targets, UIWindow *window)
{
    if (!targets.window || !targets.controller || ![window isKindOfClass:targets.window])
        return nil;
    UIViewController *root = window.rootViewController;
    if ([root isKindOfClass:targets.controller])
        return root;
    NSArray *children = root.childViewControllers;
    for (NSUInteger i = 0; i < children.count; ++i) {
        UIViewController *child = [children objectAtIndex:i];
        if ([child isKindOfClass:targets.controller])
            return child;
    }
    return nil;
}

static UIView *islandCover(OneiOSIslandTargets targets, UIViewController *controller, Ivar ivar)
{
    if (!ivar || !targets.curtain || ![controller isKindOfClass:targets.controller])
        return nil;
    id cover = object_getIvar(controller, ivar);
    return [cover isKindOfClass:targets.curtain] ? cover : nil;
}

static UIView *islandPrimary(OneiOSIslandTargets targets, UIViewController *controller)
{
    if (!targets.primary || !targets.container || ![controller isKindOfClass:targets.controller])
        return nil;
    id view = targets.primary(controller, sel_registerName("_primaryContainerView"));
    return [view isKindOfClass:targets.container] ? view : nil;
}

typedef enum {
    IslandUnknown, IslandIdle, IslandActivity, IslandIndicator,
} OneiOSIslandContent;

/* Mirror SBSAContextAndPreferencesRepresentAnyContentVisible. An outgoing
 * controller is weakly held and can survive its dismissal. A distinct privacy
 * indicator must never inherit the user's hide-active preference. */
static OneiOSIslandContent islandContent(OneiOSIslandTargets targets, id preferences)
{
    if (!targets.indicator || !targets.elements || ![preferences isKindOfClass:targets.preferences])
        return IslandUnknown;
    if (targets.indicator(preferences, sel_registerName("indicatorContainerViewDescription")))
        return IslandIndicator;
    NSArray *descriptions = targets.elements(preferences, sel_registerName("elementDescriptions"));
    if (descriptions && ![descriptions isKindOfClass:objc_getClass("NSArray")])
        return IslandUnknown;
    return descriptions.count ? IslandActivity : IslandIdle;
}

static BOOL islandNeedsStock(OneiOSIslandContent content, BOOL hasElement, BOOL hideActive)
{
    return content == IslandIndicator || (content == IslandActivity && !hideActive) ||
        (content == IslandUnknown && hasElement);
}

// The sensor covers already draw the compact silhouette. Keep the empty
// content container at the bounds and center that SpringBoard validates.
static BOOL islandCoverOwnsIdleShape(OneiOSIslandContent content, BOOL curtain, BOOL compactCover)
{
    return !curtain && compactCover && content == IslandIdle;
}

/* 24B156 reads the model alpha back after a transition. Clamping it to zero in
 * Off made the same transition start again at each preference validation. A
 * transparent mask on just this view leaves SpringBoard's value untouched.
 * Never replace a UIKit or Core Animation mask belonging to the system. */
static UIView *islandUpdateOffMask(UIView *view, UIView *owned, BOOL hide)
{
    if (owned && view.maskView == owned) {
        if (hide)
            return owned;
        view.maskView = nil;
    } else if (hide && !view.maskView && !view.layer.mask) {
        UIView *clear = [UIView new];
        clear.frame = CGRectMake(0, 0, 1, 1);
        clear.opaque = NO;
        clear.userInteractionEnabled = NO;
        clear.alpha = 0;
        view.maskView = clear;
        return clear;
    }
    return nil;
}

#endif
