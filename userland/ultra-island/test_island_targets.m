/* SPDX-License-Identifier: MIT */
/* Objective-C runtime fixture for the 24B156 window / controller hierarchy.
 * No UIKit, Foundation, Apple files, or device needed. */
#import <objc/runtime.h>
#include <assert.h>
#include <stdio.h>
#include "ultra_island_geometry.h"

typedef unsigned long NSUInteger;
typedef long NSInteger;
typedef double CGFloat;
typedef struct CGSize { double width, height; } CGSize;
typedef struct UIEdgeInsets { double top, left, bottom, right; } UIEdgeInsets;

__attribute__((objc_root_class))
@interface IslandObject {
    Class isa;
}
+ (id)new;
- (BOOL)isKindOfClass:(Class)cls;
@end
@implementation IslandObject
+ (id)new { return class_createInstance(self, 0); }
- (BOOL)isKindOfClass:(Class)cls
{
    for (Class c = object_getClass(self); c; c = class_getSuperclass(c))
        if (c == cls)
            return YES;
    return NO;
}
@end

@interface NSArray : IslandObject {
@public
    id entry;
}
- (NSUInteger)count;
- (id)objectAtIndex:(NSUInteger)i;
@end
@implementation NSArray
- (NSUInteger)count { return entry != nil; }
- (id)objectAtIndex:(NSUInteger)i { assert(i == 0); return entry; }
@end

@interface UIViewController : IslandObject {
@public
    NSArray *children;
}
- (NSArray *)childViewControllers;
@end
@implementation UIViewController
- (NSArray *)childViewControllers { return children; }
@end

typedef ultra_island_rect CGRect;
static CGRect CGRectMake(double x, double y, double width, double height)
{
    return (CGRect){x, y, width, height};
}

@interface CALayer : IslandObject {
    CALayer *_mask;
}
@property(nonatomic, assign) CALayer *mask;
@end
@implementation CALayer
@synthesize mask = _mask;
@end

@interface UIView : IslandObject {
    CGRect _frame;
    double _alpha;
    BOOL _opaque, _interactive;
    CALayer *_layer;
    UIView *_maskView;
@public
    unsigned maskWrites;
}
@property(nonatomic) CGRect frame;
@property(nonatomic) double alpha;
@property(nonatomic) BOOL opaque, userInteractionEnabled;
@property(nonatomic, readonly) CALayer *layer;
@property(nonatomic, assign) UIView *maskView;
@end
@implementation UIView
@synthesize frame = _frame, alpha = _alpha, opaque = _opaque, userInteractionEnabled = _interactive;
- (CALayer *)layer
{
    if (!_layer)
        _layer = [CALayer new];
    return _layer;
}
- (UIView *)maskView { return _maskView; }
- (void)setMaskView:(UIView *)mask
{
    ++maskWrites;
    _maskView = mask;
    self.layer.mask = mask.layer;
}
@end
@interface UIWindow : UIView {
@public
    UIViewController *root;
}
- (UIViewController *)rootViewController;
@end
@implementation UIWindow
- (UIViewController *)rootViewController { return root; }
@end
@interface SBSystemApertureWindow : UIWindow @end
@implementation SBSystemApertureWindow @end
@interface _SBSystemApertureMagiciansCurtainView : UIView @end
@implementation _SBSystemApertureMagiciansCurtainView @end
@interface SBSystemApertureContainerView : UIView @end
@implementation SBSystemApertureContainerView @end
@interface SBSystemApertureViewController : UIViewController {
@public
    UIView *_magiciansCurtainView;
    UIView *_highLevelMagiciansCurtainView;
    UIView *primary;
    int nonObject;
}
- (id)_primaryContainerView;
@end
@implementation SBSystemApertureViewController
- (id)_primaryContainerView { return primary; }
@end

@interface SBSAPreferences : IslandObject {
@public
    NSArray *elements;
    id indicator;
}
- (id)elementDescriptions;
- (id)indicatorContainerViewDescription;
@end
@implementation SBSAPreferences
- (id)elementDescriptions { return elements; }
- (id)indicatorContainerViewDescription { return indicator; }
@end

/* Like UIKit's: the first message to the class asks for the displays, which must not happen in the constructor. */
static unsigned screenInitializations, listInitializations;
@interface UIScreen : IslandObject @end
@implementation UIScreen
+ (void)initialize { ++screenInitializations; }
- (CGFloat)_displayCornerRadius { return 2; }
@end

#include "ultra_island_targets.h"

@interface HomeList : IslandObject
- (id)layoutMetrics;
- (id)iconLocation;
@end
@implementation HomeList
- (id)layoutMetrics { return nil; }
- (id)iconLocation { return nil; }
@end

@interface HomeMetrics : IslandObject {
    CGSize _spacing;
    UIEdgeInsets _insets;
}
@property(nonatomic) CGSize iconSpacing;
@property(nonatomic) UIEdgeInsets iconInsets;
@end
@implementation HomeMetrics
@synthesize iconSpacing = _spacing, iconInsets = _insets;
- (NSUInteger)columns { return 4; }
- (NSUInteger)rows { return 7; }
- (CGSize)iconSize { return (CGSize){60, 60}; }
@end

/* A struct of the wrong return width must leave the whole grid untouched. */
@interface WrongMetrics : HomeMetrics
@end
@implementation WrongMetrics
@end

@interface IconList : UIView @end
@implementation IconList
+ (void)initialize { ++listInitializations; }
@end

@interface VolumeSlider : IslandObject @end
@implementation VolumeSlider
- (BOOL)positionsAtTrailingEdgeForInterfaceOrientation:(NSInteger)orientation { (void)orientation; return NO; }
- (CGFloat)majorAxisCenterWithButtons:(CGFloat)buttons forInterfaceOrientation:(NSInteger)orientation bounds:(CGRect)bounds
{
    (void)orientation;
    (void)bounds;
    return buttons;
}
@end
/* A changed argument order must leave the slider alone. */
@interface WrongSlider : VolumeSlider @end
@implementation WrongSlider @end

static void checkVolumeABI(void)
{
    Class slider = objc_getClass("VolumeSlider"), wrong = objc_getClass("WrongSlider");
    SEL trailing = sel_registerName("positionsAtTrailingEdgeForInterfaceOrientation:");
    assert(checkedMethod(slider, trailing, @encode(BOOL), @encode(NSInteger)));
    assert(volumeCenterMethod(slider) && volumeCenterMethod(wrong));
    assert(!volumeCenterMethod(Nil) && !volumeCenterMethod(objc_getClass("UIView")));
    SEL center = sel_registerName("majorAxisCenterWithButtons:forInterfaceOrientation:bounds:");
    assert(class_addMethod(wrong, center, method_getImplementation(volumeCenterMethod(slider)), "dqd{?=dddd}"));
    assert(!volumeCenterMethod(wrong) && volumeCenterMethod(slider));
}

typedef struct UIRectCornerRadii { double topLeft, bottomLeft, bottomRight, topRight; } UIRectCornerRadii;
@interface CornerOwner : IslandObject @end
@implementation CornerOwner
- (UIRectCornerRadii)displayCornerRadii { return (UIRectCornerRadii){62, 62, 62, 62}; }
- (UIRectCornerRadii)cornerRadiiForIndex:(NSUInteger)index { (void)index; return [self displayCornerRadii]; }
- (id)sbh_initWithCornerMetrics:(UIRectCornerRadii)metrics { (void)metrics; return self; }
- (void)_updateCornerRadiiIfNecessaryWithTopRadius:(CGFloat)top useDeviceCorners:(BOOL)device { (void)top; (void)device; }
@end
@interface WrongCornerOwner : CornerOwner @end
@implementation WrongCornerOwner @end

/* The corner hooks pass four doubles in registers. Anything but the types read in 24C69 must leave the method alone. */
static void checkCornerABI(void)
{
    static const char *const radii[] = {ISLAND_CORNER_RADII}, *const index[] = {@encode(NSUInteger)};
    static const char *const keyboard[] = {@encode(CGFloat), @encode(BOOL)};
    static const char keyboardName[] = "_updateCornerRadiiIfNecessaryWithTopRadius:useDeviceCorners:";
    Class owner = objc_getClass("CornerOwner"), wrong = objc_getClass("WrongCornerOwner");
    assert(exactMethod(owner, "displayCornerRadii", ISLAND_CORNER_RADII, NULL, 0));
    assert(exactMethod(owner, "sbh_initWithCornerMetrics:", @encode(id), radii, 1));
    assert(exactMethod(owner, keyboardName, @encode(void), keyboard, 2));
    assert(!exactMethod(owner, "displayCornerRadii", @encode(CGFloat), NULL, 0));
    assert(!exactMethod(owner, "displayCornerRadius", @encode(CGFloat), NULL, 0));
    assert(!exactMethod(Nil, "displayCornerRadii", ISLAND_CORNER_RADII, NULL, 0));
    Method card = exactMethod(wrong, "cornerRadiiForIndex:", ISLAND_CORNER_RADII, index, 1);
    assert(card && class_addMethod(wrong, method_getName(card), method_getImplementation(card), "d@:Q"));
    assert(!exactMethod(wrong, "cornerRadiiForIndex:", ISLAND_CORNER_RADII, index, 1));
    assert(exactMethod(owner, "cornerRadiiForIndex:", ISLAND_CORNER_RADII, index, 1));
}

static void checkEarlyLookups(void)
{
    Class list = objc_getClass("IconList"), view = objc_getClass("UIView");
    assert(islandInherits(list, view) && islandInherits(view, view));
    assert(!islandInherits(view, list) && !islandInherits(Nil, view) && !islandInherits(list, Nil));
    Method radius = exactMethod(objc_getClass("UIScreen"), "_displayCornerRadius", @encode(CGFloat), NULL, 0);
    assert(radius && method_getImplementation(radius));
    assert(screenInitializations == 0 && listInitializations == 0);
    // The fixture notices a message: this is what the constructor did with UIScreen.class.
    assert([UIScreen new] && [IconList new]);
    assert(screenInitializations == 1 && listInitializations == 1);
    puts("ultra-island: early class lookups run no +initialize");
}

static void checkGridABI(void)
{
    Class list = objc_getClass("HomeList"), metrics = objc_getClass("HomeMetrics");
    assert(homeGridMethods(list, metrics));
    assert(!homeGridMethods(Nil, metrics));
    assert(!homeGridMethods(list, Nil));
    assert(!homeGridMethods(objc_getClass("UIView"), metrics));
    Class wrong = objc_getClass("WrongMetrics");
    SEL selector = sel_registerName("iconSize");
    Method method = class_getInstanceMethod(metrics, selector);
    assert(class_addMethod(wrong, selector, method_getImplementation(method), "d@:"));
    assert(!homeGridMethods(list, wrong));
}

static void checkLayout(OneiOSIslandContent content, BOOL hasElement, BOOL hideActive,
    ultra_island_mode mode, double expectedAlpha, double expectedTop)
{
    // Boot 39's last saved offset and scale, with the stock alpha supplied by the view.
    ultra_island_preferences prefs = {mode, -10.9, 1.0, hideActive};
    if (islandNeedsStock(content, hasElement, hideActive))
        prefs.mode = ULTRA_ISLAND_STANDARD;
    ultra_island_rect stock = {177, 11, 126, 37};
    ultra_island_layout layout = ultra_island_compute(480, 1040, stock, 0.7, content == IslandActivity, prefs);
    assert(layout.alpha == expectedAlpha);
    assert(layout.frame.y == expectedTop);
}

static void checkIdleTransition(UIView *view)
{
    // Boot 40 dismissed the charging element, then repeatedly compared the
    // current view alpha with the same target. Interactive playback can pass
    // through zero, so test an already-transparent view entering Off as well.
    UIView *owned = nil;
    unsigned transitions = 0;
    view.alpha = 0;
    for (unsigned i = 0; i < 128; ++i) {
        owned = islandUpdateOffMask(view, owned, YES);
        if (view.alpha != 1) {
            ++transitions;
            view.alpha = 1;
        }
        assert(owned && view.maskView == owned && owned.alpha == 0);
        assert(!owned.userInteractionEnabled && !owned.opaque);
    }
    assert(transitions == 1 && view.alpha == 1 && view->maskWrites == 1);
    view.alpha = 0.7;
    // Privacy wins even if the user keeps activity expansion disabled.
    owned = islandUpdateOffMask(view, owned, !islandNeedsStock(IslandIndicator, NO, YES));
    assert(!owned && !view.maskView && view.alpha == 0.7 && view->maskWrites == 2);
    owned = islandUpdateOffMask(view, owned, !islandNeedsStock(IslandActivity, YES, NO));
    assert(!owned && !view.maskView && view->maskWrites == 2);
    owned = islandUpdateOffMask(view, owned, !islandNeedsStock(IslandActivity, YES, YES));
    assert(owned && view.maskView == owned && view.alpha == 0.7);
    // Another owner can replace our mask. Restoration must not remove theirs.
    UIView *stock = [UIView new];
    view.maskView = stock;
    owned = islandUpdateOffMask(view, owned, NO);
    assert(!owned && view.maskView == stock);
    assert(!islandUpdateOffMask(view, nil, YES) && view.maskView == stock);
    view.maskView = nil;
    CALayer *shape = [CALayer new];
    view.layer.mask = shape;
    assert(!islandUpdateOffMask(view, nil, YES) && view.layer.mask == shape);
    view.layer.mask = nil;
}

int main(void)
{
    checkEarlyLookups();
    checkGridABI();
    checkVolumeABI();
    checkCornerABI();
    // Boot 39 created both windows about 2.7 s before the hook was installed.
    // No future viewWillLayoutSubviews or setFrame: is part of this fixture.
    SBSystemApertureViewController *owner = [SBSystemApertureViewController new];
    owner->_magiciansCurtainView = [_SBSystemApertureMagiciansCurtainView new];
    owner->_highLevelMagiciansCurtainView = [_SBSystemApertureMagiciansCurtainView new];
    UIWindow *main = [SBSystemApertureWindow new];
    main->root = [UIViewController new];
    main->root->children = [NSArray new];
    main->root->children->entry = owner;
    UIWindow *high = [SBSystemApertureWindow new];
    high->root = [UIViewController new]; // separate indicator portal controller
    UIWindow *unrelated = [UIWindow new];
    unrelated->root = main->root;
    OneiOSIslandTargets targets = islandTargets();
    UIViewController *found = islandControllerInWindow(targets, main);
    assert(found == owner);
    assert(!islandControllerInWindow(targets, high));
    assert(!islandControllerInWindow(targets, unrelated));
    assert(islandCover(targets, found, targets.regular) == owner->_magiciansCurtainView);
    assert(islandCover(targets, found, targets.highLevel) == owner->_highLevelMagiciansCurtainView);
    assert(!islandPrimary(targets, found));
    assert(!islandCover(targets, high->root, targets.regular));
    assert(!islandObjectIvar(targets.controller, "nonObject"));
    assert(!islandObjectIvar(targets.controller, "missing"));

    SBSAPreferences *prefs = [SBSAPreferences new];
    prefs->elements = [NSArray new];
    assert(islandContent(targets, prefs) == IslandIdle);
    assert(islandCoverOwnsIdleShape(IslandIdle, NO, YES));
    assert(!islandCoverOwnsIdleShape(IslandIdle, NO, NO));
    assert(!islandCoverOwnsIdleShape(IslandIdle, YES, YES));
    assert(!islandCoverOwnsIdleShape(IslandActivity, NO, YES));
    assert(!islandCoverOwnsIdleShape(IslandIndicator, NO, YES));
    assert(!islandCoverOwnsIdleShape(IslandUnknown, NO, YES));
    checkLayout(IslandIdle, NO, NO, ULTRA_ISLAND_OFF, 0, 11);
    checkLayout(IslandIdle, NO, NO, ULTRA_ISLAND_PUNCH_DOT, 0.7, 11.0 - 10.9);
    checkLayout(IslandIdle, YES, NO, ULTRA_ISLAND_OFF, 0, 11); // dismissed controller still alive
    checkLayout(IslandIdle, YES, NO, ULTRA_ISLAND_STANDARD, 0.7, 11);
    checkLayout(IslandUnknown, YES, YES, ULTRA_ISLAND_OFF, 0.7, 11);
    owner->primary = [SBSystemApertureContainerView new];
    assert(islandPrimary(targets, found) == owner->primary);
    checkIdleTransition(owner->_magiciansCurtainView);
    checkIdleTransition(owner->_highLevelMagiciansCurtainView);
    checkIdleTransition(owner->primary);
    puts("ultra-island: 128 identical Off updates per view, one alpha transition and one mask assignment");
    prefs->elements->entry = owner;
    assert(islandContent(targets, prefs) == IslandActivity);
    checkLayout(IslandActivity, YES, NO, ULTRA_ISLAND_OFF, 0.7, 11);
    checkLayout(IslandActivity, YES, YES, ULTRA_ISLAND_OFF, 0, 11);
    checkLayout(IslandActivity, YES, NO, ULTRA_ISLAND_PUNCH_DOT, 0.7, 11);
    prefs->indicator = high;
    assert(islandContent(targets, prefs) == IslandIndicator);
    checkLayout(IslandIndicator, YES, YES, ULTRA_ISLAND_OFF, 0.7, 11);
    checkLayout(IslandIndicator, NO, YES, ULTRA_ISLAND_PUNCH_DOT, 0.7, 11);
    prefs->elements->entry = nil;
    assert(islandContent(targets, prefs) == IslandIndicator);
    prefs->indicator = nil;
    assert(islandContent(targets, prefs) == IslandIdle);
    assert(islandContent(targets, owner) == IslandUnknown);
    owner->primary = [UIView new];
    assert(!islandPrimary(targets, found));
    owner->_magiciansCurtainView = owner->primary;
    assert(!islandCover(targets, found, targets.regular));
    assert(islandCover(targets, found, targets.highLevel) == owner->_highLevelMagiciansCurtainView);
    main->root = owner;
    assert(islandControllerInWindow(targets, main) == owner);
    puts("ultra-island: late 24B156 window discovery, detached covers, primary replacement and activity passed");
    return 0;
}
