/* SPDX-License-Identifier: MIT */
/*
 * Wallet's "+" on a phone without Apple's Secure Element. iOS starts card setup, which stops at a chip check and shows
 * an alert. This library answers the same tap with what works without the chip: iOS's own pass editor, a pass from
 * Files, and the camera for a code. It adds no card, makes no request and signs nothing. See README.md.
 *
 * Names and method types were read in iOS 27.3 (24C69). If one differs, its row, or the whole change, is left out.
 */
#import <UIKit/UIKit.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#import <mach-o/dyld.h>
#import <objc/message.h>
#import <objc/runtime.h>
#import <os/log.h>
#include <dlfcn.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
#include <sys/sysctl.h>

#ifndef WALLET_GROUPS_CLASS /* the host test names stand-ins */
#define WALLET_GROUPS_CLASS "PKPassGroupsViewController"
#define WALLET_TEMPLATES_CLASS "_TtC9PassKitUI39UserGeneratedPassTemplatePickerFlowItem"
#define WALLET_PASS_CLASS "PKPass"
#define WALLET_WORKSPACE_CLASS "LSApplicationWorkspace"
#define WALLET_SYMBOL(name) dlsym(RTLD_DEFAULT, name)
#endif
#define WALLET_BUILD "24C69"
#define WALLET_MAX_PASS (64u << 20)

/* PKEditUserPassStyle of the three templates. */
enum { kStyleGeneric = 1, kStyleMembership = 3, kStyleEvent = 4 };

typedef void (*PreflightIMP)(id, SEL, id, long long, id, id, id, id, id, id, id, id);
static PreflightIMP originalPreflight;
static atomic_bool installed;

static os_log_t walletLog(void)
{
    static os_log_t log;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ log = os_log_create("org.oneios.wallet", "add"); });
    return log;
}

static BOOL hasMethod(Class cls, SEL sel, const char *types)
{
    Method method = cls ? class_getInstanceMethod(cls, sel) : NULL;
    const char *found = method ? method_getTypeEncoding(method) : NULL;
    return found && !strcmp(found, types);
}

static BOOL hasClassMethod(Class cls, SEL sel, const char *types)
{
    return cls && hasMethod(object_getClass(cls), sel, types);
}

/* A yes/no function of PassKitCore. A missing one gives `missing`. */
static BOOL passKitAnswer(const char *name, BOOL missing)
{
    BOOL (*ask)(void) = (BOOL (*)(void))WALLET_SYMBOL(name);
    return ask ? ask() : missing;
}

/* Wallet's own translation of `key`, or our text when it has none. */
static NSString *text(const char *key, NSString *english, NSString *italian)
{
    NSString *(*localized)(NSString *) = (NSString *(*)(NSString *))WALLET_SYMBOL("_Z17PKLocalizedStringP8NSString");
    if (key && localized) {
        NSString *name = @(key), *found = localized(name);
        if ([found isKindOfClass:NSString.class] && found.length && ![found isEqualToString:name]) return found;
    }
    return [NSLocale.preferredLanguages.firstObject hasPrefix:@"it"] ? italian : english;
}

static UIViewController *topmost(UIViewController *from)
{
    while (from.presentedViewController && !from.presentedViewController.beingDismissed)
        from = from.presentedViewController;
    return from;
}

static void tell(UIViewController *from, NSString *message)
{
    UIAlertController *alert = [UIAlertController alertControllerWithTitle:nil
                                                                   message:message
                                                            preferredStyle:UIAlertControllerStyleAlert];
    [alert addAction:[UIAlertAction actionWithTitle:@"OK" style:UIAlertActionStyleDefault handler:nil]];
    [topmost(from) presentViewController:alert animated:YES completion:nil];
}

#pragma mark Create a pass

#define EDITOR_SEL \
    @selector(presentUserPassEditorForPass:style:sourceImage:analyticsSessionIdentifier:analyticsEntrySource:completion:)

static Class templatesClass(void)
{
    Class cls = objc_getClass(WALLET_TEMPLATES_CLASS);
    return hasMethod(cls, @selector(init), "@16@0:8") ? cls : Nil;
}

static BOOL canCreate(id groups)
{
    return passKitAnswer("PKUserGeneratedPassSupported", NO) && objc_getClass(WALLET_PASS_CLASS) && templatesClass()
        && hasMethod(object_getClass(groups), EDITOR_SEL, "v64@0:8@16q24@32@40@48@?56");
}

/* iOS makes one unsigned pass per template when its picker starts and keeps it in the property `name`. */
static id templatePass(const char *name)
{
    Class cls = templatesClass();
    Ivar slot = cls ? class_getInstanceVariable(cls, name) : NULL;
    if (!slot) return nil;
    __attribute__((objc_precise_lifetime)) id templates = [[cls alloc] init];
    if (!templates) return nil;
    ptrdiff_t offset = ivar_getOffset(slot);
    if (offset <= 0 || (size_t)offset + sizeof(void *) > class_getInstanceSize(cls)) return nil;
    void *value = NULL;
    memcpy(&value, (const char *)(__bridge const void *)templates + offset, sizeof value);
    id pass = (__bridge id)value;
    return [pass isKindOfClass:objc_getClass(WALLET_PASS_CLASS)] ? pass : nil;
}

static void createPass(UIViewController *groups, const char *name, long long style)
{
    id pass = templatePass(name);
    os_log(walletLog(), "oneios-wallet: pass editor for %{public}s: %{public}s", name, pass ? "open" : "no template");
    if (!pass) {
        tell(groups, text(NULL, @"This pass could not be started.", @"Impossibile iniziare questo pass."));
        return;
    }
    ((void (*)(id, SEL, id, long long, id, id, id, id))objc_msgSend)(groups, EDITOR_SEL, pass, style, nil, nil, nil, nil);
}

#pragma mark A pass from Files

@protocol OneiOSPassInit
- (instancetype)initWithData:(NSData *)data error:(NSError **)error;
@end

static BOOL canImport(id groups)
{
    Class pass = objc_getClass(WALLET_PASS_CLASS);
    return hasMethod(pass, @selector(initWithData:error:), "@32@0:8@16^@24")
        && hasMethod(object_getClass(groups), @selector(_presentAddPassesControllerWithPasses:), "v24@0:8@16");
}

@interface OneiOSWalletImport : NSObject <UIDocumentPickerDelegate>
@property(nonatomic, weak) UIViewController *groups;
@end

@implementation OneiOSWalletImport
- (void)documentPicker:(UIDocumentPickerViewController *)picker didPickDocumentsAtURLs:(NSArray<NSURL *> *)urls
{
    (void)picker;
    UIViewController *groups = self.groups;
    if (!groups) return;
    NSMutableArray *passes = [NSMutableArray array];
    for (NSURL *url in urls) {
        NSNumber *size = nil;
        [url getResourceValue:&size forKey:NSURLFileSizeKey error:nil];
        NSData *data = size.unsignedLongLongValue <= WALLET_MAX_PASS ? [NSData dataWithContentsOfURL:url] : nil;
        if (!data.length) continue;
        NSError *error = nil;
        id pass = [(id<OneiOSPassInit>)[objc_getClass(WALLET_PASS_CLASS) alloc] initWithData:data error:&error];
        if (pass && !error) [passes addObject:pass];
    }
    os_log(walletLog(), "oneios-wallet: %lu of %lu chosen files are passes", (unsigned long)passes.count,
           (unsigned long)urls.count);
    if (!passes.count) {
        tell(groups, text(NULL, @"This file is not a valid pass.", @"Questo file non è un pass valido."));
        return;
    }
    /* iOS's own sheet shows the passes and asks before it adds them. */
    ((void (*)(id, SEL, id))objc_msgSend)(groups, @selector(_presentAddPassesControllerWithPasses:), passes);
}
@end

static void chooseFile(UIViewController *groups)
{
    UTType *type = [UTType typeWithIdentifier:@"com.apple.pkpass"] ?: [UTType typeWithFilenameExtension:@"pkpass"];
    if (!type) return;
    UIDocumentPickerViewController *picker =
        [[UIDocumentPickerViewController alloc] initForOpeningContentTypes:@[ type ] asCopy:YES];
    OneiOSWalletImport *import = [OneiOSWalletImport new];
    import.groups = groups;
    picker.allowsMultipleSelection = YES;
    picker.delegate = import;
    /* The picker holds its delegate weakly. */
    objc_setAssociatedObject(picker, (const void *)chooseFile, import, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    [topmost(groups) presentViewController:picker animated:YES completion:nil];
}

#pragma mark Scan a code

/* The address Wallet's own empty page opens from "Scan Code". */
static NSURL *scanURL(void)
{
    NSString *__unsafe_unretained *address = (NSString *__unsafe_unretained *)WALLET_SYMBOL("PKPassScanCodeURL");
    NSString *value = address ? *address : nil;
    return [value isKindOfClass:NSString.class] && [value hasPrefix:@"camera:"] ? [NSURL URLWithString:value] : nil;
}

static id workspace(void)
{
    Class cls = objc_getClass(WALLET_WORKSPACE_CLASS);
    if (!hasClassMethod(cls, @selector(defaultWorkspace), "@16@0:8")
        || !hasMethod(cls, @selector(openSensitiveURL:withOptions:), "B32@0:8@16@24")) return nil;
    return ((id (*)(id, SEL))objc_msgSend)(cls, @selector(defaultWorkspace));
}

static void scanCode(void)
{
    BOOL opened = ((BOOL (*)(id, SEL, id, id))objc_msgSend)(workspace(), @selector(openSensitiveURL:withOptions:),
                                                            scanURL(), nil);
    os_log(walletLog(), "oneios-wallet: camera for a code: %{public}s", opened ? "open" : "refused");
}

#pragma mark The sheet

static BOOL showSheet(UIViewController *groups)
{
    BOOL create = canCreate(groups), import = canImport(groups), scan = scanURL() && workspace();
    if (!create && !import && !scan) return NO;
    UIAlertController *sheet = [UIAlertController
        alertControllerWithTitle:text(NULL, @"Add to Wallet", @"Aggiungi a Wallet")
                         message:text(NULL, @"Payment cards need Apple's security chip, which this phone does not have.",
                                      @"Le carte di pagamento richiedono il chip di sicurezza Apple, assente su questo "
                                      @"telefono.")
                  preferredStyle:UIAlertControllerStyleActionSheet];
    void (^row)(NSString *, void (^)(void)) = ^(NSString *title, void (^run)(void)) {
        [sheet addAction:[UIAlertAction actionWithTitle:title
                                                  style:UIAlertActionStyleDefault
                                                handler:^(UIAlertAction *action) {
                                                    (void)action;
                                                    run();
                                                }]];
    };
    if (create) {
        row(text("USER_GENERATED_PASS_TEMPLATE_NAME_MEMBERSHIP", @"Membership Card", @"Tessera"),
            ^{ createPass(groups, "membershipPass", kStyleMembership); });
        row(text("USER_GENERATED_PASS_TEMPLATE_NAME_EVENT", @"Event Ticket", @"Biglietto per evento"),
            ^{ createPass(groups, "eventPass", kStyleEvent); });
        row(text("USER_GENERATED_PASS_TEMPLATE_NAME_GENERIC", @"Other Pass", @"Altro pass"),
            ^{ createPass(groups, "standardPass", kStyleGeneric); });
    }
    if (scan) row(text("PASS_WELCOME_CARD_SCAN_CODE_ACTION", @"Scan Code", @"Scansiona codice"), ^{ scanCode(); });
    if (import) row(text(NULL, @"Choose from Files", @"Scegli da File"), ^{ chooseFile(groups); });
    [sheet addAction:[UIAlertAction actionWithTitle:text(NULL, @"Cancel", @"Annulla")
                                              style:UIAlertActionStyleCancel
                                            handler:nil]];
    sheet.popoverPresentationController.sourceView = groups.view;
    os_log(walletLog(), "oneios-wallet: add sheet: create=%d scan=%d files=%d", create, scan, import);
    [topmost(groups) presentViewController:sheet animated:YES completion:nil];
    return YES;
}

static void addPressed(id self, SEL cmd, id sender, long long mode, id referrer, id source, id campaign, id networks,
                       id transit, id features, id products, id section)
{
    /* With a Secure Element, or if nothing can be offered, iOS goes on as it always did. */
    if (NSThread.isMainThread && !passKitAnswer("PKSecureElementIsAvailable", YES)
        && [self isKindOfClass:UIViewController.class] && showSheet(self)) return;
    originalPreflight(self, cmd, sender, mode, referrer, source, campaign, networks, transit, features, products,
                      section);
}

static BOOL install(void)
{
    if (atomic_load(&installed)) return YES;
    Class cls = objc_getClass(WALLET_GROUPS_CLASS);
    SEL sel = @selector(startPaymentPreflight:withPaymentSetupMode:referrerIdentifier:referralSource:campaignIdentifier:
                        paymentNetworks:transitNetworkIdentifiers:allowedFeatureIdentifiers:productIdentifiers:
                        sectionIdentifier:);
    if (!hasMethod(cls, sel, "v96@0:8@16q24@32@40@48@56@64@72@80@88")) return NO;
    if (atomic_exchange(&installed, true)) return YES;
    Method method = class_getInstanceMethod(cls, sel);
    originalPreflight = (PreflightIMP)method_getImplementation(method);
    method_setImplementation(method, (IMP)addPressed);
    os_log(walletLog(), "oneios-wallet: add button ready");
    return YES;
}

static void imageAdded(const struct mach_header *header, intptr_t slide)
{
    (void)header;
    (void)slide;
    install();
}

__attribute__((constructor)) static void start(void)
{
    char build[32] = "";
    size_t size = sizeof build - 1;
    if (strcmp(getprogname(), "Passbook") || sysctlbyname("kern.osversion", build, &size, NULL, 0)
        || strcmp(build, WALLET_BUILD)) return;
    @autoreleasepool {
        if (!install()) _dyld_register_func_for_add_image(imageAdded);
    }
}
