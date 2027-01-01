# Wallet without Apple's NFC controller and Secure Element

Question: how does Apple Wallet use the chip, what can run without it, and what could stand in for it on a Galaxy?

Date: 2027-01-01. Target: S24 Ultra, native iKernel, iOS 27.3 (`24C69`, V54AP). Method: symbols and disassembly of
`passd`, `nfcd`, `seld`, PassKitCore, PassKitUI, NearField, CoreNFC and MobileGestalt, and the logs of the 2026-12-31
sessions. **Nothing in this document was booted.** Interfaces are described in our own words; no Apple code is here.

Labels: **[P]** read in the code or in a log. **[I]** inferred. **[G]** guess, needs the phone.

This continues the [Wallet bridge study](../port-handoff/wallet-bridge.md), which covers Google Wallet import and the
state of Android during takeover. Its "recommended first step" is now implemented (section 1.3).

## Summary

| Goal | Without Apple's chip | State |
|---|---|---|
| Wallet opens as a passes app, every process agrees there is no Secure Element | Yes | Implemented, host-tested, not booted |
| Add, show, update and share signed `.pkpass` files | Yes: no Secure Element check in the path **[P]** | Never tried on the phone |
| Passes the user makes in Wallet | Yes: no Secure Element check in the path we read, only in front of its button **[P]** | "+" hook built, host-tested, not booted (section 1.4) |
| Read NFC tags in iOS apps | Possible with a stand-in for `nfcd` over Android's NFC HAL | Design, section 3 |
| Loyalty passes at an NFC reader | Possible in principle: this protocol runs in software, not in the chip **[P]** | Design, section 3 |
| The owner's bank cards from inside iOS | No | Sections 4 and 5 |
| The owner's bank cards by going back to One UI | Possible if Google Wallet accepts this phone | Section 4.2 |
| Apple Pay cards | No: the keys exist only in chips Apple provisioned | Section 5 |

## 1. Why Wallet cannot start

### 1.1 The chain

1. V54AP's `registry.bin` describes Apple's NFC controller: device tree nodes `stockholm`, `stockholm-spmi`,
   `hammerfest` and `hammerfest-spmi`, and the key `nfc-express` on `/product`. No driver is behind them. **[P]**
2. MobileGestalt answers `SecureElement` with YES when a node named `stockholm` exists. Its answers about tag reading and
   the NFC radio read properties of the same node. **[P]**
3. PassKitCore's `PKSecureElementIsAvailable` returns that answer in every process except one. Inside `passd` it also
   wants the chip's serial number, which comes from `nfcd`. **[P]**
4. `nfcd` is disabled in the guest's launchd policy, and has no controller to talk to anyway. `passd` gets
   `nf.fwk Code=7 "No connection to nfcd"`, writes `embeddedSecureElementSerialNumber] not available. Please file a
   radar.`, and decides NO. **[P]**
5. So the Wallet app, Settings and SpringBoard say YES, and `passd`, which does the work, says NO. **[P]** Wallet shows
   its Apple Pay welcome card and asks `passd` to set up a card.
6. `passd`'s own precondition check stops at the Secure Element question before it looks at the account or the passcode.
   Wallet then shows a "could not set up" or "could not add card" alert. **[P]** for the refusal, **[G]** for the exact
   text the owner saw: no saved log contains a launch of the Wallet app.

The cost is not only the message. In one session `passd` wrote 420 `Failed to re-register with nfcd` lines and resumed
its dead connection 448 times. **[P]**

### 1.2 What does not need the chip

| Step | What it checks | Secure Element |
|---|---|---|
| Is Wallet usable | Device class, and that the Wallet app is installed | No **[P]** |
| May passes be added | For ordinary passes only the line above; for cards also the Secure Element | No **[P]** |
| Is the pass genuine | CMS signature against Apple's pass signer policy, in Security.framework | No **[P]** |
| Store it | Written by `passd`; log line `PDPassLibrary: wrote pass` | No **[P]** |
| Show it | Barcode and fields drawn by PassKitUI | No **[P]** |
| Update it | The issuer's web service, plus Apple push for the signal | No **[I]** |
| Share it | The `.pkpass` file through the share sheet | No **[I]** |
| iCloud sync | The passes container opens; only the Apple Pay container fails (`-5001`) | No **[P]** |

### 1.3 The fix

`prune_unbacked_nfc()` in `runtime/ikernel/src/iokit.rs` removes the four nodes and `/product/nfc-express` when the
registry is loaded, on iPhone profiles only. MobileGestalt then answers NO, in `passd` too, and PassKit takes the branch
it already has for a device with no Secure Element. Nothing is patched in the guest, no answer is faked, and no image
rebuild is needed. MobileGestalt's cache is made again once: its marker holds the ikernel program and this switch.

- Off switch: `boot-args-add=oneios-nfc-hide=0` keeps the nodes.
- What disappears: offers of Apple Pay in Wallet, Settings, Setup Assistant and Safari. None of them could work.
- What stays: `passd`, the Passbook widget, and the launchd policy.
- Other readers of these nodes in the system are the NFC libraries only. **[P]** `CommCenter` logs `NFHardwareManager not
  ready` today, so compare its start before and after.

Proof on the phone: the line `IOKit registry: pruned 4 NFC and Secure Element node(s)` in `xnuhost.log`, no
`file a radar` line from `passd`, and almost no lookups of `com.apple.nfcd.hwmanager`. `Secure element available: NO`
and the `-5001` error may stay; they are now simply true.

### 1.4 The add button

The "+" button is always drawn. **[P]** It starts the card setup flow, which asks for the Secure Element first, in the
app and again in `passd`. **[P]** Without one it ends in an alert, before and after the fix of section 1.3. The user-made
pass feature of iOS 27 ("create a pass") is a row inside that flow. Its own conditions are a feature flag and an Apple
account that is not managed by an organisation; it does not need the chip. **[P]**

The opt-in library [userland/wallet](../../userland/wallet/README.md) now answers "+" in the Wallet app when there is no
Secure Element. Built and host-tested, not booted. Its sheet offers:

- **Make a pass** (membership card, event ticket, other). `PKPassGroupsViewController` has an Objective-C method, kept
  for App Intents, that opens the pass editor for a given pass and style. The empty templates are made on the phone by
  the object behind the Swift template picker. We found no chip or server request in either. **[P]** The finished pass
  goes to `passd` by the same call as in Apple's flow; what `passd` does with it was not read. **[G]**
- **Scan a code**: the camera address that Wallet's empty page uses. **[P]**
- **Choose from Files**: a `.pkpass`, then Wallet's own "add pass" page.

Payment cards have no row. The switch `oneios-wallet-add=0` brings the alert back. A second way to a user-made pass is
the system action that creates one from a picture (`CreateUserPassIntent`); Shortcuts may offer it here. **[I]** Passes
also still come from Safari, Mail or AirDrop.

## 2. The software boundary to the chip

### 2.1 Layers

```text
Wallet, Settings, SpringBoard      apps with CoreNFC            Safari, App Store
          | XPC                            |                           |
        passd ------------------------- NearField.framework ----------+
                                           | NSXPC
                          nfcd             |  seld (remote card management)
                           |               |  seserviced (keys, car and home credentials)
               NFC_HAL / PN548_API libraries
                           | IOKit user client, serial or SPMI data channel
               Apple's NXP controller  ---- Secure Element ---- Secure Enclave pairing
```

| Daemon | Job | Here |
|---|---|---|
| `nfcd` | Owns the controller and Secure Element; gives sessions to clients | Disabled |
| `seld` | Runs the server's management scripts on the Secure Element | Starts at boot, fails its lookups, goes quiet |
| `seserviced` | Keys and credentials in the Secure Element for other features | Disabled |
| `passd` | Passes, cards, web service, cloud sync | On demand |

### 2.2 What is asked

NearField is a thin client. It talks to `nfcd` through one Objective-C protocol for the hardware manager and one for
each kind of session, with a callback protocol for each. **[P]**

- **Manager:** is there hardware, radio state, controller information, list of Secure Elements, cached serial number,
  are sessions allowed, queue a session.
- **Sessions that need no Secure Element:** tag reader, NDEF tag, host card emulation, field detection, loyalty.
- **Sessions that need one:** payment, Secure Element manager, trust, e-commerce, transit, unified access.

State read for each Secure Element: identifier, serial number, operating system and firmware versions, a sequence
counter, whether it is production signed, whether it is in restricted mode, supported technologies, root and signing key
identifiers, and several certificates. **[P]** The last group matters: each certificate is signed by a key that Apple
or the chip maker holds.

Commands to applets are ISO/IEC 7816-4 APDUs. Applets are grouped under GlobalPlatform security domains, and each domain
accepts changes only over a secure channel keyed for its owner
([Secure Element Management Service](https://globalplatform.org/wp-content/uploads/2018/05/GPC_2.3_I_Secure_Element_Management_Service_v1.0_PublicRelease.pdf)).

### 2.3 Loyalty passes are software

Loyalty passes at a reader use Apple's value added services protocol. In `nfcd` a host card emulation agent answers the
SELECT for `OSE.VAS.01` and the data request that follows. No command goes to the Secure Element. **[P]** `nfcd` imports
no encryption besides a hash, so the encrypted answer is prepared by the client, in PassKitCore. **[I]**

Public descriptions agree: the reader sends the hash of a pass type, and the phone returns data encrypted to the pass
issuer's public key, which is in the pass
([Apple](https://support.apple.com/guide/security/secbd55491ad/web),
[kormax/apple-vas](https://github.com/kormax/apple-vas), used as reading only: it states no licence). The phone holds no
secret of its own here. A genuine pass, added normally, could therefore be presented by any radio the software controls.

## 3. A local stand-in

### 3.1 Where to cut

| Level | What is replaced | Verdict |
|---|---|---|
| A. Under `nfcd` | A fake controller below Apple's NXP library | Rejected. Needs a full controller and firmware model. Connecting it to Samsung's real chip is dangerous: `nfcd` may load Apple firmware or radio settings into it |
| **B. Instead of `nfcd`** | Our own daemon that publishes `com.apple.nfcd.hwmanager` and the CoreNFC service | **Recommended** |
| C. Inside `passd` | Hooks that answer its questions | Rejected. Covers one client, breaks with every build |

### 3.2 Design of level B

A small guest daemon, `oneios-nfcd`, in `userland/wallet`, off by default (`oneios-nfc-bridge=1`).

- It takes the protocols from NearField at run time by name, so no Apple declaration is copied. Before it publishes the
  service it checks that every protocol, selector and type encoding it uses exists. If one differs it exits, and the
  phone behaves as it does today.
- **Honest answers:** hardware present, radio on or off as it really is, **zero** Secure Elements, no applets, no
  serial number. Every session that needs a Secure Element is refused with the error NearField defines for it.
- Reader and card emulation sessions go to a host link, as the GNSS and fingerprint bridges do.
- MobileGestalt gives one answer for "reads tags" and "has a Secure Element", because both come from `stockholm`. The
  bridge needs them apart. The properties of the node cannot do that, since its presence alone means YES. The override
  has to be in the daemon's clients (CoreNFC reads the tag reading answer), not in the registry. This is open work.

Host side, on the pattern of `runtime/bridges/hal/fingerprint.rs`:

- `runtime/bridges/hal/nfc.rs`: client of `android.hardware.nfc.INfc/default`. The interface is small: open with a
  callback, close, core initialised, factory reset, get configuration, power cycle, pre-discover, write, two logging
  calls, control granted
  ([AOSP](https://android.googlesource.com/platform/hardware/interfaces/+/refs/heads/main/nfc/aidl/android/hardware/nfc/INfc.aidl)).
  Never call factory reset. Everything else is NCI packets through `write` and the data callback.
- An NCI core: reset and initialise, discovery, ISO-DEP and tag protocols, a routing table that sends only our
  application identifiers to the host and leaves the eSE routes alone.
- `runtime/xnuhost/src/ikernel_host/nfc_link.rs`: one guest client at a time, bounded messages, HAL closed when the
  client, the session or xnuhost ends.

### 3.3 What a simulated applet may do

For development, a software card can run our own test applets with keys we generate:

- An NFC Forum Type 4 tag with an NDEF message (application `D2760000850101`, files `E103` and `E104`). Useful for real:
  share a link or a contact by tap.
- A loyalty exchange against our own test reader key and test pass type, to check the APDU flow without an issuer.

It must not claim to be a production Secure Element. Invented certificates would fail at Apple's servers, and genuine
ones would mean copying another device's identity. Both are out of scope.

### 3.4 Prototype

Not built. The APDU part is easy to write and proves little. The uncertain parts are Samsung's HAL with a second client
and NearField's run-time protocols, and both need the phone. Experiments 4 and 5 answer them first.

## 4. Contactless through Android

### 4.1 Passes and tags (a)

During takeover the NFC HAL, the Secure Element HAL, `keystore2` and `servicemanager` keep running. `com.android.nfc`,
which normally owns the NFC HAL, does not. **[P]** So the HAL is free for the bridge in section 3, without an Android
framework. Nothing more has to be kept running.

Return to One UI must find the HAL closed. Close it in xnuhost's normal exit and rely on the binder death notification
when xnuhost is killed. **[G]** that Samsung's HAL recovers from the second case; experiment 4 checks it.

### 4.2 The owner's cards in Google Wallet (b)

Google Wallet needs its own process, Play services, the framework's NFC service and Google's own checks of the phone.
None of them run during takeover. Two options were considered:

| Option | Verdict |
|---|---|
| Keep zygote, `system_server`, Play services and Wallet alive beside iOS | Rejected: memory is locked for iOS, two systems would compete for panel and input, and the return path assumes they are stopped |
| **Return to One UI with Google Wallet open** | Feasible with existing parts |

Design of "Pay with Android":

1. `userland/OneiOSApp` already has a card that returns to One UI through `/private/var/run/oneios/control.sock`
   (`runtime/xnuhost/src/ikernel_host/control_link.rs`). Add a second action with a fixed value, `after=wallet`. Never
   accept a package name or a command from the guest.
2. xnuhost writes `session/after-return` with that fixed word, then `session/return.request` as today.
3. The return script in the OneOS app restores One UI exactly as now. After `One UI restored in place`, and only when the
   owner has unlocked the phone, it deletes the note and opens Google Wallet by its launcher intent. A failure here must
   not affect the return.
4. The owner pays in Google's app, with Google's own screen and authorisation. OneiOS sees no card data and starts no
   payment.

Limits:

- A return took about 50 s on 2026-12-31, and storage unlocked after 27 s. **[P]** Use it before the queue, not at the till.
- Google says Wallet does not support rooted phones. If it refuses this one in One UI, this option ends there. Getting
  around Play Integrity or Knox is out of scope.
- The OneOS part is in the `app/` submodule and needs a change there.

Not built. On 2027-01-01 the owner decided against leaving iOS to pay: Wallet stays a passes app, and Apple Pay stays not
working. The change it would take, for the record:

- **Guest, `userland/wallet`**: one more row, "Pay with Android (Google Wallet)", with a confirmation, which writes the
  text `after=wallet` to `/private/var/run/oneios/return.request`. Check first that the Wallet app's sandbox may write
  there. **[G]** If not, put the row in the OneiOS app.
- **xnuhost, `control_link.rs`**: `take_request` already reads and removes `return.request`. When the text is exactly
  `after=wallet`, create `session/after-return` (mode 0600, same text) before `session/return.request`. Remove an old
  note at the start of every session.
- **`app/switcher/assets/return_to_oneui.sh`**, after its last line (`say "One UI restored in place ..."`): if the
  session's `after-return` is exactly `after=wallet`, delete it, then in a detached, time-limited child wait for the
  owner's unlock and start the launcher activity of the constant package `com.google.android.apps.walletnfcrel`.
  Ignore every error. Nothing before that line changes.

A pass whose issuer offers both formats needs none of this: keep it as a `.pkpass` in iOS.

## 5. Apple Pay: which steps need Apple's keys

| Step | What is used | Where the key comes from |
|---|---|---|
| Register the device | `passd` sends the Secure Element's identifier, its state, platform data and a **signature over that data**, with serial numbers **[P]** | A key in the chip, certified in manufacture |
| Pair Secure Enclave and Secure Element | Long-term public keys of each other, set at the factory ([Apple](https://support.apple.com/guide/security/secc1f57e189/web)) | Apple's production line |
| Check the card | Card details, device and account information go to the issuer, which decides ([Apple](https://support.apple.com/guide/security/sec0f005981a/web)) | Issuer policy |
| Provision | A Device Account Number, encrypted for the Secure Element so that Apple cannot read it; installed by management scripts through `seld` **[P]** for the scripts | Issuer or network, through a secure channel to that one chip |
| Attest card keys | The request has fields for attestations made by the chip's controlling authority domain **[P]** | A certificate installed in manufacture |
| Authorise a payment | The Secure Enclave sends the Secure Element signed approval, tied to a random value that the two share ([Apple](https://support.apple.com/guide/security/secc1f57e189/web)) | The factory pairing |
| Pay | The payment applet makes a one-time cryptogram with a key that the network or issuer also knows | Issuer or network, only in the applet |

A simulated chip can copy the shape of each message. It cannot have the contents:

- A private key made on our side has no certificate from Apple, so registration is refused at the first signature.
- Card keys are encrypted to a genuine chip. Without its private key they cannot be opened.
- No local patch changes this, because the checks are on Apple's, the network's and the issuer's servers.

The only remaining routes are forging attestations, extracting keys from a real device, or replaying its identity.
This project does none of them. That is the end of this line, not a lack of effort on the software side.

The Galaxy's own eSE does not help. It is a real certified chip, but its security domains belong to Samsung, its
partners and the card issuers. iOS cannot install Apple's applets in it, and Apple's servers do not know it.

## 6. Next experiments

Ranked by value for the cost. The owner is present for each. No card is added and no payment is made. Costs are rough.

| # | Experiment | Cost | Risk | Expected result |
|---|---|---|---|---|
| 1 | Boot with the fix. Open Wallet and Settings; pull the log | One boot | Low; `oneios-nfc-hide=0` undoes it | Prune line present, no `file a radar`, no Apple Pay offers, widget and mobile data as before |
| 2 | Add a signed sample `.pkpass` from Safari and from Files; close, restart, share by AirDrop, pull to refresh | Same boot | Low | `wrote pass` in the log; the pass and its barcode survive a restart |
| 3 | With the library of section 1.4: press "+", make a membership card, restart Wallet; then choose the sample `.pkpass` from Files. Also look for the create-pass action in Shortcuts | Same boot | Low; `oneios-wallet-add=0` undoes it | `oneios-wallet: add sheet: create=1 scan=1 files=1`; the editor opens and the card survives a restart. If it is refused, the log of `passd` says why |
| 4 | In One UI with NFC turned off, a root helper opens the NFC HAL, reads its configuration, closes it. Then turn NFC on. Repeat after killing the helper | Small tool, one session | Medium: NFC may need a restart of One UI. No firmware, no factory reset, no vendor settings | Open succeeds, and Android's NFC works afterwards |
| 5 | Guest test program that lists NearField's protocols and type encodings at run time; no service published | Small tool, same boot as 1 | Low | All protocols of section 2.2 are found, which makes level B possible |
| 6 | In One UI, check whether Google Wallet opens with a usable card on this phone. Do not pay | Minutes | None | Decides whether "Pay with Android" is worth building |
| 7 | "Pay with Android" (section 4.2). Dropped by the owner on 2027-01-01 | Medium, two repositories | Low to medium: it touches the return script | One UI returns as before, then Google Wallet opens after the unlock |
| 8 | Tag reading through `oneios-nfcd` and the HAL. Needs 4 and 5 | Large | Medium | An iOS app reads an NDEF tag; the return stays clean |
| 9 | Our own NDEF tag by host card emulation. Needs 8 | Medium | Medium | Another phone reads our link |
| 10 | Loyalty pass with our own test reader key, then a real reader. Needs 9 | Large | Medium | The test reader decrypts our test pass |

Stop after 2 if passes are all that is wanted: the rest is about the radio.
