/* SPDX-License-Identifier: MIT */
/*
 * liboneios-headset.dylib: shows one Bluetooth headset as AirPods Max: a Picun headset by itself when it connects, or
 * the one chosen on its page in Settings.
 * Loaded by iKernel (runtime/ikernel/src/proc.rs) into three processes, each with its own part:
 *   Preferences      the two switches on the headset's page; they write kSettingsPath
 *   SpringBoard      the model string behind the route's name and symbol, the listening modes, the volume limit
 *   audioaccessoryd  recognizes the headset; shows the connection banner in the Dynamic Island, with the AirPods Max
 *                    clip iOS has on disk; holds the GATT connection that sets noise control, keeps leak proof on and
 *                    reads the battery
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
#ifndef HEADSET_NOTIFY_PREFIX
#define HEADSET_NOTIFY_PREFIX "com.oneios.headset."
#endif
static const char kChanged[] = "com.oneios.headset.changed";
/* Notifications with a state: what the control channel offers, and the mode SpringBoard asks for. */
static const char kState[] = HEADSET_NOTIFY_PREFIX "state", kRequest[] = HEADSET_NOTIFY_PREFIX "request";
static NSString *const kCategory = @"Audio/Video";

#pragma mark Settings

typedef struct {
    bool enabled;
    headset_address address;
    const headset_protocol *protocol;
    bool limit, leakProof, automatic;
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
    next.protocol = headset_protocol_named([typed(plist, @"Protocol", NSString.class) UTF8String])
        ?: headset_protocol_find([typed(plist, @"VendorID", NSNumber.class) unsignedIntValue],
               [typed(plist, @"ProductID", NSNumber.class) unsignedIntValue]);
    NSNumber *automatic = typed(plist, @"Automatic", NSNumber.class);
    next.automatic = !automatic || automatic.boolValue;
    NSNumber *leak = typed(plist, @"LeakProof", NSNumber.class);
    next.leakProof = !leak || leak.boolValue;
    next.limit = next.enabled && (!limit || limit.boolValue);
    next.cap = headset_cap(cap ? cap.doubleValue : 0);
    os_unfair_lock_lock(&settingsLock);
    current = next;
    os_unfair_lock_unlock(&settingsLock);
    LOG(@"settings: selected=%d limit=%d cap=%.3f protocol=%d leakproof=%d automatic=%d", next.enabled, next.limit,
        next.cap, next.protocol != NULL, next.leakProof, next.automatic);
}

static void saveSettings(NSDictionary *plist)
{
    NSError *error = nil;
    NSData *data = [NSPropertyListSerialization dataWithPropertyList:plist format:NSPropertyListBinaryFormat_v1_0
        options:0 error:&error];
    BOOL done = [data writeToFile:kSettingsPath options:NSDataWritingAtomic | NSDataWritingFileProtectionNone
        error:&error];
    chmod(kSettingsPath.fileSystemRepresentation, 0600);
    if (geteuid() == 0) /* Settings and SpringBoard run as mobile */
        (void)!chown(kSettingsPath.fileSystemRepresentation, 501, 501);
    loadSettings();
    uint32_t posted = notify_post(kChanged);
    LOG(@"settings saved: %d (error %ld, notify %u)", done, (long)error.code, posted);
}

/* The headsets switched off in Settings: never chosen by themselves again. */
static NSMutableArray *excluded(NSDictionary *plist, const headset_address *without)
{
    NSMutableArray *all = [NSMutableArray array];
    for (id one in typed(plist, @"Excluded", NSArray.class)) {
        headset_address address;
        if ([one isKindOfClass:NSString.class] && headset_address_parse([one UTF8String], &address)
            && !(without && headset_address_matches(without, address.bytes, sizeof(address.bytes))))
            [all addObject:one];
    }
    return all;
}

static NSString *addressText(const headset_address *address)
{
    const uint8_t *b = address->bytes;
    return [NSString stringWithFormat:@"%02X:%02X:%02X:%02X:%02X:%02X", b[0], b[1], b[2], b[3], b[4], b[5]];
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
static id (*originalMode)(id, SEL);
static BOOL (*originalSetMode)(id, SEL, id, NSError **);
static dispatch_queue_t volumeQueue;
static atomic_bool volumePending;
static int stateToken = NOTIFY_TOKEN_INVALID;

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

/* What audioaccessoryd last heard from the chosen headset. False: another device, or no control channel. */
static BOOL controlled(id device, unsigned *mode)
{
    headset_settings s = settings();
    uint64_t state = 0;
    return isSelected(device, &s) && notify_get_state(stateToken, &state) == NOTIFY_STATUS_OK
        && headset_state_read(state, mode);
}

static id availableModes(id self, SEL cmd)
{
    unsigned mode;
    if (!controlled(self, &mode))
        return originalModes(self, cmd);
    NSMutableArray *names = [NSMutableArray array];
    for (size_t i = 0; i < sizeof(kModes) / sizeof(*kModes); i++) {
        NSString *name = modeName(kModes[i]);
        if (name)
            [names addObject:name];
    }
    return names;
}

static id currentMode(id self, SEL cmd)
{
    unsigned mode;
    return controlled(self, &mode) && mode ? modeName(mode) : originalMode(self, cmd);
}

static BOOL setMode(id self, SEL cmd, id wanted, NSError **error)
{
    headset_settings s = settings();
    if (!isSelected(self, &s))
        return originalSetMode(self, cmd, wanted, error);
    unsigned mode = 0, reported;
    for (size_t i = 0; i < sizeof(kModes) / sizeof(*kModes); i++) {
        if ([wanted isEqual:modeName(kModes[i])])
            mode = kModes[i];
    }
    static int token = NOTIFY_TOKEN_INVALID;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ notify_register_check(kRequest, &token); });
    static _Atomic uint32_t count;
    BOOL sent = mode && controlled(self, &reported)
        && notify_set_state(token, headset_request_pack(mode, atomic_fetch_add(&count, 1) + 1)) == NOTIFY_STATUS_OK
        && notify_post(kRequest) == NOTIFY_STATUS_OK;
    LOG(@"listening mode %u %@", mode, sent ? @"passed on" : @"not possible now");
    if (!sent && error)
        *error = [NSError errorWithDomain:@"com.oneios.headset" code:1
            userInfo:@{ NSLocalizedDescriptionKey: @"The headset's control channel is not open." }];
    return sent;
}

/* Control Center reads the model and the mode when it opens; this makes an open one read them again. */
static void routeChanged(void)
{
    Class cls = iosClass(@"AVOutputContext");
    if ([cls respondsToSelector:@selector(sharedSystemAudioContext)])
        [NSNotificationCenter.defaultCenter
            postNotificationName:@"AVOutputContextOutputDeviceDidChangeNotification"
                          object:[(Class<OneiOSOutputContext>)cls sharedSystemAudioContext]];
}

static void watchState(void)
{
    notify_register_dispatch(kState, &stateToken, dispatch_get_main_queue(), ^(int unused) {
        (void)unused;
        routeChanged();
    });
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
    /* The list last: without it nothing shows the mode or calls the setter. */
    watchState();
    BOOL modes = hook(device, "setCurrentBluetoothListeningMode:error:", "B@:@^", (IMP)setMode, (IMP *)&originalSetMode)
        && hook(device, "currentBluetoothListeningMode", "@@:", (IMP)currentMode, (IMP *)&originalMode)
        && hook(device, "availableBluetoothListeningModes", "@@:", (IMP)availableModes, (IMP *)&originalModes);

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
        routeChanged();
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
- (unsigned short)vendorID;
- (unsigned int)productID;
- (unsigned short)batteryInfoMain;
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

/* On bannerQueue: the headset that is connected. Until `chosen` it only has the numbers of Picun's chip maker. */
static struct {
    headset_address address;
    const headset_protocol *protocol;
    unsigned vendor, product;
    bool chosen, fresh;
} target;
static NSString *targetName;
static BOOL keepWatch;

/* The host test has shorter seconds. */
#ifndef HEADSET_SECOND
#define HEADSET_SECOND NSEC_PER_SEC
#endif
static double now(void)
{
    return (double)clock_gettime_nsec_np(CLOCK_MONOTONIC) / (double)HEADSET_SECOND;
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

/* The headset that is connected is a Picun one: from now on it is the chosen headset, in every process. */
static void choose(const char *why)
{
    if (target.chosen)
        return;
    target.chosen = true;
    NSMutableDictionary *plist = [storedSettings() mutableCopy] ?: [NSMutableDictionary dictionary];
    plist[@"Address"] = addressText(&target.address);
    plist[@"VendorID"] = @(target.vendor);
    plist[@"ProductID"] = @(target.product);
    plist[@"Protocol"] = @(target.protocol->name);
    if (!typed(plist, @"LimitVolume", NSNumber.class))
        plist[@"LimitVolume"] = @NO; /* nobody asked for a limit */
    LOG(@"a Picun headset, known by %s: shown as AirPods Max from now on", why);
    keepWatch = YES; /* the notification of this change must not close the connection that led to it */
    saveSettings(plist);
    if (target.fresh)
        showBanner(targetName);
    target.fresh = false;
}

#pragma mark audioaccessoryd: the battery

/*
 * The charge the headset reports, as a power source of the kind this daemon makes for AirPods: the Batteries widget
 * lists those. Not made when iOS has the charge already, from the hands-free profile.
 */
static BOOL iosHasBattery;
static void *powerSource;
static int powerPercent = -1;

static void *symbol(const char *name)
{
    return dlsym(RTLD_DEFAULT, name);
}

static void showBattery(int percent)
{
    int (*create)(void **) = symbol(HEADSET_CLASS_PREFIX "IOPSCreatePowerSource");
    int (*details)(void *, CFDictionaryRef) = symbol(HEADSET_CLASS_PREFIX "IOPSSetPowerSourceDetails");
    int (*release)(void *) = symbol(HEADSET_CLASS_PREFIX "IOPSReleasePowerSource");
    if (!create || !details || !release)
        return;
    if (percent < 0 || iosHasBattery || !target.chosen) {
        if (powerSource)
            release(powerSource);
        powerSource = NULL;
        powerPercent = -1;
        return;
    }
    if (percent == powerPercent)
        return;
    int error = powerSource ? 0 : create(&powerSource);
    if (!error && powerSource)
        error = details(powerSource, (__bridge CFDictionaryRef) @{
            @"Name": targetName ?: @"", @"Type": @"Accessory Source", @"Transport Type": @"Bluetooth",
            @"Accessory Identifier": @"com.oneios.headset", @"Accessory Category": @"Headphone",
            @"Vendor ID": @0x4c, @"Product ID": @(HEADSET_MAX_PRODUCT), @"Is Present": @YES, @"Is Charging": @NO,
            @"Power Source State": @"Battery Power", @"Current Capacity": @(percent), @"Max Capacity": @100
        });
    if (powerPercent < 0 || error)
        LOG(@"battery %d%% given to iOS (error %d)", percent, error);
    powerPercent = percent;
}

#pragma mark audioaccessoryd: the control channel

/* CoreBluetooth, by the selectors used here. The library also loads where that framework may be absent. */
@protocol OneiOSBluetooth
+ (id)UUIDWithString:(NSString *)text;
- (id)initWithDelegate:(id)delegate queue:(dispatch_queue_t)queue options:(NSDictionary *)options;
- (void)setDelegate:(id)delegate;
- (long long)state;
- (void)scanForPeripheralsWithServices:(NSArray *)services options:(NSDictionary *)options;
- (void)stopScan;
- (NSArray *)retrievePeripheralsWithIdentifiers:(NSArray *)identifiers;
- (void)connectPeripheral:(id)peripheral options:(NSDictionary *)options;
- (void)cancelPeripheralConnection:(id)peripheral;
- (NSUUID *)identifier;
- (NSArray *)services;
- (NSArray *)characteristics;
- (id)UUID;
- (unsigned long long)properties;
- (BOOL)isNotifying;
- (NSData *)value;
- (void)discoverServices:(NSArray *)uuids;
- (void)discoverCharacteristics:(NSArray *)uuids forService:(id)service;
- (void)setNotifyValue:(BOOL)enabled forCharacteristic:(id)characteristic;
- (void)writeValue:(NSData *)value forCharacteristic:(id)characteristic type:(long long)type;
@end

enum { POWERED_ON = 5, CAN_WRITE_WITHOUT_RESPONSE = 0x04, CAN_WRITE = 0x08 };
/* bluetoothd wants a purpose from some of iOS's own processes; this is CoreBluetooth's "External", an accessory. */
static NSString *const kUseCase = @"kCBOptionUseCase";
static const int kExternal = 0x0e;

static const double kStepSeconds = 10, kAnswerSeconds = 1;
/* One timer while the channel is open: the charge falls, and leak proof may have gone off without a report. */
#ifndef HEADSET_REFRESH
#define HEADSET_REFRESH 600
#endif

/*
 * The GATT connection to the headset's control service, held while the headset is connected for audio. Everything runs
 * on bannerQueue and follows an event. A failure is tried again later and later (headset_retry_delay), then left until
 * the headset connects again.
 */
@interface OneiOSHeadsetControl : NSObject
@property(nonatomic, strong) id<OneiOSBluetooth> central, peripheral, writer;
@property(nonatomic, strong) NSUUID *known; /* the LE peripheral found before: connects without a scan */
@property(nonatomic) unsigned epoch, retries, number, reported;
@property(nonatomic) BOOL started, usable, answered, leakAnswered;
@property(nonatomic) double since;
@property(nonatomic) int leakValue;
@property(nonatomic) headset_leak leak;
@end

static OneiOSHeadsetControl *control;

static void publish(uint64_t state)
{
    static int token = NOTIFY_TOKEN_INVALID;
    static uint64_t last = UINT64_MAX;
    if (state == last)
        return;
    if (token == NOTIFY_TOKEN_INVALID && notify_register_check(kState, &token) != NOTIFY_STATUS_OK)
        return;
    last = state;
    notify_set_state(token, state);
    notify_post(kState);
}

@implementation OneiOSHeadsetControl

/* Runs the block unless the connection has moved on by then. */
- (void)after:(double)seconds run:(dispatch_block_t)block
{
    unsigned epoch = self.epoch;
    __weak OneiOSHeadsetControl *weak = self;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(seconds * (double)HEADSET_SECOND)), bannerQueue, ^{
        if (weak && weak.epoch == epoch)
            block();
    });
}

- (void)start
{
    if (self.started)
        return;
    self.started = YES;
    const headset_protocol *protocol = target.protocol;
    Class cls = iosClass(@"CBCentralManager"), peripheral = iosClass(@"CBPeripheral");
    if (!protocol) {
        LOG(@"control: no protocol is known for this headset; left alone");
        return;
    }
    for (NSString *name in @[
             @"initWithDelegate:queue:options:", @"setDelegate:", @"state", @"scanForPeripheralsWithServices:options:",
             @"stopScan", @"retrievePeripheralsWithIdentifiers:", @"connectPeripheral:options:",
             @"cancelPeripheralConnection:"
         ]) {
        if (![cls instancesRespondToSelector:NSSelectorFromString(name)]) {
            LOG(@"control: CBCentralManager %@ is missing", name);
            return;
        }
    }
    for (NSString *name in @[
             @"setDelegate:", @"identifier", @"services", @"discoverServices:", @"discoverCharacteristics:forService:",
             @"setNotifyValue:forCharacteristic:", @"writeValue:forCharacteristic:type:"
         ]) {
        if (![peripheral instancesRespondToSelector:NSSelectorFromString(name)]) {
            LOG(@"control: CBPeripheral %@ is missing", name);
            return;
        }
    }
    self.retries = 0;
    self.usable = YES;
    self.central = [(id<OneiOSBluetooth>)[cls alloc] initWithDelegate:self queue:bannerQueue
        options:@{ @"kCBInitOptionShowPowerAlert": @NO }];
}

- (void)drop
{
    self.epoch++;
    id<OneiOSBluetooth> peripheral = self.peripheral;
    self.peripheral = self.writer = nil;
    publish(0);
    showBattery(-1);
    [self.central stopScan];
    if (peripheral) {
        [peripheral setDelegate:nil];
        [self.central cancelPeripheralConnection:peripheral];
    }
}

- (void)stop
{
    self.started = NO;
    if (!self.central)
        return;
    if ([self.central state] == POWERED_ON) {
        [self drop];
    } else {
        self.epoch++;
        self.peripheral = self.writer = nil;
        publish(0);
        showBattery(-1);
    }
    [self.central setDelegate:nil];
    self.central = nil;
}

- (void)failed:(NSString *)reason
{
    [self drop];
    if (!self.usable)
        return;
    unsigned delay = headset_retry_delay(++self.retries, target.chosen);
    if (delay)
        LOG(@"control: %@; again in %u s", reason, delay);
    else
        LOG(@"control: %@; left alone until the headset connects again", reason);
    if (delay)
        [self after:delay run:^{ [self look]; }];
}

- (void)refuse:(NSString *)reason
{
    self.usable = NO;
    LOG(@"control: %@; the headset is left alone", reason);
    [self drop];
}

- (void)look
{
    id found = self.known ? [self.central retrievePeripheralsWithIdentifiers:@[ self.known ]].firstObject : nil;
    if (found) {
        [self connect:found];
        return;
    }
    self.epoch++;
    /* The second time every packet is reported, for an address that came in a later one. */
    [self.central scanForPeripheralsWithServices:nil
        options:@{ kUseCase: @(kExternal), @"kCBScanOptionActiveScan": @YES,
            @"kCBScanOptionAllowDuplicates": @(self.retries > 0) }];
    [self after:kStepSeconds run:^{ [self failed:@"the headset was not heard on LE"]; }];
}

- (void)connect:(id<OneiOSBluetooth>)peripheral
{
    self.epoch++;
    self.peripheral = peripheral;
    [peripheral setDelegate:self];
    [self.central connectPeripheral:peripheral
        options:@{ kUseCase: @(kExternal), @"kCBConnectOptionHideFromBTSettings": @YES }];
    [self after:kStepSeconds run:^{
        self.known = nil; /* its LE address may have changed */
        [self failed:@"no LE connection in time"];
    }];
}

- (void)send:(const uint8_t *)frame length:(size_t)length
{
    if (!length || !self.writer)
        return;
    /* As Android chooses for the maker's app. */
    BOOL plain = ([self.writer properties] & CAN_WRITE_WITHOUT_RESPONSE) != 0;
    [self.peripheral writeValue:[NSData dataWithBytes:frame length:length] forCharacteristic:self.writer
        type:plain ? 1 : 0];
}

- (void)ask:(uint8_t)command
{
    uint8_t frame[HEADSET_FRAME_MAX];
    if (command != HEADSET_COMMAND_LEAK || (settings().leakProof && headset_has_leak_proof(self.number)))
        [self send:frame length:headset_frame_query(frame, command)];
}

- (void)refresh
{
    [self after:HEADSET_REFRESH run:^{
        [self ask:HEADSET_COMMAND_BATTERY];
        [self after:0.15 run:^{ [self ask:HEADSET_COMMAND_LEAK]; }];
        [self refresh];
    }];
}

/* The app too leaves a pause between two questions. */
- (void)askBothAfter:(double)seconds
{
    [self after:seconds run:^{ [self ask:HEADSET_COMMAND_NOISE]; }];
    [self after:seconds + 0.15 run:^{ [self ask:HEADSET_COMMAND_LEAK]; }];
}

- (void)setMode:(unsigned)mode
{
    uint8_t frame[HEADSET_FRAME_MAX];
    size_t length = headset_frame_noise(frame, mode);
    LOG(@"control: noise mode %u asked for: %@", mode, self.answered && length ? @"sent" : @"not sent");
    if (!self.answered || !length)
        return;
    [self send:frame length:length];
    self.reported = mode;
    publish(headset_state_pack(mode)); /* the answer to the question corrects it */
    [self askBothAfter:kAnswerSeconds];
}

- (void)leakIs:(uint8_t)value
{
    self.leakAnswered = YES;
    if (!settings().leakProof || !headset_has_leak_proof(self.number))
        return;
    double delay;
    headset_leak leak = self.leak;
    headset_leak_step step = headset_leak_report(&leak, value, now(), &delay);
    self.leak = leak;
    if (value != self.leakValue || step == HEADSET_LEAK_GIVE_UP)
        LOG(@"control: leak proof is %@ (value %u)%@", value == HEADSET_LEAK_ON ? @"on" : @"off", value,
            step == HEADSET_LEAK_SEND           ? @"; switching it on"
                : step == HEADSET_LEAK_GIVE_UP ? @"; refused twice, spatial sound or head tracking may be on"
                                               : @"");
    self.leakValue = value;
    if (step != HEADSET_LEAK_SEND)
        return;
    [self after:delay run:^{
        uint8_t frame[HEADSET_FRAME_MAX];
        [self send:frame length:headset_frame_leak_on(frame)];
    }];
    [self after:delay + kAnswerSeconds run:^{ [self ask:HEADSET_COMMAND_LEAK]; }];
}

/* The headset can be written to. The first frames only ask; nothing is set before it has answered. */
- (void)ready
{
    self.epoch++;
    self.since = now();
    self.answered = self.leakAnswered = NO;
    self.leakValue = -1;
    self.leak = (headset_leak) { 0 };
    self.reported = 0;
    LOG(@"control: channel open");
    choose("its control service");
    if (!headset_has_leak_proof(self.number))
        LOG(@"control: model %04x has no leak-proof command", self.number);
    [self askBothAfter:0];
    [self after:0.3 run:^{ [self ask:HEADSET_COMMAND_BATTERY]; }];
    [self refresh];
    [self after:3 run:^{
        if (!self.answered)
            [self ask:HEADSET_COMMAND_NOISE];
        if (!self.leakAnswered)
            [self ask:HEADSET_COMMAND_LEAK];
    }];
    [self after:6 run:^{
        if (!self.answered)
            LOG(@"control: no answer about noise control; it is not offered");
        if (!self.leakAnswered && settings().leakProof && headset_has_leak_proof(self.number))
            LOG(@"control: no answer about leak proof; it is not switched");
    }];
}

#pragma mark CBCentralManagerDelegate

- (void)centralManagerDidUpdateState:(id<OneiOSBluetooth>)central
{
    if (central != self.central)
        return;
    if ([central state] == POWERED_ON) {
        self.retries = 0; /* Bluetooth was off: what failed before says nothing about now */
        if (self.usable)
            [self look];
        return;
    }
    self.epoch++; /* bluetoothd has already dropped the connection */
    self.peripheral = self.writer = nil;
    publish(0);
    showBattery(-1);
}

- (void)centralManager:(id)central didDiscoverPeripheral:(id<OneiOSBluetooth>)peripheral
     advertisementData:(NSDictionary *)advertisement RSSI:(NSNumber *)strength
{
    (void)strength;
    NSData *data = typed(advertisement, @"kCBAdvDataManufacturerData", NSData.class);
    if (central != self.central || self.peripheral || !data)
        return;
    unsigned number;
    headset_advert advert = headset_advert_read(&target.address, data.bytes, data.length, &number);
    if (advert == HEADSET_ADVERT_OTHER)
        return;
    if (advert == HEADSET_ADVERT_UNSUPPORTED) {
        choose("its LE advertisement"); /* for the other layout its service decides: see ready */
        [self refuse:@"this Picun model has other commands and no leak-proof one"];
        return;
    }
    [self.central stopScan];
    LOG(@"control: headset heard on LE, Picun model %04x", number);
    self.number = number;
    self.known = [peripheral identifier];
    [self connect:peripheral];
}

- (void)centralManager:(id)central didConnectPeripheral:(id)peripheral
{
    if (central != self.central || peripheral != self.peripheral)
        return;
    self.epoch++;
    [self.peripheral discoverServices:@[ [self uuid:target.protocol->service] ]];
    [self after:kStepSeconds run:^{ [self failed:@"the control service did not answer"]; }];
}

- (void)centralManager:(id)central didFailToConnectPeripheral:(id)peripheral error:(NSError *)error
{
    if (central != self.central || peripheral != self.peripheral)
        return;
    self.known = nil;
    [self failed:[NSString stringWithFormat:@"LE connection failed (error %ld)", (long)error.code]];
}

- (void)centralManager:(id)central didDisconnectPeripheral:(id)peripheral error:(NSError *)error
{
    if (central != self.central || peripheral != self.peripheral)
        return;
    if (self.writer && now() - self.since > 60)
        self.retries = 0;
    [self failed:[NSString stringWithFormat:@"LE connection lost (error %ld)", (long)error.code]];
}

#pragma mark CBPeripheralDelegate

- (id)uuid:(const char *)text
{
    return [(Class<OneiOSBluetooth>)iosClass(@"CBUUID") UUIDWithString:@(text)];
}

- (id)in:(NSArray *)attributes with:(const char *)text
{
    id uuid = [self uuid:text];
    for (id<OneiOSBluetooth> one in attributes) {
        if ([[one UUID] isEqual:uuid])
            return one;
    }
    return nil;
}

- (void)peripheral:(id)peripheral didDiscoverServices:(NSError *)error
{
    if (peripheral != self.peripheral)
        return;
    const headset_protocol *protocol = target.protocol;
    id service = [self in:[self.peripheral services] with:protocol->service];
    if (service)
        [self.peripheral discoverCharacteristics:@[ [self uuid:protocol->notify], [self uuid:protocol->write] ]
            forService:service];
    else if (error)
        [self failed:[NSString stringWithFormat:@"service search failed (error %ld)", (long)error.code]];
    else
        [self refuse:@"the headset has no Picun control service"];
}

- (void)peripheral:(id)peripheral didDiscoverCharacteristicsForService:(id<OneiOSBluetooth>)service
                 error:(NSError *)error
{
    if (peripheral != self.peripheral)
        return;
    const headset_protocol *protocol = target.protocol;
    id notify = [self in:[service characteristics] with:protocol->notify];
    id<OneiOSBluetooth> writer = [self in:[service characteristics] with:protocol->write];
    if (error) {
        [self failed:[NSString stringWithFormat:@"characteristic search failed (error %ld)", (long)error.code]];
    } else if (!notify || !([writer properties] & (CAN_WRITE | CAN_WRITE_WITHOUT_RESPONSE))) {
        [self refuse:@"the control service differs"];
    } else {
        self.writer = writer;
        [self.peripheral setNotifyValue:YES forCharacteristic:notify];
    }
}

- (void)peripheral:(id)peripheral didUpdateNotificationStateForCharacteristic:(id<OneiOSBluetooth>)characteristic
                 error:(NSError *)error
{
    if (peripheral != self.peripheral)
        return;
    if (error || ![characteristic isNotifying])
        [self failed:[NSString stringWithFormat:@"no notifications (error %ld)", (long)error.code]];
    else
        [self ready];
}

- (void)peripheral:(id)peripheral didUpdateValueForCharacteristic:(id<OneiOSBluetooth>)characteristic
                 error:(NSError *)error
{
    NSData *data = [characteristic value];
    uint8_t command, value;
    if (peripheral != self.peripheral || error || !headset_frame_read(data.bytes, data.length, &command, &value))
        return;
    if (command == HEADSET_COMMAND_LEAK && value <= 2) {
        [self leakIs:value];
    } else if (command == HEADSET_COMMAND_BATTERY) {
        int percent = headset_battery_read(data.bytes, data.length);
        if (percent >= 0)
            showBattery(percent);
    } else if (command == HEADSET_COMMAND_NOISE && headset_noise_mode(value)) {
        unsigned mode = headset_noise_mode(value);
        if (!self.answered)
            LOG(@"control: noise control is offered; the headset is in mode %u", mode);
        else if (mode != self.reported) /* changed by its button: see that leak proof has survived it */
            [self after:kAnswerSeconds run:^{ [self ask:HEADSET_COMMAND_LEAK]; }];
        self.answered = YES;
        self.reported = mode;
        publish(headset_state_pack(mode));
    }
}

- (void)peripheral:(id)peripheral didWriteValueForCharacteristic:(id)characteristic error:(NSError *)error
{
    (void)peripheral;
    (void)characteristic;
    if (error)
        LOG(@"control: a command was not accepted (error %ld)", (long)error.code);
}

@end

/* On bannerQueue. The headset's audio connection came up or went away. */
static void headsetIsUp(BOOL up)
{
    if (up) {
        control = control ?: [OneiOSHeadsetControl new];
        [control start];
    } else {
        [control stop];
    }
}

static void watchRequests(void)
{
    static int token = NOTIFY_TOKEN_INVALID;
    notify_register_dispatch(kRequest, &token, bannerQueue, ^(int from) {
        uint64_t request = 0;
        if (notify_get_state(from, &request) == NOTIFY_STATUS_OK)
            [control setMode:headset_request_read(request)];
    });
}

#pragma mark audioaccessoryd: the connection

static BOOL isSelectedDevice(id device)
{
    headset_settings s = settings();
    NSData *address = [(id<OneiOSDevice>)device btAddressData];
    return s.enabled && [address isKindOfClass:NSData.class]
        && headset_address_matches(&s.address, address.bytes, address.length);
}

static BOOL isTarget(id device)
{
    NSData *address = [(id<OneiOSDevice>)device btAddressData];
    return [address isKindOfClass:NSData.class]
        && headset_address_matches(&target.address, address.bytes, address.length);
}

/*
 * On bannerQueue. Whether this connected device is the chosen headset, or may be a Picun one while none is chosen: by
 * its name, or by its chip maker's numbers, which then only lead to a look for Picun's advertisement. Apple's and
 * every other maker's headsets never get past this point.
 */
static BOOL takeTarget(id<OneiOSDevice> device)
{
    headset_settings s = settings();
    NSData *address = [device btAddressData];
    if (![address isKindOfClass:NSData.class] || address.length != sizeof(target.address.bytes))
        return NO;
    BOOL same = isTarget(device), chosen = isSelectedDevice(device);
    if (!chosen && !(same && !s.enabled) && (s.enabled || !s.automatic || control.started))
        return NO;
    NSString *name = [[device name] isKindOfClass:NSString.class] ? [device name] : nil;
    BOOL named = headset_name_is_picun(name.UTF8String);
    const headset_protocol *protocol = (chosen ? s.protocol : NULL)
        ?: headset_protocol_find([device vendorID], [device productID])
        ?: (named && [device vendorID] != 0x4c ? headset_protocol_named("picun") : NULL);
    if (!chosen) {
        if (!protocol)
            return NO;
        for (NSString *one in excluded(storedSettings(), NULL)) {
            headset_address no;
            if (headset_address_parse(one.UTF8String, &no)
                && headset_address_matches(&no, address.bytes, address.length))
                return NO;
        }
    }
    if (!same) { /* what is known of the one before, its LE peripheral too, is not about this one */
        [control stop];
        control = nil;
    }
    memcpy(target.address.bytes, address.bytes, sizeof(target.address.bytes));
    target.protocol = protocol;
    target.vendor = [device vendorID];
    target.product = [device productID];
    target.chosen = chosen;
    if (!same)
        target.fresh = false;
    targetName = [name copy];
    if (named)
        choose("its name");
    return YES;
}

/* On bannerQueue. */
static void restartDiscovery(void)
{
    BOOL keep = keepWatch && discovery && settings().enabled
        && headset_address_matches(&target.address, settings().address.bytes, sizeof(target.address.bytes));
    keepWatch = NO;
    if (keep)
        return;
    [discovery invalidate];
    discovery = nil;
    [control stop];
    control = nil;
    memset(&target, 0, sizeof(target));
    if (!settings().enabled && !settings().automatic)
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
        || !hasShape(class_getInstanceMethod(device, @selector(vendorID)), "S@:")
        || !hasShape(class_getInstanceMethod(device, @selector(productID)), "I@:")
        || !hasShape(class_getInstanceMethod(device, @selector(batteryInfoMain)), "S@:")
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
        BOOL up = [(id<OneiOSDevice>)found connectedServices] != 0;
        if (!(up ? takeTarget(found) : isTarget(found)))
            return;
        iosHasBattery = [(id<OneiOSDevice>)found batteryInfoMain] != 0;
        if (iosHasBattery)
            showBattery(-1);
        headsetIsUp(up);
        if (!up)
            headset_link_down(&link_);
        else if (headset_link_up(&link_, now())) {
            if (target.chosen)
                showBanner(targetName);
            else
                target.fresh = true; /* shown when it turns out to be a Picun headset */
        }
    }];
    [watch setDeviceLostHandler:^(id lost) {
        if (!isTarget(lost))
            return;
        headsetIsUp(NO);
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
    watchRequests();
    watchSettings(bannerQueue, ^{ restartDiscovery(); });
    dispatch_async(bannerQueue, ^{
        publish(0); /* a state left by an earlier run of the daemon */
        restartDiscovery();
    });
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
    BOOL on = [value boolValue];
    headset_address address;
    if ((on || self.selected) && headset_address_parse(self.address.UTF8String, &address)) {
        NSMutableDictionary *plist = [storedSettings() mutableCopy] ?: [NSMutableDictionary dictionary];
        NSMutableArray *never = excluded(plist, &address);
        [plist removeObjectsForKeys:@[ @"Address", @"VendorID", @"ProductID", @"Protocol", @"LimitVolume" ]];
        if (on) {
            [plist addEntriesFromDictionary:@{ @"Address": self.address, @"VendorID": @(self.vendor),
                @"ProductID": @(self.product), @"LimitVolume": @YES }];
        } else {
            [never addObject:addressText(&address)]; /* or it would be back at its next connection */
        }
        plist[@"Excluded"] = never;
        saveSettings(plist);
    }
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
