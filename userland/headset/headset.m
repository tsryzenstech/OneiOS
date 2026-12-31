/* SPDX-License-Identifier: MIT */
/*
 * liboneios-headset.dylib: shows one Bluetooth headset, chosen by the owner on its page in Settings, as AirPods Max.
 * Loaded by iKernel (runtime/ikernel/src/proc.rs) into three processes, each with its own part:
 *   Preferences      the two switches on the headset's page; they write kSettingsPath
 *   SpringBoard      the model string behind the route's name and symbol, the listening modes, the volume limit
 *   audioaccessoryd  the connection banner in the Dynamic Island, with the AirPods Max clip iOS has on disk
 * bluetoothd is not touched: to it, and to every Apple service, the headset stays what it is (README.md).
 * A class, method or symbol that is missing or has another signature leaves iOS as it was. No log line has the address.
 */
#import <Foundation/Foundation.h>
#import <mach-o/dyld.h>
#import <objc/message.h>
#import <objc/runtime.h>
#include <dlfcn.h>
#include <notify.h>
#include <os/lock.h>
#include <stdatomic.h>
#include <sys/stat.h>

#include "headset_logic.h"

#define LOG(format, ...) NSLog(@"oneios-headset: " format, ##__VA_ARGS__)

#ifndef HEADSET_SETTINGS_PATH
#define HEADSET_SETTINGS_PATH "/private/var/mobile/Library/Preferences/com.oneios.headset.plist"
#endif
static NSString *const kSettingsPath = @HEADSET_SETTINGS_PATH;
static const char kChanged[] = "com.oneios.headset.changed";
static NSString *const kCategory = @"Audio/Video";

#pragma mark Settings

typedef struct {
    bool enabled;
    headset_address address;
    const headset_protocol *protocol;
    bool limit;
    float cap;
} headset_settings;

static os_unfair_lock settingsLock = OS_UNFAIR_LOCK_INIT;
static headset_settings current;

static headset_settings settings(void)
{
    os_unfair_lock_lock(&settingsLock);
    headset_settings copy = current;
    os_unfair_lock_unlock(&settingsLock);
    return copy;
}

static id typed(NSDictionary *plist, NSString *key, Class cls)
{
    id value = plist[key];
    return [value isKindOfClass:cls] ? value : nil;
}

static NSDictionary *storedSettings(void)
{
    NSData *data = [NSData dataWithContentsOfFile:kSettingsPath];
    id plist = data ? [NSPropertyListSerialization propertyListWithData:data options:0 format:NULL error:NULL] : nil;
    return [plist isKindOfClass:NSDictionary.class] ? plist : nil;
}

static void loadSettings(void)
{
    NSDictionary *plist = storedSettings();
    NSNumber *limit = typed(plist, @"LimitVolume", NSNumber.class);
    NSNumber *cap = typed(plist, @"MaximumVolume", NSNumber.class);
    headset_settings next = { 0 };
    next.enabled = headset_address_parse([typed(plist, @"Address", NSString.class) UTF8String], &next.address);
    next.protocol = headset_protocol_find(headset_protocols,
        [typed(plist, @"VendorID", NSNumber.class) unsignedIntValue],
        [typed(plist, @"ProductID", NSNumber.class) unsignedIntValue]);
    next.limit = next.enabled && (!limit || limit.boolValue);
    next.cap = headset_cap(cap ? cap.doubleValue : 0);
    os_unfair_lock_lock(&settingsLock);
    current = next;
    os_unfair_lock_unlock(&settingsLock);
    LOG(@"settings: selected=%d limit=%d cap=%.3f", next.enabled, next.limit, next.cap);
}

static void watchSettings(dispatch_queue_t queue, dispatch_block_t changed)
{
    static int token;
    notify_register_dispatch(kChanged, &token, queue, ^(int unused) {
        (void)unused;
        loadSettings();
        changed();
    });
}

#pragma mark Hooks

/* The host test puts its stand-ins behind a prefix, so that it can never reach the Mac's own classes. */
#ifndef HEADSET_CLASS_PREFIX
#define HEADSET_CLASS_PREFIX ""
#endif
static Class iosClass(NSString *name)
{
    return NSClassFromString([@HEADSET_CLASS_PREFIX stringByAppendingString:name]);
}

/* The first letter of the return type and of each argument: "@@:" for -(id)get. */
static BOOL hasShape(Method method, const char *shape)
{
    if (!method || method_getNumberOfArguments(method) + 1 != strlen(shape))
        return NO;
    for (unsigned i = 0; shape[i]; i++) {
        char *type = i ? method_copyArgumentType(method, i - 1) : method_copyReturnType(method);
        BOOL same = type && type[0] == shape[i];
        free(type);
        if (!same)
            return NO;
    }
    return YES;
}

/* Fills *original first, so a replacement that runs at once finds it. */
static BOOL hook(Class cls, const char *name, const char *shape, IMP replacement, IMP *original)
{
    SEL selector = sel_registerName(name);
    Method method = cls ? class_getInstanceMethod(cls, selector) : NULL;
    if (!hasShape(method, shape)) {
        LOG(@"%s has no usable %s; left alone", cls ? class_getName(cls) : "(no class)", name);
        return NO;
    }
    *original = method_getImplementation(method);
    class_replaceMethod(cls, selector, replacement, method_getTypeEncoding(method));
    return YES;
}

#pragma mark SpringBoard

@protocol OneiOSOutputDevice
- (id)identifyingMACAddress;
- (id)deviceID;
@end

@protocol OneiOSOutputContext
+ (instancetype)sharedSystemAudioContext;
- (id)outputDevice;
@end

@protocol OneiOSSystemController
+ (instancetype)sharedAVSystemController;
- (BOOL)getVolume:(float *)volume forCategory:(NSString *)category;
- (BOOL)setVolumeTo:(float)volume forCategory:(NSString *)category;
@end

static id (*originalModel)(id, SEL);
static id (*originalModes)(id, SEL);
static BOOL (*originalSetMode)(id, SEL, id, NSError **);
static dispatch_queue_t volumeQueue;
static atomic_bool volumePending;

static BOOL isSelected(id device, const headset_settings *s)
{
    if (!s->enabled || !device)
        return NO;
    if ([device respondsToSelector:@selector(identifyingMACAddress)]) {
        id mac = [(id<OneiOSOutputDevice>)device identifyingMACAddress];
        if ([mac isKindOfClass:NSData.class] && [mac length] == 6)
            return headset_address_matches(&s->address, [mac bytes], [mac length]);
    }
    id name = [device respondsToSelector:@selector(deviceID)] ? [(id<OneiOSOutputDevice>)device deviceID] : nil;
    headset_address address;
    return [name isKindOfClass:NSString.class] && headset_address_parse([name UTF8String], &address)
        && headset_address_matches(&s->address, address.bytes, sizeof(address.bytes));
}

static id modelID(id self, SEL cmd)
{
    id model = originalModel(self, cmd);
    headset_settings s = settings();
    if (!isSelected(self, &s)
        || ([model isKindOfClass:NSString.class] && headset_is_apple_model([model UTF8String])))
        return model;
    return @HEADSET_MAX_MODEL;
}

/* iOS's own strings for the listening modes. */
static NSString *modeName(unsigned mode)
{
    const char *symbol = mode == HEADSET_MODE_OFF ? "AVOutputDeviceBluetoothListeningModeNormal"
        : mode == HEADSET_MODE_ANC               ? "AVOutputDeviceBluetoothListeningModeActiveNoiseCancellation"
                                                 : "AVOutputDeviceBluetoothListeningModeAudioTransparency";
    NSString *__unsafe_unretained *name = (NSString *__unsafe_unretained *)dlsym(RTLD_DEFAULT, symbol);
    return name ? *name : nil;
}

static const unsigned kModes[] = { HEADSET_MODE_OFF, HEADSET_MODE_TRANSPARENCY, HEADSET_MODE_ANC };

static id availableModes(id self, SEL cmd)
{
    headset_settings s = settings();
    unsigned modes = headset_protocol_modes(s.protocol);
    if (!modes || !isSelected(self, &s))
        return originalModes(self, cmd);
    NSMutableArray *names = [NSMutableArray array];
    for (size_t i = 0; i < sizeof(kModes) / sizeof(*kModes); i++) {
        NSString *name = modes & kModes[i] ? modeName(kModes[i]) : nil;
        if (name)
            [names addObject:name];
    }
    return names;
}

static BOOL setMode(id self, SEL cmd, id wanted, NSError **error)
{
    headset_settings s = settings();
    if (!isSelected(self, &s))
        return originalSetMode(self, cmd, wanted, error);
    unsigned mode = 0;
    for (size_t i = 0; i < sizeof(kModes) / sizeof(*kModes); i++) {
        if ([wanted isEqual:modeName(kModes[i])])
            mode = kModes[i];
    }
    const headset_command *command;
    headset_result result = headset_protocol_encode(s.protocol, mode, &command);
    /* There is no transport while headset_protocols is empty, so a command that encodes is not sent either. */
    LOG(@"listening mode %u not sent (result %d)", mode, result);
    if (error)
        *error = [NSError errorWithDomain:@"com.oneios.headset" code:result ? result : -1
            userInfo:@{ NSLocalizedDescriptionKey: @"This headset's noise control commands are not known." }];
    return NO;
}

/* Runs on volumeQueue: AVSystemController answers over IPC. */
static void enforceVolume(void)
{
    atomic_store(&volumePending, false);
    headset_settings s = settings();
    Class contextClass = iosClass(@"AVOutputContext");
    Class systemClass = iosClass(@"AVSystemController");
    if (!s.limit || ![contextClass respondsToSelector:@selector(sharedSystemAudioContext)]
        || ![systemClass respondsToSelector:@selector(sharedAVSystemController)])
        return;
    id context = [(Class<OneiOSOutputContext>)contextClass sharedSystemAudioContext];
    if (![context respondsToSelector:@selector(outputDevice)]
        || !isSelected([(id<OneiOSOutputContext>)context outputDevice], &s))
        return;
    id<OneiOSSystemController> system = [(Class<OneiOSSystemController>)systemClass sharedAVSystemController];
    float volume = 0;
    if ([system getVolume:&volume forCategory:kCategory] && headset_over_cap(volume, s.cap))
        LOG(@"volume %.3f limited to %.3f: %d", volume, s.cap, [system setVolumeTo:s.cap forCategory:kCategory]);
}

static void volumeMayHaveChanged(void)
{
    if (settings().limit && !atomic_exchange(&volumePending, true))
        dispatch_async(volumeQueue, ^{ enforceVolume(); });
}

static void startSpringBoard(void)
{
    Class device = iosClass(@"AVOutputDevice");
    BOOL model = hook(device, "modelID", "@@:", (IMP)modelID, (IMP *)&originalModel);
    /* The list first: without a list of modes nothing calls the setter. */
    BOOL modes = hook(device, "availableBluetoothListeningModes", "@@:", (IMP)availableModes, (IMP *)&originalModes)
        && hook(device, "setCurrentBluetoothListeningMode:error:", "B@:@^", (IMP)setMode, (IMP *)&originalSetMode);

    volumeQueue = dispatch_queue_create("com.oneios.headset.volume", DISPATCH_QUEUE_SERIAL);
    Class system = iosClass(@"AVSystemController");
    BOOL volume = system && hasShape(class_getInstanceMethod(system, @selector(getVolume:forCategory:)), "B@:^@")
        && hasShape(class_getInstanceMethod(system, @selector(setVolumeTo:forCategory:)), "B@:f@");
    if (volume) {
        for (NSString *name in @[
                 @"AVSystemController_SystemVolumeDidChangeNotification",
                 @"AVSystemController_EffectiveVolumeDidChangeNotification",
                 @"AVOutputContextOutputDeviceDidChangeNotification"
             ])
            [NSNotificationCenter.defaultCenter addObserverForName:name object:nil queue:nil
                usingBlock:^(NSNotification *note) {
                    (void)note;
                    volumeMayHaveChanged();
                }];
    }
    watchSettings(dispatch_get_main_queue(), ^{
        if (volume)
            volumeMayHaveChanged();
    });
    LOG(@"SpringBoard: model=%d modes=%d volume=%d", model, modes, volume);
    if (volume)
        volumeMayHaveChanged();
}

#pragma mark audioaccessoryd

@protocol OneiOSDiscovery
- (void)setDispatchQueue:(dispatch_queue_t)queue;
- (void)setLabel:(NSString *)label;
- (unsigned long long)discoveryFlags;
- (void)setDiscoveryFlags:(unsigned long long)flags;
- (void)setDeviceFoundHandler:(void (^)(id device))handler;
- (void)setDeviceLostHandler:(void (^)(id device))handler;
- (void)setInterruptionHandler:(void (^)(void))handler;
- (void)activateWithCompletion:(void (^)(NSError *error))completion;
- (void)invalidate;
@end

@protocol OneiOSDevice
- (NSData *)btAddressData;
- (unsigned int)connectedServices;
- (NSString *)name;
@end

@protocol OneiOSBanner
- (void)setCenterContentText:(NSString *)text;
- (void)setCenterContentItemsText:(NSString *)text;
- (void)setLeadingAccessoryImageName:(NSString *)name;
- (void)setTimeoutSeconds:(double)seconds;
- (void)setDispatchQueue:(dispatch_queue_t)queue;
- (void)activate;
- (void)invalidate;
@end

/* CBDiscovery's "connected devices", the flag of BTServicesDaemon's own list. It asks bluetoothd; it does not scan. */
static const unsigned long long kConnectedDevices = 0x200000;
static dispatch_queue_t bannerQueue;
static id<OneiOSDiscovery> discovery;
static id<OneiOSBanner> banner;
static headset_link link_;
static int blankToken = NOTIFY_TOKEN_INVALID;

static double now(void)
{
    return (double)clock_gettime_nsec_np(CLOCK_MONOTONIC) / 1e9;
}

static NSString *bannerImage(void)
{
    Class helper = iosClass(@"AAAssetHelper");
    SEL selector = sel_registerName("bluetoothProductIDToAsset:withColor:isCase:");
    Method method = helper ? class_getClassMethod(helper, selector) : NULL;
    if (!method || method_getNumberOfArguments(method) != 5)
        return nil;
    char *type = method_copyReturnType(method);
    BOOL object = type && type[0] == '@';
    free(type);
    /* Every integer width takes these in the same registers. 0xff is iOS's "no colour": its default clip. */
    id name = object ? ((id (*)(id, SEL, unsigned long, unsigned long, BOOL))objc_msgSend)(
                           helper, selector, HEADSET_MAX_PRODUCT, 0xff, NO)
                     : nil;
    return [name isKindOfClass:NSString.class] && [name length] ? name : nil;
}

static void showBanner(NSString *name)
{
    uint64_t blanked = 0;
    if (blankToken != NOTIFY_TOKEN_INVALID && notify_get_state(blankToken, &blanked) == NOTIFY_STATUS_OK && blanked)
        return; /* as for AirPods: nothing to show it on */
    Class cls = iosClass(@"BTBannerUISession");
    NSString *image = bannerImage();
    if (!cls || !image) {
        LOG(@"no banner: class=%d image=%d", cls != Nil, image != nil);
        return;
    }
    for (NSString *selector in @[
             @"setCenterContentText:", @"setCenterContentItemsText:", @"setLeadingAccessoryImageName:",
             @"setTimeoutSeconds:", @"setDispatchQueue:", @"activate", @"invalidate"
         ]) {
        if (![cls instancesRespondToSelector:NSSelectorFromString(selector)]) {
            LOG(@"no banner: %@ is missing", selector);
            return;
        }
    }
    [banner invalidate];
    banner = (id<OneiOSBanner>)[[cls alloc] init];
    [banner setCenterContentText:name ?: @""];
    [banner setCenterContentItemsText:@"Connected"]; /* the key iOS itself passes */
    [banner setLeadingAccessoryImageName:image];
    [banner setTimeoutSeconds:4];
    [banner setDispatchQueue:bannerQueue];
    [banner activate];
    LOG(@"connection banner shown");
}

static BOOL isSelectedDevice(id device)
{
    headset_settings s = settings();
    NSData *address = [(id<OneiOSDevice>)device btAddressData];
    return s.enabled && [address isKindOfClass:NSData.class]
        && headset_address_matches(&s.address, address.bytes, address.length);
}

/* On bannerQueue. */
static void restartDiscovery(void)
{
    [discovery invalidate];
    discovery = nil;
    if (!settings().enabled)
        return;
    Class cls = iosClass(@"CBDiscovery");
    Class device = iosClass(@"CBDevice");
    for (NSString *selector in @[
             @"setDispatchQueue:", @"setLabel:", @"discoveryFlags", @"setDiscoveryFlags:", @"setDeviceFoundHandler:",
             @"setDeviceLostHandler:", @"setInterruptionHandler:", @"activateWithCompletion:", @"invalidate"
         ]) {
        if (![cls instancesRespondToSelector:NSSelectorFromString(selector)]) {
            LOG(@"no connection watch: CBDiscovery %@ is missing", selector);
            return;
        }
    }
    if (!hasShape(class_getInstanceMethod(device, @selector(btAddressData)), "@@:")
        || !hasShape(class_getInstanceMethod(device, @selector(connectedServices)), "I@:")
        || !hasShape(class_getInstanceMethod(device, @selector(name)), "@@:")) {
        LOG(@"no connection watch: CBDevice differs");
        return;
    }
    headset_link_restart(&link_, now());
    id<OneiOSDiscovery> watch = (id<OneiOSDiscovery>)[[cls alloc] init];
    [watch setDispatchQueue:bannerQueue];
    [watch setLabel:@"OneiOSHeadset"];
    [watch setDiscoveryFlags:[watch discoveryFlags] | kConnectedDevices];
    [watch setDeviceFoundHandler:^(id found) {
        if (!isSelectedDevice(found))
            return;
        if (![(id<OneiOSDevice>)found connectedServices])
            headset_link_down(&link_);
        else if (headset_link_up(&link_, now()))
            showBanner([(id<OneiOSDevice>)found name]);
    }];
    [watch setDeviceLostHandler:^(id lost) {
        if (isSelectedDevice(lost))
            headset_link_down(&link_);
    }];
    [watch setInterruptionHandler:^{ headset_link_restart(&link_, now()); }];
    [watch activateWithCompletion:^(NSError *error) {
        LOG(@"connection watch started (error %ld)", (long)error.code);
    }];
    discovery = watch;
}

static void startAccessoryDaemon(void)
{
    bannerQueue = dispatch_queue_create("com.oneios.headset.banner", DISPATCH_QUEUE_SERIAL);
    notify_register_check("com.apple.springboard.hasBlankedScreen", &blankToken);
    watchSettings(bannerQueue, ^{ restartDiscovery(); });
    dispatch_async(bannerQueue, ^{ restartDiscovery(); });
}

#pragma mark Preferences

@protocol OneiOSBluetoothDevice
- (NSString *)address;
- (unsigned int)vendorId;
- (unsigned int)productId;
- (unsigned int)majorClass;
- (BOOL)isAppleAudioDevice;
- (id)device;
@end

@protocol OneiOSSpecifier
+ (id)preferenceSpecifierNamed:(NSString *)name target:(id)target set:(SEL)set get:(SEL)get detail:(Class)detail
    cell:(long long)cell edit:(Class)edit;
- (void)setProperty:(id)value forKey:(NSString *)key;
- (NSString *)identifier;
- (void)setIdentifier:(NSString *)identifier;
@end

@protocol OneiOSListController
- (void)reloadSpecifiers;
@end

enum { GROUP_CELL = 0, SWITCH_CELL = 6 };
static NSString *const kSelectID = @"oneios-headset-select";
static NSString *const kLimitID = @"oneios-headset-limit";
static id (*originalSpecifiers)(id, SEL);
static Ivar deviceIvar, specifiersIvar;

static void saveSettings(NSDictionary *plist)
{
    NSError *error = nil;
    BOOL done;
    if (plist) {
        NSData *data = [NSPropertyListSerialization dataWithPropertyList:plist format:NSPropertyListBinaryFormat_v1_0
            options:0 error:&error];
        done = [data writeToFile:kSettingsPath options:NSDataWritingAtomic | NSDataWritingFileProtectionNone
            error:&error];
        chmod(kSettingsPath.fileSystemRepresentation, 0600);
    } else {
        done = [NSFileManager.defaultManager removeItemAtPath:kSettingsPath error:&error];
    }
    loadSettings();
    uint32_t posted = notify_post(kChanged);
    LOG(@"settings saved: %d (error %ld, notify %u)", done, (long)error.code, posted);
}

/* The target of the switches on the page that is open. */
@interface OneiOSHeadsetPage : NSObject
@property(nonatomic, weak) id controller;
@property(nonatomic, copy) NSString *address;
@property(nonatomic) unsigned vendor, product;
@end

@implementation OneiOSHeadsetPage

- (BOOL)selected
{
    headset_settings s = settings();
    headset_address address;
    return s.enabled && headset_address_parse(self.address.UTF8String, &address)
        && headset_address_matches(&s.address, address.bytes, sizeof(address.bytes));
}

- (id)style:(id)specifier
{
    (void)specifier;
    return @(self.selected);
}

- (void)setStyle:(id)value specifier:(id)specifier
{
    (void)specifier;
    if ([value boolValue])
        saveSettings(@{ @"Address": self.address, @"VendorID": @(self.vendor), @"ProductID": @(self.product),
            @"LimitVolume": @YES });
    else if (self.selected)
        saveSettings(nil);
    id controller = self.controller;
    dispatch_async(dispatch_get_main_queue(), ^{ [(id<OneiOSListController>)controller reloadSpecifiers]; });
}

- (id)limit:(id)specifier
{
    (void)specifier;
    return @(settings().limit);
}

- (void)setLimit:(id)value specifier:(id)specifier
{
    (void)specifier;
    NSMutableDictionary *plist = [storedSettings() mutableCopy];
    if (!plist || !self.selected)
        return;
    plist[@"LimitVolume"] = @([value boolValue]);
    saveSettings(plist);
}

@end

/* The BluetoothManager device of a page about an audio device that is not Apple's, else nil. */
static id<OneiOSBluetoothDevice> pageDevice(id controller)
{
    id device = object_getIvar(controller, deviceIvar);
    if (![device respondsToSelector:@selector(majorClass)] && [device respondsToSelector:@selector(device)])
        device = [(id<OneiOSBluetoothDevice>)device device];
    for (NSString *selector in @[ @"address", @"vendorId", @"productId", @"majorClass", @"isAppleAudioDevice" ]) {
        if (![device respondsToSelector:NSSelectorFromString(selector)])
            return nil;
    }
    unsigned major = [(id<OneiOSBluetoothDevice>)device majorClass];
    headset_address address;
    /* Audio/Video is 4, or 0x400 where it is still in its place in the class of device. */
    if ((major != 4 && major != 0x400) || [(id<OneiOSBluetoothDevice>)device isAppleAudioDevice]
        || !headset_address_parse([(id<OneiOSBluetoothDevice>)device address].UTF8String, &address))
        return nil;
    return device;
}

static id row(Class cls, NSString *name, NSString *identifier, id target, SEL set, SEL get, long long cell)
{
    id<OneiOSSpecifier> item = [(Class<OneiOSSpecifier>)cls preferenceSpecifierNamed:name target:target set:set get:get
        detail:Nil cell:cell edit:Nil];
    [item setIdentifier:identifier];
    return item;
}

static id specifiers(id self, SEL cmd)
{
    static const char pageKey;
    static __weak NSArray *plain; /* a list already found to be about something else */
    NSArray *items = originalSpecifiers(self, cmd);
    if (![items isKindOfClass:NSArray.class] || items == plain)
        return items;
    for (id<OneiOSSpecifier> item in items) {
        if ([[item identifier] isEqual:kSelectID])
            return items;
    }
    Class cls = iosClass(@"PSSpecifier");
    id<OneiOSBluetoothDevice> device = cls ? pageDevice(self) : nil;
    if (!device) {
        plain = items;
        return items;
    }
    /* A specifier does not keep its target, so the page's controller does. */
    OneiOSHeadsetPage *page = objc_getAssociatedObject(self, &pageKey) ?: [OneiOSHeadsetPage new];
    objc_setAssociatedObject(self, &pageKey, page, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    page.controller = self;
    page.address = [device address];
    page.vendor = [device vendorId];
    page.product = [device productId];

    NSMutableArray *all = [items mutableCopy];
    id<OneiOSSpecifier> group = row(cls, nil, @"oneios-headset-group", nil, NULL, NULL, GROUP_CELL);
    NSString *footer = @"Shows this headset with the AirPods Max symbol and connection animation.";
    [all addObject:group];
    [all addObject:row(cls, @"Show as AirPods Max", kSelectID, page, @selector(setStyle:specifier:),
                       @selector(style:), SWITCH_CELL)];
    if (page.selected) {
        [all addObject:row(cls, @"Limit Volume", kLimitID, page, @selector(setLimit:specifier:), @selector(limit:),
                           SWITCH_CELL)];
        footer = [footer stringByAppendingString:@" Limit Volume keeps media quieter so that less of it can be heard "
                                                 @"around you. It cannot stop sound from leaving the ear cups."];
    }
    [group setProperty:footer forKey:@"footerText"];
    object_setIvarWithStrongDefault(self, specifiersIvar, all);
    return all;
}

/* The Bluetooth page is in a framework that Settings loads when it is first opened. */
static void installPage(void)
{
    static BOOL done;
    Class cls = done ? Nil : iosClass(@"BTSDeviceConfigController");
    if (!cls)
        return;
    done = YES;
    deviceIvar = class_getInstanceVariable(cls, "_device");
    specifiersIvar = class_getInstanceVariable(cls, "_specifiers");
    const char *type = deviceIvar ? ivar_getTypeEncoding(deviceIvar) : NULL;
    const char *listType = specifiersIvar ? ivar_getTypeEncoding(specifiersIvar) : NULL;
    if (!type || type[0] != '@' || !listType || listType[0] != '@') {
        LOG(@"Settings: the device page differs; no switch");
        return;
    }
    if (hook(cls, "specifiers", "@@:", (IMP)specifiers, (IMP *)&originalSpecifiers))
        LOG(@"Settings: switch installed");
}

static void imageAdded(const struct mach_header *header, intptr_t slide)
{
    static atomic_bool pending;
    (void)header;
    (void)slide;
    if (!atomic_exchange(&pending, true))
        dispatch_async(dispatch_get_main_queue(), ^{
            atomic_store(&pending, false);
            installPage();
        });
}

#pragma mark Start

__attribute__((constructor)) static void initialize(void)
{
    @autoreleasepool {
        const char *program = getprogname();
        BOOL board = !strcmp(program, "SpringBoard");
        BOOL daemon = !strcmp(program, "audioaccessoryd");
        BOOL prefs = !strcmp(program, "Preferences");
        if (!board && !daemon && !prefs)
            return;
        loadSettings();
        if (daemon)
            startAccessoryDaemon();
        else if (board)
            dispatch_async(dispatch_get_main_queue(), ^{ startSpringBoard(); });
        else
            _dyld_register_func_for_add_image(imageAdded);
    }
}
