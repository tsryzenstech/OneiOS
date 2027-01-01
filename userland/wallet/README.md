# Wallet's add button without Apple's chip

`liboneios-wallet.dylib` makes the "+" button of Wallet useful on native iKernel (iPhone, iOS 27.3 `24C69`). iOS
answers "+" with card setup, which asks for a Secure Element first and ends in an alert. With this library the same tap
opens a sheet with what needs no chip. The file is opt-in: a kit without it behaves as before.

Status: built and host-tested, never run on a phone. iOS facts below were read in the `24C69` binaries.

## What it shows

| Row | What happens |
|---|---|
| Membership Card, Event Ticket, Other Pass | iOS's own pass editor opens with iOS's own empty template. The pass is made on the phone |
| Scan Code | The camera opens by the address that Wallet's own empty page uses for this button |
| Choose from Files | A file picker for `.pkpass`. Wallet's own "add pass" page then shows the pass and asks |

There is no row for payment cards, and the sheet says why. Three names come from Wallet's own translations; our texts
are in English and Italian. The library adds no card, signs nothing, sends nothing and never logs what a pass contains.

## How it works

- It is loaded into `/Applications/Passbook.app/Passbook` only (`wants_wallet_dylib`, `runtime/ikernel/src/proc.rs`),
  on an iPhone profile with build `24C69`, when the file is in the guest. It checks the process and the build again.
- It replaces one method, the card setup start of `PKPassGroupsViewController`. All of Wallet's ways into card setup go
  through it: "+", the offers on the main page and links. If `PKSecureElementIsAvailable` says yes, or cannot be
  asked, iOS's own code runs.
- Each row first checks its classes, selectors and method types. If one differs, that row is left out. With no row
  left, iOS's own code runs and the alert appears as before.
- The pass rows also need iOS's own answer that user-made passes are supported (a feature flag, and an Apple account
  that is not managed by an organisation).
- The editor page is opened with the method that Wallet offers to App Intents. The templates come from the object
  behind Wallet's template picker. The editor saves through `PKPassLibrary`, so `passd` has the last word.

Not known before a phone run: whether `passd` accepts the finished pass here (it has no chip check on this path that we
found, but its own code for user-made passes was not read), and whether the file picker opens under iKernel.

Off switch: `boot-args-add=oneios-wallet-add=0` in `xnuhost.conf`.

Proof, in iOS's log (subsystem `org.oneios.wallet`): `oneios-wallet: add button ready` when Wallet starts,
`oneios-wallet: add sheet: create=1 scan=1 files=1` after "+", `oneios-wallet: pass editor for membershipPass: open`.

## Build and test

```sh
oneios-tool build ikernel rust guest --guest-parts wallet --out out/ikernel-wallet
# With iOS stopped. iKernel is needed once, for the insertion rule:
oneios-tool phone ikernel update --ikernel out/ikernel-wallet/bin/ikernel \
  --wallet out/ikernel-wallet/guest/usr/local/lib/liboneios-wallet.dylib
```

The off switch also needs the `xnuhost` of the same source. The test runs on a Mac as a Mac Catalyst program, against
stand-ins with the names and method types of the iOS classes:

```sh
S=$(xcrun --sdk macosx --show-sdk-path)
xcrun clang -target arm64-apple-ios17.0-macabi -isysroot $S -iframework $S/System/iOSSupport/System/Library/Frameworks \
  -L$S/System/iOSSupport/usr/lib -std=gnu11 -Wall -Wextra -Werror -fobjc-arc -framework Foundation -framework UIKit \
  -framework UniformTypeIdentifiers userland/wallet/test_wallet.m -o out/test_wallet
out/test_wallet -AppleLanguages '(en)'
```
