/* SPDX-License-Identifier: MIT */
/* Runs headset.m on a Mac against stand-ins with the names and method types of the iOS 27.3 classes. */
#define HEADSET_SETTINGS_PATH "/tmp/oneios-headset-test.plist"
#define HEADSET_CLASS_PREFIX "Fake"
#include "headset.m"
#undef NDEBUG
#include <assert.h>

static NSString *const kMine = @"02:00:5E:10:AB:CD";
static NSString *const kOther = @"02:00:5E:10:AB:CE";

@interface FakeAVOutputDevice : NSObject
@property(nonatomic, copy) NSString *model, *deviceID;
@property(nonatomic, strong) id identifyingMACAddress;
@end
@implementation FakeAVOutputDevice
- (id)modelID { return self.model; }
- (id)availableBluetoothListeningModes { return @[ @"stock" ]; }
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
@property(nonatomic) unsigned int connectedServices;
@end
@implementation FakeCBDevice
@end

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
    assert([self.centerContentText isEqual:@"Headset"]);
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
- (unsigned int)vendorId { return 0x1234; }
- (unsigned int)productId { return 7; }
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

static void found(NSString *address, unsigned services)
{
    FakeCBDevice *device = [FakeCBDevice new];
    device.btAddressData = bytesOf(address);
    device.name = @"Headset";
    device.connectedServices = services;
    ((FakeCBDiscovery *)watching).deviceFoundHandler(device);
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
        assert([[mine availableBluetoothListeningModes] isEqual:@[ @"stock" ]]); /* nothing invented */
        NSError *error = nil;
        assert(![mine setCurrentBluetoothListeningMode:@"x" error:&error] && error);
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
        restartDiscovery();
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
        ((FakeCBDiscovery *)watching).deviceLostHandler(lost);
        found(kMine, 1);
        assert(banners == 2);

        /* Off again: iOS's own answers, no watch, no file. */
        [page setStyle:@NO specifier:nil];
        assert(!settings().enabled && access(HEADSET_SETTINGS_PATH, F_OK));
        assert([[mine modelID] isEqual:@"Device1494,10"]);
        assert([mine setCurrentBluetoothListeningMode:@"x" error:NULL]);
        restartDiscovery();
        assert(!watching);

        /* A method with other types is not replaced. */
        IMP before = NULL;
        assert(!hook(FakeAVOutputDevice.class, "modelID", "I@:", (IMP)modelID, &before) && !before);
        assert(!hook(Nil, "modelID", "@@:", (IMP)modelID, &before) && !before);
        puts("headset hooks: ok");
    }
    return 0;
}
