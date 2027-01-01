/* SPDX-License-Identifier: MIT */
/* Runs Wallet.m on a Mac (Mac Catalyst) against stand-ins with the names and method types of iOS 27.3. */
#include <dlfcn.h>
static void *standIn(const char *name);
#define WALLET_GROUPS_CLASS "FakeGroups"
#define WALLET_TEMPLATES_CLASS "FakeTemplates"
#define WALLET_PASS_CLASS "FakePass"
#define WALLET_WORKSPACE_CLASS "FakeWorkspace"
#define WALLET_SYMBOL(name) standIn(name)
#include "Wallet.m"
#undef NDEBUG
#include <assert.h>

static BOOL chip, userPasses = YES, scanAddress = YES, translated;
static BOOL secureElement(void) { return chip; }
static BOOL userPassesSupported(void) { return userPasses; }
static NSString *localized(NSString *key) { return translated ? [@"T " stringByAppendingString:key] : key; }
static NSString *address = @"camera://test";
static void *standIn(const char *name)
{
    if (!strcmp(name, "PKSecureElementIsAvailable")) return (void *)secureElement;
    if (!strcmp(name, "PKUserGeneratedPassSupported")) return (void *)userPassesSupported;
    if (!strcmp(name, "PKPassScanCodeURL")) return scanAddress ? (void *)&address : NULL;
    if (!strcmp(name, "_Z17PKLocalizedStringP8NSString")) return (void *)localized;
    return NULL;
}

@interface FakePass : NSObject
@end
@implementation FakePass
- (id)initWithData:(NSData *)data error:(NSError **)error
{
    if (data.length && *(const char *)data.bytes == 'P') return [self init];
    if (error) *error = [NSError errorWithDomain:@"test" code:1 userInfo:nil];
    return nil;
}
@end

static BOOL emptyTemplate;
@interface FakeTemplates : NSObject {
  @public
    FakePass *standardPass, *membershipPass, *eventPass;
}
@end
static __weak FakePass *lastMembership;
@implementation FakeTemplates
- (id)init
{
    if ((self = [super init]) && !emptyTemplate) {
        standardPass = [FakePass new];
        membershipPass = [FakePass new];
        eventPass = [FakePass new];
        lastMembership = membershipPass;
    }
    return self;
}
@end

static int opened;
@interface FakeWorkspace : NSObject
@end
@implementation FakeWorkspace
+ (id)defaultWorkspace { static id one; return one = one ?: [self new]; }
- (BOOL)openSensitiveURL:(id)url withOptions:(id)options
{
    (void)options;
    assert([[url absoluteString] isEqual:address]);
    opened++;
    return YES;
}
@end

static int setups;
static UIViewController *shown;
static id edited;
static long long editedStyle;
static NSArray *added;
@interface FakeGroups : UIViewController
@end
@implementation FakeGroups
- (void)startPaymentPreflight:(id)sender withPaymentSetupMode:(long long)mode referrerIdentifier:(id)referrer
                referralSource:(id)source campaignIdentifier:(id)campaign paymentNetworks:(id)networks
   transitNetworkIdentifiers:(id)transit allowedFeatureIdentifiers:(id)features productIdentifiers:(id)products
           sectionIdentifier:(id)section
{
    assert([sender isEqual:@1] && mode == 7 && [referrer isEqual:@2] && [source isEqual:@3] && [campaign isEqual:@4]);
    assert([networks isEqual:@5] && [transit isEqual:@6] && [features isEqual:@7] && [products isEqual:@8]);
    assert([section isEqual:@9]);
    setups++;
}
- (void)presentUserPassEditorForPass:(id)pass style:(long long)style sourceImage:(id)image
          analyticsSessionIdentifier:(id)identifier analyticsEntrySource:(id)source completion:(void (^)(void))done
{
    assert(!image && !identifier && !source && !done);
    edited = pass;
    editedStyle = style;
}
- (void)_presentAddPassesControllerWithPasses:(id)passes { added = passes; }
- (void)presentViewController:(UIViewController *)controller animated:(BOOL)animated completion:(void (^)(void))done
{
    (void)animated;
    (void)done;
    shown = controller;
}
@end

static UIAlertController *press(FakeGroups *groups)
{
    shown = nil;
    [groups startPaymentPreflight:@1 withPaymentSetupMode:7 referrerIdentifier:@2 referralSource:@3 campaignIdentifier:@4
                  paymentNetworks:@5 transitNetworkIdentifiers:@6 allowedFeatureIdentifiers:@7 productIdentifiers:@8
                sectionIdentifier:@9];
    return (UIAlertController *)shown;
}

static void choose(UIAlertController *sheet, NSString *title)
{
    for (UIAlertAction *action in sheet.actions)
        if ([action.title isEqual:title]) {
            ((void (^)(UIAlertAction *))[action valueForKey:@"handler"])(action);
            return;
        }
    assert(!"row");
}

static NSURL *file(NSString *name, NSString *content)
{
    NSURL *url = [NSURL fileURLWithPath:[NSTemporaryDirectory() stringByAppendingPathComponent:name]];
    assert([content writeToURL:url atomically:YES encoding:NSUTF8StringEncoding error:nil]);
    return url;
}

int main(void)
{
    @autoreleasepool {
        assert(!installed); /* not the Wallet app */
        assert(install() && install());
        FakeGroups *groups = [FakeGroups new];

        chip = YES;
        assert(!press(groups) && setups == 1); /* a real iPhone keeps card setup */
        chip = NO;
        UIAlertController *sheet = press(groups);
        assert(setups == 1 && sheet.preferredStyle == UIAlertControllerStyleActionSheet && sheet.actions.count == 6);

        choose(sheet, @"Membership Card");
        assert([edited isKindOfClass:FakePass.class] && editedStyle == 3 && edited == lastMembership);
        choose(sheet, @"Event Ticket");
        assert(editedStyle == 4);
        choose(sheet, @"Other Pass");
        assert(editedStyle == 1);
        emptyTemplate = YES;
        edited = nil;
        choose(sheet, @"Event Ticket");
        assert(!edited && ((UIAlertController *)shown).preferredStyle == UIAlertControllerStyleAlert);

        choose(sheet, @"Scan Code");
        assert(opened == 1);

        OneiOSWalletImport *import = [OneiOSWalletImport new];
        import.groups = groups;
        UIDocumentPickerViewController *none = nil;
        NSURL *good = file(@"oneios-wallet-good.pkpass", @"P"), *bad = file(@"oneios-wallet-bad.pkpass", @"x");
        [import documentPicker:none didPickDocumentsAtURLs:@[ good, bad ]];
        assert(added.count == 1);
        added = nil;
        [import documentPicker:none didPickDocumentsAtURLs:@[ bad ]];
        assert(!added && shown);
        [NSFileManager.defaultManager removeItemAtURL:good error:nil];
        [NSFileManager.defaultManager removeItemAtURL:bad error:nil];

        /* A missing part takes only its own rows away. */
        userPasses = NO;
        assert(press(groups).actions.count == 3);
        scanAddress = NO;
        assert(press(groups).actions.count == 2);
        userPasses = scanAddress = translated = YES;
        choose(press(groups), @"T PASS_WELCOME_CARD_SCAN_CODE_ACTION");
        assert(opened == 2 && setups == 1);

        /* Other method types, or nothing left to offer: back to iOS's own way. */
        assert(hasMethod(FakeGroups.class, EDITOR_SEL, "v64@0:8@16q24@32@40@48@?56"));
        assert(!hasMethod(FakeGroups.class, EDITOR_SEL, "v56@0:8@16q24@32@40@48") && !hasMethod(Nil, @selector(init), "@16@0:8"));
        userPasses = YES;
        scanAddress = NO;
        assert(!showSheet([UIViewController new]));
        puts("test_wallet: ok");
    }
    return 0;
}
