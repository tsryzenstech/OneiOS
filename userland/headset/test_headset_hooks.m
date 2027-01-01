/* SPDX-License-Identifier: MIT */
/* Runs headset.m on a Mac against stand-ins with the names and method types of the iOS 27.3 classes. */
#define HEADSET_SETTINGS_PATH "/tmp/oneios-headset-test.plist"
#define HEADSET_CLASS_PREFIX "Fake"
#define HEADSET_NOTIFY_PREFIX "com.oneios.headset-test."
#define HEADSET_SECOND (NSEC_PER_SEC / 50)
#define HEADSET_REFRESH 150
#include "headset.m"
#undef NDEBUG
#include <assert.h>

static NSString *const kMine = @"02:00:5E:10:AB:CD";
static NSString *const kOther = @"02:00:5E:10:AB:CE";

/* Exported by AVRouting on the phone. */
NSString *const AVOutputDeviceBluetoothListeningModeNormal = @"normal";
NSString *const AVOutputDeviceBluetoothListeningModeActiveNoiseCancellation = @"anc";
NSString *const AVOutputDeviceBluetoothListeningModeAudioTransparency = @"transparency";

@interface FakeAVOutputDevice : NSObject
@property(nonatomic, copy) NSString *model, *deviceID;
@property(nonatomic, strong) id identifyingMACAddress;
@end
@implementation FakeAVOutputDevice
- (id)modelID { return self.model; }
- (id)availableBluetoothListeningModes { return @[ @"stock" ]; }
- (id)currentBluetoothListeningMode { return @"stock"; }
- (BOOL)setCurrentBluetoothListeningMode:(id)mode error:(NSError **)error { (void)mode; (void)error; return YES; }
@end

static FakeAVOutputDevice *route;
@interface FakeAVOutputContext : NSObject
@end
@implementation FakeAVOutputContext
+ (id)sharedSystemAudioContext { static id one; return one = one ?: [self new]; }
- (id)outputDevice { return route; }
@end

static float volumeNow;
static int volumeSets;
@interface FakeAVSystemController : NSObject
@end
@implementation FakeAVSystemController
+ (id)sharedAVSystemController { static id one; return one = one ?: [self new]; }
- (BOOL)getVolume:(float *)volume forCategory:(NSString *)category
{
    assert([category isEqual:@"Audio/Video"]);
    *volume = volumeNow;
    return YES;
}
- (BOOL)setVolumeTo:(float)volume forCategory:(NSString *)category
{
    (void)category;
    volumeNow = volume;
    volumeSets++;
    [NSNotificationCenter.defaultCenter postNotificationName:@"AVSystemController_SystemVolumeDidChangeNotification"
                                                      object:self];
    return YES;
}
@end

@interface FakeCBDevice : NSObject
@property(nonatomic, copy) NSData *btAddressData;
@property(nonatomic, copy) NSString *name;
@property(nonatomic) unsigned int connectedServices, productID;
@property(nonatomic) unsigned short vendorID, batteryInfoMain;
@end
@implementation FakeCBDevice
@end

/* powerd's side of IOPowerSources. */
static NSDictionary *battery;
static int batterySources;
__attribute__((visibility("default"))) int FakeIOPSCreatePowerSource(void **out)
{
    *out = &batterySources;
    batterySources++;
    return 0;
}
__attribute__((visibility("default"))) int FakeIOPSSetPowerSourceDetails(void *source, CFDictionaryRef details)
{
    assert(source == &batterySources);
    battery = [(__bridge NSDictionary *)details copy];
    return 0;
}
__attribute__((visibility("default"))) int FakeIOPSReleasePowerSource(void *source)
{
    assert(source == &batterySources);
    batterySources--;
    battery = nil;
    return 0;
}

static id watching;
@interface FakeCBDiscovery : NSObject
@property(nonatomic, strong) dispatch_queue_t dispatchQueue;
@property(nonatomic, copy) NSString *label;
@property(nonatomic) unsigned long long discoveryFlags;
@property(nonatomic, copy) void (^deviceFoundHandler)(id), (^deviceLostHandler)(id);
@property(nonatomic, copy) void (^interruptionHandler)(void);
@end
@implementation FakeCBDiscovery
- (void)activateWithCompletion:(void (^)(NSError *))completion { watching = self; completion(nil); }
- (void)invalidate { watching = nil; }
@end

@interface FakeAAAssetHelper : NSObject
@end
@implementation FakeAAAssetHelper
+ (id)bluetoothProductIDToAsset:(unsigned)product withColor:(unsigned)color isCase:(BOOL)isCase
{
    return [NSString stringWithFormat:@"%u-%u-%d", product, color, isCase];
}
@end

static int banners;
@interface FakeBTBannerUISession : NSObject
@property(nonatomic, copy) NSString *centerContentText, *centerContentItemsText, *leadingAccessoryImageName;
@property(nonatomic) double timeoutSeconds;
@property(nonatomic, strong) dispatch_queue_t dispatchQueue;
@end
@implementation FakeBTBannerUISession
- (void)activate
{
    assert([self.leadingAccessoryImageName isEqual:@"8202-255-0"]);
    assert([self.centerContentText isEqual:@"Headset"] || [self.centerContentText isEqual:@"PICUN F8"]);
    banners++;
}
- (void)invalidate {}
@end

@interface FakePSSpecifier : NSObject
@property(nonatomic, copy) NSString *identifier;
@property(nonatomic, weak) id target;
@property(nonatomic) SEL set, get;
@end
@implementation FakePSSpecifier
+ (id)preferenceSpecifierNamed:(NSString *)name target:(id)target set:(SEL)set get:(SEL)get detail:(Class)detail
    cell:(long long)cell edit:(Class)edit
{
    (void)name; (void)detail; (void)cell; (void)edit;
    FakePSSpecifier *item = [self new];
    item.target = target;
    item.set = set;
    item.get = get;
    return item;
}
- (void)setProperty:(id)value forKey:(NSString *)key { assert(value && key); }
@end

@interface FakeBluetoothDevice : NSObject
@property(nonatomic, copy) NSString *address;
@property(nonatomic) unsigned int majorClass;
@property(nonatomic) BOOL isAppleAudioDevice;
@end
@implementation FakeBluetoothDevice
- (unsigned int)vendorId { return 0x05d6; }
- (unsigned int)productId { return 0x000a; }
@end

@interface FakeBTSDeviceConfigController : NSObject {
@public
    id _device;
    NSArray *_specifiers;
}
@end
@implementation FakeBTSDeviceConfigController
- (id)specifiers { return _specifiers = _specifiers ?: @[ [FakePSSpecifier new] ]; }
- (void)reloadSpecifiers { _specifiers = nil; }
@end

/* A headset with Picun's control service: it answers the three questions and obeys the two commands. */
typedef struct {
    int noise, leak, charge; /* noise and leak -1, charge 0: does not answer */
    bool stubborn, silent, foreign, unsupported;
} model_t;
static model_t headset;
static int scans, connects, cancels, leakSets, otherFrames;
static NSMutableArray<NSData *> *frames;
static dispatch_semaphore_t wrote;

@interface FakeCBUUID : NSObject
@end
@implementation FakeCBUUID
+ (id)UUIDWithString:(NSString *)text { return text; }
@end

@interface FakeAttribute : NSObject
@property(nonatomic, copy) NSString *UUID;
@property(nonatomic, copy) NSArray *characteristics;
@property(nonatomic) unsigned long long properties;
@property(nonatomic) BOOL isNotifying;
@property(nonatomic, copy) NSData *value;
@end
@implementation FakeAttribute
@end

static FakeAttribute *attribute(NSString *uuid, unsigned long long properties)
{
    FakeAttribute *one = [FakeAttribute new];
    one.UUID = uuid;
    one.properties = properties;
    return one;
}

@interface FakeCBPeripheral : NSObject
@property(nonatomic, weak) id delegate;
@property(nonatomic, copy) NSArray *services;
@property(nonatomic, strong) NSUUID *identifier;
@property(nonatomic, strong) FakeAttribute *notify;
@end
@implementation FakeCBPeripheral
- (void)discoverServices:(NSArray *)uuids
{
    assert([uuids isEqual:@[ @"0000ECD0-22ED-CCDB-79C7-71482B33C801" ]]);
    self.services = headset.foreign ? @[] : @[ attribute(uuids[0], 0) ];
    dispatch_async(bannerQueue, ^{ [self.delegate peripheral:(id)self didDiscoverServices:nil]; });
}
- (void)discoverCharacteristics:(NSArray *)uuids forService:(FakeAttribute *)service
{
    assert(uuids.count == 2);
    self.notify = attribute(uuids[0], 0x10);
    service.characteristics = @[ self.notify, attribute(uuids[1], 0x0c) ];
    dispatch_async(bannerQueue, ^{
        [self.delegate peripheral:(id)self didDiscoverCharacteristicsForService:(id)service error:nil];
    });
}
- (void)setNotifyValue:(BOOL)on forCharacteristic:(FakeAttribute *)characteristic
{
    assert(on && characteristic == self.notify);
    characteristic.isNotifying = YES;
    dispatch_async(bannerQueue, ^{
        [self.delegate peripheral:(id)self didUpdateNotificationStateForCharacteristic:(id)characteristic error:nil];
    });
}
- (void)say:(uint8_t)command value:(int)value
{
    uint8_t reply[5] = { 0xfc, 0xfa, 1, command, (uint8_t)value };
    self.notify.value = [NSData dataWithBytes:reply length:sizeof(reply)];
    [self.delegate peripheral:(id)self didUpdateValueForCharacteristic:(id)self.notify error:nil];
}
- (void)writeValue:(NSData *)value forCharacteristic:(FakeAttribute *)characteristic type:(long long)type
{
    const uint8_t *b = value.bytes;
    assert([characteristic.UUID hasPrefix:@"0000ECD2"] && type == 1);
    assert(value.length == 5u + b[2] && b[0] == 0xfc && b[1] == 0xfa);
    [frames addObject:value];
    if (b[3] == 0x76 && b[2]) {
        headset.noise = b[4];
        dispatch_semaphore_signal(wrote);
    } else if (b[3] == 0x90 && b[2]) {
        leakSets++;
        if (!headset.stubborn)
            headset.leak = b[4];
    } else if (b[3] == 0x76 && headset.noise >= 0) {
        dispatch_async(bannerQueue, ^{ [self say:0x76 value:headset.noise]; });
    } else if (b[3] == 0x90 && headset.leak >= 0) {
        dispatch_async(bannerQueue, ^{ [self say:0x90 value:headset.leak]; });
    } else if (b[3] == 0x74 && !b[2]) {
        int charge = headset.charge;
        uint8_t reply[9] = { 0xfc, 0xfa, 4, 0x74, 1, (uint8_t)charge, 0, 0 };
        NSData *data = [NSData dataWithBytes:reply length:sizeof(reply)];
        if (charge)
            dispatch_async(bannerQueue, ^{
                self.notify.value = data;
                [self.delegate peripheral:(id)self didUpdateValueForCharacteristic:(id)self.notify error:nil];
            });
    } else if (b[3] != 0x76 && b[3] != 0x90) {
        otherFrames++;
    }
}
@end

static FakeCBPeripheral *earbuds;
@interface FakeCBCentralManager : NSObject
@property(nonatomic, weak) id delegate;
@property(nonatomic) long long state;
@end
@implementation FakeCBCentralManager
- (id)initWithDelegate:(id)delegate queue:(dispatch_queue_t)queue options:(NSDictionary *)options
{
    assert(queue == bannerQueue && [options[@"kCBInitOptionShowPowerAlert"] isEqual:@NO]);
    self = [super init];
    self.delegate = delegate;
    self.state = 5;
    dispatch_async(queue, ^{ [self.delegate centralManagerDidUpdateState:(id)self]; });
    return self;
}
- (void)scanForPeripheralsWithServices:(NSArray *)services options:(NSDictionary *)options
{
    assert(!services && [options[@"kCBOptionUseCase"] isEqual:@14]);
    scans++;
    if (headset.silent)
        return;
    uint8_t mine[24] = { 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 2, 0, 0x61, 0, 0, 0, 0, 0, 0, 0, 0,
        0xcd, 0xab, 0x10, 0x5e, 0, 2 };
    uint8_t cxw[12] = { 'C', 'X', 'W', 1, 1, 5, 2, 0, 0x5e, 0x10, 0xab, 0xcd };
    NSData *advert = headset.unsupported ? [NSData dataWithBytes:cxw length:12] : [NSData dataWithBytes:mine length:24];
    mine[18] ^= 1;
    NSData *neighbour = [NSData dataWithBytes:mine length:24];
    dispatch_async(bannerQueue, ^{
        [self.delegate centralManager:(id)self didDiscoverPeripheral:(id)[FakeCBPeripheral new]
            advertisementData:@{} RSSI:@-50];
        [self.delegate centralManager:(id)self didDiscoverPeripheral:(id)[FakeCBPeripheral new]
            advertisementData:@{ @"kCBAdvDataManufacturerData": neighbour } RSSI:@-50];
        [self.delegate centralManager:(id)self didDiscoverPeripheral:(id)earbuds
            advertisementData:@{ @"kCBAdvDataManufacturerData": advert } RSSI:@-50];
    });
}
- (void)stopScan {}
- (NSArray *)retrievePeripheralsWithIdentifiers:(NSArray *)identifiers
{
    return [identifiers isEqual:@[ earbuds.identifier ]] ? @[ earbuds ] : @[];
}
- (void)connectPeripheral:(FakeCBPeripheral *)peripheral options:(NSDictionary *)options
{
    assert(peripheral == earbuds && [options[@"kCBOptionUseCase"] isEqual:@14]);
    connects++;
    dispatch_async(bannerQueue, ^{ [self.delegate centralManager:(id)self didConnectPeripheral:(id)peripheral]; });
}
- (void)cancelPeripheralConnection:(id)peripheral
{
    assert(peripheral == earbuds);
    cancels++;
}
@end

/* Lets the queue run for some of the short seconds. */
static void settle(double seconds)
{
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(seconds * (double)HEADSET_SECOND)), bannerQueue,
        ^{ dispatch_semaphore_signal(done); });
    dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
}

static BOOL wasSent(size_t index, uint8_t command, uint8_t count)
{
    const uint8_t *b = index < frames.count ? frames[index].bytes : NULL;
    return b && b[2] == count && b[3] == command;
}

static NSData *bytesOf(NSString *text)
{
    headset_address address;
    assert(headset_address_parse(text.UTF8String, &address));
    return [NSData dataWithBytes:address.bytes length:6];
}

static FakeAVOutputDevice *output(NSString *address, NSString *model)
{
    FakeAVOutputDevice *device = [FakeAVOutputDevice new];
    device.identifyingMACAddress = bytesOf(address);
    device.model = model;
    return device;
}

static void foundDevice(NSString *address, unsigned services, NSString *name, unsigned short vendor, unsigned product,
    unsigned short charge)
{
    FakeCBDevice *device = [FakeCBDevice new];
    device.btAddressData = bytesOf(address);
    device.name = name;
    device.connectedServices = services;
    device.vendorID = vendor;
    device.productID = product;
    device.batteryInfoMain = charge;
    dispatch_sync(bannerQueue, ^{ ((FakeCBDiscovery *)watching).deviceFoundHandler(device); });
}

static void found(NSString *address, unsigned services)
{
    foundDevice(address, services, @"Headset", 0x05d6, 0x000a, 0);
}

/* A phone on which nothing was ever chosen, with a headset that is off. */
static void forget(NSDictionary *plist)
{
    dispatch_sync(bannerQueue, ^{
        saveSettings(plist);
        restartDiscovery();
    });
    link_.quiet_until = 0;
    banners = scans = connects = leakSets = 0;
    [frames removeAllObjects];
}

static FakePSSpecifier *find(NSArray *items, NSString *identifier)
{
    for (FakePSSpecifier *item in items) {
        if ([item.identifier isEqual:identifier])
            return item;
    }
    return nil;
}

int main(void)
{
    @autoreleasepool {
        [NSFileManager.defaultManager removeItemAtPath:kSettingsPath error:NULL];
        loadSettings();
        assert(!settings().enabled);

        /* Settings: the switch selects this page's headset; other pages keep iOS's rows. */
        installPage();
        FakeBTSDeviceConfigController *pageController = [FakeBTSDeviceConfigController new];
        FakeBluetoothDevice *phone = [FakeBluetoothDevice new];
        phone.address = kMine;
        phone.majorClass = 2;
        pageController->_device = phone;
        assert([pageController specifiers] && ((NSArray *)[pageController specifiers]).count == 1);
        [pageController reloadSpecifiers];
        phone.majorClass = 4;
        phone.isAppleAudioDevice = YES;
        assert(((NSArray *)[pageController specifiers]).count == 1);
        [pageController reloadSpecifiers];
        phone.isAppleAudioDevice = NO;
        NSArray *rows = [pageController specifiers];
        assert(rows.count == 3 && pageController->_specifiers == rows);
        assert(((NSArray *)[pageController specifiers]).count == 3); /* asked again: not added twice */
        OneiOSHeadsetPage *page = find(rows, kSelectID).target;
        assert(page && ![[page style:nil] boolValue]);
        [page setStyle:@YES specifier:nil];
        assert(settings().enabled && settings().limit && settings().cap == HEADSET_DEFAULT_CAP);
        struct stat st;
        assert(!stat(HEADSET_SETTINGS_PATH, &st) && (st.st_mode & 0777) == 0600);
        [pageController reloadSpecifiers];
        rows = [pageController specifiers];
        assert(rows.count == 4 && find(rows, kLimitID));
        FakeBTSDeviceConfigController *second = [FakeBTSDeviceConfigController new];
        FakeBluetoothDevice *other = [FakeBluetoothDevice new];
        other.address = kOther;
        other.majorClass = 0x400;
        second->_device = other;
        rows = [second specifiers];
        assert(rows.count == 3);
        [(OneiOSHeadsetPage *)find(rows, kSelectID).target setStyle:@NO specifier:nil];
        assert(settings().enabled); /* switching off a headset that is not the chosen one changes nothing */

        /* SpringBoard */
        FakeAVOutputDevice *mine = output(kMine, @"Device1494,10"), *stranger = output(kOther, @"Device1494,10");
        FakeAVOutputDevice *real = output(kMine, @"Device1,8206");
        startSpringBoard();
        assert([[mine modelID] isEqual:@"Device1,8202"]);
        assert([[stranger modelID] isEqual:@"Device1494,10"]);
        assert([[real modelID] isEqual:@"Device1,8206"]);
        FakeAVOutputDevice *named = [FakeAVOutputDevice new];
        named.deviceID = @"02:00:5E:10:AB:CD-tacl";
        assert([[named modelID] isEqual:@"Device1,8202"]);
        named.deviceID = @"Speaker";
        assert(![named modelID]);
        assert([[mine availableBluetoothListeningModes] isEqual:@[ @"stock" ]]); /* no control channel yet */
        assert([[mine currentBluetoothListeningMode] isEqual:@"stock"]);
        NSError *error = nil;
        assert(![mine setCurrentBluetoothListeningMode:@"anc" error:&error] && error);
        assert([stranger setCurrentBluetoothListeningMode:@"x" error:NULL]);

        route = stranger;
        volumeNow = 1;
        enforceVolume();
        assert(volumeSets == 0);
        route = mine;
        enforceVolume();
        dispatch_sync(volumeQueue, ^{});
        assert(volumeSets == 1 && volumeNow == HEADSET_DEFAULT_CAP); /* its own notification does not set again */
        [page setLimit:@NO specifier:nil];
        volumeNow = 1;
        enforceVolume();
        assert(volumeSets == 1 && settings().enabled);

        /* audioaccessoryd */
        bannerQueue = dispatch_queue_create("test", DISPATCH_QUEUE_SERIAL);
        frames = [NSMutableArray array];
        wrote = dispatch_semaphore_create(0);
        earbuds = [FakeCBPeripheral new];
        earbuds.identifier = [NSUUID UUID];
        headset.silent = true;
        watchRequests();
        dispatch_sync(bannerQueue, ^{ restartDiscovery(); });
        assert(watching && ((FakeCBDiscovery *)watching).discoveryFlags == kConnectedDevices);
        found(kMine, 1); /* connected before the watch began */
        assert(banners == 0);
        link_.quiet_until = 0;
        found(kMine, 0);
        found(kOther, 1);
        assert(banners == 0);
        found(kMine, 1);
        found(kMine, 3);
        assert(banners == 1);
        FakeCBDevice *lost = [FakeCBDevice new];
        lost.btAddressData = bytesOf(kMine);
        dispatch_sync(bannerQueue, ^{ ((FakeCBDiscovery *)watching).deviceLostHandler(lost); });
        found(kMine, 1);
        assert(banners == 2);

        /* The control channel. Not heard: scans further and further apart, then nothing until the next connection. */
        found(kMine, 0);
        settle(1);
        scans = 0;
        found(kMine, 1);
        settle(50);
        assert(scans == 3 && !connects && !frames.count);
        settle(600);
        assert(scans == 6);

        /* Heard: only questions first, then leak proof goes on by itself, and the modes appear. */
        found(kMine, 0);
        headset = (model_t) { .noise = 0, .leak = 0, .charge = 80 };
        found(kMine, 1);
        settle(8);
        assert(connects == 1 && leakSets == 1 && headset.leak == 1 && headset.noise == 0);
        assert(wasSent(0, 0x76, 0) && wasSent(1, 0x90, 0) && frames.count == 5);
        assert([battery[@"Current Capacity"] isEqual:@80] && [battery[@"Name"] isEqual:@"Headset"]);
        /* iOS learns the charge itself: one entry, not two. */
        foundDevice(kMine, 1, @"Headset", 0x05d6, 0x000a, 0x50);
        assert(!batterySources && !battery);
        foundDevice(kMine, 1, @"Headset", 0x05d6, 0x000a, 0);
        assert([[mine availableBluetoothListeningModes] isEqual:(@[ @"normal", @"transparency", @"anc" ])]);
        assert([[mine currentBluetoothListeningMode] isEqual:@"normal"]);
        assert([[stranger currentBluetoothListeningMode] isEqual:@"stock"]);

        /* A choice in Control Center reaches the headset; so does one the other way round. */
        assert([mine setCurrentBluetoothListeningMode:@"anc" error:NULL]);
        assert(!dispatch_semaphore_wait(wrote, dispatch_time(DISPATCH_TIME_NOW, 5 * (int64_t)NSEC_PER_SEC)));
        settle(3);
        assert(headset.noise == 1 && [[mine currentBluetoothListeningMode] isEqual:@"anc"]);
        assert(![mine setCurrentBluetoothListeningMode:@"x" error:NULL]);
        /* Its own button, on a headset that drops leak proof with it and does not say so. */
        headset.leak = 0;
        dispatch_sync(bannerQueue, ^{ [earbuds say:0x76 value:headset.noise = 2]; });
        assert([[mine currentBluetoothListeningMode] isEqual:@"transparency"]);
        settle(12);
        assert(headset.leak == 1);
        leakSets = 1;
        /* Values that mean nothing change nothing. */
        dispatch_sync(bannerQueue, ^{
            [earbuds say:0x76 value:9];
            [earbuds say:0x90 value:77];
            [earbuds say:0x74 value:1];
        });
        assert([[mine currentBluetoothListeningMode] isEqual:@"transparency"]);

        /* Leak proof switched off elsewhere comes back on; one that refuses is not pestered. */
        settle(70);
        dispatch_sync(bannerQueue, ^{ [earbuds say:0x90 value:headset.leak = 2]; });
        settle(3);
        assert(headset.leak == 1 && leakSets == 2);
        /* Off without any report: the refresh finds it, and the charge that fell. */
        headset.leak = 0;
        headset.charge = 79;
        settle(160);
        assert(headset.leak == 1 && leakSets == 3 && [battery[@"Current Capacity"] isEqual:@79]);
        leakSets = 2;
        settle(70);
        headset.stubborn = true;
        dispatch_sync(bannerQueue, ^{ [earbuds say:0x90 value:headset.leak = 0]; });
        settle(40);
        assert(leakSets == 4);
        headset.stubborn = false;

        /* The LE link drops: back without a scan. The headset goes away: closed, and iOS's own list again. */
        scans = 0;
        dispatch_sync(bannerQueue, ^{
            id central = control.central;
            [(id)control centralManager:central didDisconnectPeripheral:earbuds error:nil];
        });
        assert([[mine availableBluetoothListeningModes] isEqual:@[ @"stock" ]]);
        settle(25);
        assert(connects == 2 && !scans && [[mine currentBluetoothListeningMode] isEqual:@"transparency"]);
        cancels = 0;
        found(kMine, 0);
        assert(cancels == 1 && !control.central && !batterySources);
        assert(![mine setCurrentBluetoothListeningMode:@"anc" error:NULL]);

        /* No answers: nothing is set. Another service, or Picun's other family: nothing is written. */
        [frames removeAllObjects];
        leakSets = 0;
        headset = (model_t) { .noise = -1, .leak = -1 };
        found(kMine, 1);
        settle(12);
        assert(frames.count == 5 && !leakSets && [[mine availableBluetoothListeningModes] isEqual:@[ @"stock" ]]);
        [frames removeAllObjects];
        for (int i = 0; i < 2; i++) {
            found(kMine, 0);
            control = nil; /* forgets the peripheral */
            headset = (model_t) { .foreign = !i, .unsupported = i };
            connects = scans = 0;
            found(kMine, 1);
            settle(40);
            assert(!frames.count && scans == 1 && connects == !i && control.central);
        }
        assert(!otherFrames);

        /* The off switch in the settings file: noise control only. */
        NSMutableDictionary *plist = [storedSettings() mutableCopy];
        plist[@"LeakProof"] = @NO;
        saveSettings(plist);
        dispatch_sync(bannerQueue, ^{ restartDiscovery(); });
        headset = (model_t) { .noise = 1, .leak = 0 };
        found(kMine, 1);
        settle(8);
        assert(frames.count && !leakSets && [[mine currentBluetoothListeningMode] isEqual:@"anc"]);
        for (size_t i = 0; i < frames.count; i++)
            assert(wasSent(i, 0x76, 0) || wasSent(i, 0x74, 0));

        /* Off again: iOS's own answers, and the headset does not come back by itself. */
        [page setStyle:@NO specifier:nil];
        assert(!settings().enabled);
        assert([[mine modelID] isEqual:@"Device1494,10"]);
        assert([mine setCurrentBluetoothListeningMode:@"x" error:NULL]);
        dispatch_sync(bannerQueue, ^{ restartDiscovery(); });
        link_.quiet_until = 0;
        banners = scans = 0;
        foundDevice(kMine, 1, @"PICUN F8", 0x05d6, 0x000a, 0);
        settle(30);
        assert(watching && !scans && !banners && !settings().enabled);
        [page setStyle:@YES specifier:nil];
        assert(settings().enabled && ![excluded(storedSettings(), NULL) count]);

        /* Nothing chosen. A Picun headset with another name is found by its advertisement, and all follows. */
        headset = (model_t) { .noise = 0, .leak = 0, .charge = 50 };
        forget(@{});
        found(kMine, 1);
        settle(10);
        assert(settings().enabled && !settings().limit && settings().protocol && banners == 1 && connects == 1);
        assert([[mine modelID] isEqual:@"Device1,8202"] && headset.leak == 1 && leakSets == 1);
        assert([[mine currentBluetoothListeningMode] isEqual:@"normal"]);
        dispatch_sync(bannerQueue, ^{ restartDiscovery(); }); /* its own change of the settings */
        assert(control.writer && connects == 1);
        /* Every later connection, also of a headset that forgot the mode: no scan, a banner, leak proof. */
        for (int i = 0; i < 3; i++) {
            found(kMine, 0);
            headset.leak = 0;
            found(kMine, 1);
            settle(10);
            assert(headset.leak == 1 && scans == 1 && banners == 2 + i);
        }
        /* iOS starts again with the headset connected: no banner, the rest as ever. */
        forget(storedSettings());
        link_.quiet_until = now() + 10;
        headset.leak = 0;
        found(kMine, 1);
        settle(10);
        assert(!banners && headset.leak == 1);

        /* By its name alone: chosen at once, before it is heard on LE, whatever its numbers. */
        headset = (model_t) { .silent = true };
        forget(@{});
        foundDevice(kMine, 1, @"PICUN F8", 0x1234, 1, 0);
        assert(settings().enabled && settings().protocol && banners == 1);

        /* Another brand with the same chip and packets, but not Picun's service: left alone. */
        headset = (model_t) { .foreign = true };
        forget(@{});
        found(kMine, 1);
        settle(30);
        assert(connects == 1 && !settings().enabled && !banners && !frames.count);
        found(kMine, 0);
        found(kOther, 1); /* the next one is looked for itself, not at the LE address of the one before */
        settle(5);
        assert(connects == 1 && scans == 2);
        /* Picun's other family: the look, no commands. */
        headset = (model_t) { .unsupported = true };
        forget(@{});
        found(kMine, 1);
        settle(5);
        assert(settings().enabled && banners == 1 && !connects && !frames.count);
        headset = (model_t) { .silent = true };

        /* Another brand with the same chip: two scans, no change. AirPods and the rest: not even that. */
        forget(@{});
        found(kMine, 1);
        settle(200);
        assert(scans == 2 && !settings().enabled && !banners && !frames.count);
        forget(@{});
        foundDevice(kMine, 1, @"PICUN", 0x004c, 0x200a, 0);
        foundDevice(kMine, 1, @"AirPods Max", 0x004c, 0x200a, 0);
        foundDevice(kOther, 1, @"Other", 0x0075, 1, 0);
        settle(30);
        assert(!scans && !settings().enabled && !banners);
        forget(@{ @"Automatic": @NO });
        assert(!watching && !settings().enabled);

        /* A method with other types is not replaced. */
        IMP before = NULL;
        assert(!hook(FakeAVOutputDevice.class, "modelID", "I@:", (IMP)modelID, &before) && !before);
        assert(!hook(Nil, "modelID", "@@:", (IMP)modelID, &before) && !before);
        puts("headset hooks: ok");
    }
    return 0;
}
