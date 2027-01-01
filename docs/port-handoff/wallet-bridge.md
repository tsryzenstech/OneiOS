# Wallet bridge: study

Question: can Apple Wallet on OneiOS use Google Wallet as its backend, through the part of Android that still runs?

Date: 2026-12-31. Phone: S24 Ultra, native takeover, runtime 0.1.129, iOS 27.3 (`24C69`, V54AP).
This is a study. No code changed and nothing here was tested on the phone; the phone was only read.

Update, 2027-01-01: the [recommended first step](#recommended-first-step) is implemented and host-tested, not booted.
Its switch is `oneios-nfc-hide` (default `1`; `0` keeps the nodes). [Wallet without a Secure Element](../research/wallet-without-se.md)
continues this study.

Labels: **[P]** proven by a log line, a read of the phone or the code. **[I]** inferred from proven facts.
**[G]** guess, needs a phone test.

## Answer

| Part | Verdict | Effort | Risk |
|---|---|---|---|
| Wallet opens without Apple Pay errors | Feasible; [first step](#recommended-first-step) | Small (about a day) | Low |
| Passes stored locally (`.pkpass`) | Probably works today; never tried | Small: test, then fix what the test shows | Low |
| Import from Google Wallet, automatic | Not feasible: no public API reads a user's passes | - | - |
| Import from Google Wallet, by hand | Partly feasible: the issuer's own `.pkpass`, or a static barcode retyped | Small to medium | Low |
| NFC tag reading in iOS | Possible in principle | Large (weeks) | Medium |
| Tap to pay from iOS, Apple Pay or Google Wallet cards | **Not feasible** | - | - |
| Pay by returning to Android | The return works; whether Google Wallet then pays on this phone is not known | Small to medium | Low |

A bridge that makes Google Wallet the backend of Apple Wallet is not feasible. What is worth building is Wallet as a
clean, local, passes-only app.

## 1. Why Apple Pay fails to initialise

OneiOS tells iOS that the phone has a Secure Element, and nothing answers when iOS asks for it.

1. The V54AP `registry.bin` keeps Apple's NFC device tree nodes `stockholm`, `stockholm-spmi`, `hammerfest` and
   `hammerfest-spmi`, and `/product/nfc-express`. OneiOS has no driver behind them. **[P]**
2. MobileGestalt answers `SecureElement` by looking for a device tree node named `stockholm`. The node is there, so the
   answer is YES. **[P: disassembly of `libMobileGestalt`]** PassKit's error for a NO answer beside an installed
   NearField framework is absent from the fully decoded log, which agrees. **[P]**
3. `com.apple.nfcd`, `com.apple.seserviced` and `com.apple.frauddefensed` are disabled in the guest's launchd
   `disabled.plist`, on purpose (`LAUNCHD_DISABLED_LABELS`,
   `tools/oneios-tool/crates/oneios-fwprep/src/launchd.rs`). **[P]**
4. `passd` asks `nfcd` for the Secure Element's serial number and gets none. **[P]**

From the boot of 2026-12-31 (UTC times):

```text
launchd  failed lookup: name = com.apple.nfcd.hwmanager, requestor = passd, error = 3: No such process
09:12:59.839695 passd  -[NFHardwareManager cachedEmbeddedSecureElementSerialNumber:] Error Domain=nf.fwk Code=7 "No connection to nfcd"
09:12:59.941943 passd  +[NFSecureElement() embeddedSecureElementSerialNumber] not available. Please file a radar.
09:13:07.072247 passd  Secure element available: NO, is on supported device: YES, is broker registered: NO, can register for peer payment: NO
                passd  Can initalize the com.apple.pay cloud store: NO
                passd  [PDCloudStoreNotificationCoordinator setApplePayContainer:] Failed initialization with error: PKPassKitErrorDomain Code=-5001
09:13:08.666134 passd  Returning peer payment registration status device not compatible for device without secure element
```

`passd` made that failed lookup 143 times in the 37 minutes of that log.

**The contradiction.** `PKSecureElementIsAvailable` in PassKitCore returns the MobileGestalt answer (when NearField is
installed and the device is not in ephemeral multi-user mode). Only when the caller's bundle ID is `com.apple.passd` does
it also require a serial number. **[P: disassembly]** So `passd` decides NO, while the Wallet app, Settings and
SpringBoard decide YES and offer Apple Pay on top of a daemon that refuses it. **[I]** That is the likely source of the
message on the screen. **[G]** The saved logs contain no launch of the Wallet app, so the exact message could not be tied
to a log line.

**Enabling `nfcd` and `seserviced` is not the fix.** They would find no Apple NFC controller, Secure Element or SEP.
**[I]** Faking a serial number would only move
the failure to card provisioning, and is excluded by section 3.

Not the cause: `passd` was killed once for memory (09:22:27) and came back; its next start gave the same errors.

**Passes are separate and healthy so far.** In the same boot `passd` initialised the `com.apple.passes` and
`com.apple.passes.sync.secure` stores (`Can initalize the passes cloud store container: YES`, account available), and
its database exists with no pass in it. **[P]** `PKPassbookIsSupported` depends on the device class, not on the Secure
Element. **[P]**

## 2. What runs on Android during takeover

Read from the phone with iOS running:

| Component | State |
|---|---|
| `zygote`, `system_server`, `surfaceflinger` | Stopped |
| Google Play services, Google Wallet, `com.android.nfc`, `com.android.se` | Installed, not running |
| NFC HAL `android.hardware.nfc.INfc/default` (NXP SN100U, `/dev/pn547`) | Running |
| Secure Element HAL `android.hardware.secure_element.ISecureElement/eSE1` | Running |
| `keystore2`, KeyMint (TEE and StrongBox), `servicemanager` | Running |

The hardware services survive. Everything that makes up Google Wallet does not. The takeover stops it by design
([interface.md](../../oneos/interface.md) sections 4 and 4a).

Google Wallet's tap to pay needs all of these:

- Its own app process and Play services, on a live Android framework.
- The framework NFC service, which routes the terminal's commands to the wallet app
  ([host card emulation](https://developer.android.com/develop/connectivity/nfc/hce)).
- Google's device checks. Google says Wallet
  [does not run on rooted phones or custom ROMs](https://support.google.com/wallet/answer/12200245). This phone is rooted.
- Card tokens and keys that belong to that app. No public API gives them to another app, and `keystore2` binds keys to
  the UID that made them.

Starting a hidden Android framework beside iOS would be a large change: memory (iOS's RAM is never swapped), the panel,
the stop loop and the way back all assume it is off. It would still leave the last two points, so it is not proposed.

## 3. Feasibility

### Wallet opens without errors

Remove the false claim, so that every process gets the same answer: no Secure Element. PassKit has a branch for that
case. What Wallet and Settings then draw on 27.3 is **[G]**.

- Cost: Apple Pay disappears from Wallet, Settings and Safari. Nothing that works is lost.
- Blocks it: nothing known.

### Passes stored locally

Signed `.pkpass` files (boarding passes, tickets, loyalty cards) are opened from Safari, Mail or Files. PassKit checks the
issuer's signature on the device. The installed parts are present (`Passbook.app`, `PassbookUIService`), and the store
opens, but adding a pass has never been tried. **[G]** that it works.

- Barcodes and QR codes are the useful part. A pass that relies on NFC at the reader will not work.
- Updates pushed by the issuer depend on Apple push and are untested.

### Import from Google Wallet

- The Android API ([`PayClient`](https://developers.google.com/android/reference/com/google/android/gms/pay/PayClient))
  has `savePasses` and `savePassesJwt`, which add passes. None of its methods lists or reads them. The web API serves
  issuers, for their own passes.
- Copying Google Wallet's private database out of `/data` is not proposed. It is another app's private store, has no
  stable format, and holds payment data beside the passes.
- [Google Takeout](https://support.google.com/googlepay/answer/9015738) can export Google Wallet data. Google's page does
  not say whether passes are included, or in what form. The owner can check with one export; do not write an importer
  before that.
- Google's [pass converter](https://developers.googleblog.com/en/open-source-pass-converter-for-mobile-wallets) is for
  issuers and needs signing credentials.

What does work, by kind:

| Pass | Way |
|---|---|
| Boarding pass, event ticket | Ask the issuer's site, app or email for "Add to Apple Wallet" |
| Loyalty card with a static barcode | Same, or make a new pass with the same number |
| Rotating barcode, transit card, car key, ID, payment card | Cannot be copied |

To make a pass: PassKit in 27.3 has a user-made pass feature (`is_user_pass`); whether Wallet shows it here is **[G]**.
If it does not, a small guest helper could build a pass from a number the owner types and add it through
`addUnsignedPassesAtURLs:`, which `passd` allows only with an Apple entitlement (`com.apple.passes.add-unsigned` by its
name; the exact check was not traced). Effort medium. Ask the owner before building this.

### NFC tag reading

The HAL is alive and its normal client (`com.android.nfc`) is stopped, so a root helper could open it. Needed:

1. Host: a Binder client of `INfc/default` on the pattern of `runtime/bridges/hal`, plus the NCI protocol above it
   (reset, discovery, tag types, NDEF).
2. Link: a new host and guest channel like the others in `runtime/xnuhost/src/ikernel_host/`.
3. Guest: a replacement for the `nfcd` services that CoreNFC calls. That private protocol is the hard part.
4. Return: close the HAL on every exit, so One UI's NFC starts clean. This is the main risk.

Limit it to reading tags; no card emulation. It also needs a capability separate from the Secure Element answer, since
the first step hides both. Low value for the effort: do it last, if at all.

### Tap to pay inside iOS

**Not feasible, and not to be pursued.** Apple Pay needs Apple's Secure Element, SEP and servers that vouch for the
device. Google Wallet's cards need Google's app, its device checks and its own keys. Using either from iOS would mean
defeating payment security, so this study stops here.

### Paying by returning to Android

The normal return already works. Two returns today, from `return.log`: about 50 s until `One UI restored in place`. In
the second one, zygote started 10 s after the request, `system_server` 12 s after, and storage unlocked 27 s after. **[P]**
When Google Wallet becomes usable was not measured.

A "Pay with Android" shortcut could ask for the same return (`session/return.request`, the file the return watcher acts on) and open
Google Wallet afterwards. It would touch no payment data. Two limits:

- It is far too slow at the till; it must be started in the queue.
- First check that Google Wallet pays at all on this phone in One UI. If Google's checks refuse it, there is nothing to
  shortcut, and OneiOS should not work around that. A physical card or another device is then the answer.

## Recommended first step

**Stop advertising the Secure Element**, in the runtime, when the registry is loaded. No image rebuild is needed.

`runtime/ikernel/src/iokit.rs`:

1. Add `prune_unbacked_nfc()` beside `prune_unbacked_display_subsystems()`, which already does this for displays: collect
   the IODeviceTree nodes named exactly `stockholm`, `stockholm-spmi`, `hammerfest` or `hammerfest-spmi`, remove them from
   their parents' `children`, and call `clear_subtree_planes()`. Do not delete array entries: other nodes refer to them
   by index.
2. Delete `nfc-express` from `/product` with `del_prop`, as `sanitize_audio_capture()` does.
3. Call it in `build_registry()` after `prune_unbacked_display_subsystems()`, for phone profiles only, not Watch or Mac.
4. Log one line with the number of nodes removed.
5. Off switch: `oneios-nfc-hide=0` keeps them.
6. MobileGestalt's cache must be rebuilt once. This phone's registry still holds `supports-spatial-audio-capture`, so the
   existing code already clears the cache at every start (`cleared MobileGestalt cache` is in today's `xnuhost.log`). Add
   `nfc-express` to `NEEDLES` for registries without that key.

Leave `launchd.rs` alone: `nfcd` and `seserviced` stay disabled and `passd` stays on demand.

Host tests, in the same file, on the pattern of `sanitize_audio_capture_strips_spatial_capture_from_product_only`:

- The four nodes cannot be found from the root, by path or by iteration; siblings and their indexes are unchanged.
- Only `/product` loses `nfc-express`; its other properties stay.
- A registry without these nodes is unchanged.
- With the switch on, or on a Watch or Mac profile, nothing changes.

Run `cargo fmt --all` in `runtime/` and `runtime/host-tests.sh`. In the same commit, update "Native Passbook widget
services" in [userland.md](../userland.md) and the switch in [booter.md](../booter.md).

Risk: another process may look for these nodes. `CommCenter` already logs `NFHardwareManager not ready`; compare its
start before and after. The phone tests below are needed before this ships as a default.

### Phone tests

The owner is present for all of them. No card is added and no payment is made.

1. Before the change: open Wallet, then Settings > Wallet & Apple Pay. Note the exact message, then pull the log. This
   closes the gap in section 1.
2. After the change: the new prune line is in `xnuhost.log`; the `file a radar` line is gone; `nfcd.hwmanager` lookups by
   `passd` fall well below 143 in the same time. The line `Secure element available: NO` and the `-5001` error may stay:
   they are now true.
3. Wallet opens with no error and offers no payment card. Settings offers no Apple Pay.
4. The Passbook widget still draws, and SIM and mobile data behave as before.
5. Open a signed sample `.pkpass` from Files: the Add sheet appears, the pass and its barcode show, and both are still
   there after closing Wallet and after a new session.
6. Return to One UI: it completes, and Android's NFC still turns on.

If test 5 fails, that failure is the next task.

## Order after that

1. The first step above.
2. The local pass test, and fixes if needed.
3. The owner checks whether Google Wallet pays in One UI, and what a Takeout export contains.
4. Only if those are positive: the return shortcut, or an importer.

## Reading the logs again

`passd`'s important lines are in PassKitCore and NearField. Without the matching dyld shared cache, `ioslog` prints them
as `Unknown shared string message`, which hides the cause. Pull with `oneios-tool phone pull-log --native --keep`, then
decode with a complete 24C69 cache. Some sub-caches in this machine's `out/` are sparse and cannot be used for this.
