# One headset shown as AirPods Max

`liboneios-headset.dylib` gives one Bluetooth headset the AirPods Max look on native iKernel (iPhone iOS 27). A Picun
headset gets it by itself when it connects; any other one is chosen by the owner in Settings. The file is opt-in: a kit
without it behaves as before.

Status: built and host-tested. On a phone (2026-12-31, `24C69`) the library loaded in its three processes, the hooks and
the switch went in and the connection watch started, but the headset never connected in a saved log: everything after a
connection has only met the stand-in of the tests. iOS facts below were read in the 27.3 `24C69` binaries.

## What it does

| Process | Change, for the chosen headset only |
|---|---|
| `Preferences` | Two switches at the end of the headset's page in Settings > Bluetooth: Show as AirPods Max, Limit Volume |
| `SpringBoard` | `AVOutputDevice.modelID` answers `Device1,8202`, from which Control Center, the volume display and Now Playing take the symbol. Offers the noise control modes. Media volume is kept at or below a limit |
| `audioaccessoryd` | Recognizes a Picun headset. When the headset connects, posts the Dynamic Island banner iOS uses for AirPods, with the AirPods Max clip already in `BluetoothUIService.app` and the headset's own name. Holds the control connection to a Picun headset and gives iOS its charge |

**Recognized by itself.** While no headset is chosen, a headset that connects is taken for a Picun one

- at once, when its name begins with `Picun`;
- otherwise, when it has the numbers of Picun's chip maker (`05D6:000A`, shared with other brands), only after its LE
  packet names its own Bluetooth address and it has Picun's control service, or the packet is of Picun's `CXW` family.

It is then stored as if it had been chosen in Settings, but without the volume limit, and stays chosen. Another headset
of the same chip maker costs two scans of 10 seconds per connection and is left alone. AirPods, Beats and headsets with
other numbers are never looked at. One headset is chosen at a time.

**Settings file**, `/private/var/mobile/Library/Preferences/com.oneios.headset.plist` (mode 0600; the address is never
logged):

| Key | Meaning |
|---|---|
| `Address`, `VendorID`, `ProductID` | The chosen headset. Written by the switch or the recognition |
| `Protocol` | `picun`: use these commands whatever the numbers are |
| `Automatic` | false: recognize nothing, as before (default true) |
| `Excluded` | Addresses never chosen by themselves. Turning the switch off adds the headset; turning it on removes it |
| `LimitVolume`, `MaximumVolume` | The limit (on when chosen in Settings) and its height, 0.25 to 1, default 0.625 |
| `LeakProof` | false: leave the headset's leak-proof mode alone (default true) |

Another headset is not matched. A model string that is already Apple's is left alone. Each class, method and type is
checked first; one that differs leaves that part of iOS unchanged and logs one `oneios-headset:` line.

## What it does not do

- **bluetoothd is not modified.** iOS decides that a headset is an AirPods from its Bluetooth identity and then opens an
  AACP session. This headset has no AACP, so it keeps its own identity there. A2DP and HFP connect as before.
- **The AirPods page in Settings and the setup card are not shown.** Both are tied to AACP, Find My, firmware updates,
  warranty and iCloud. Showing them would publish a device that does not exist.
- **Route pickers drawn by other processes** can still show the ordinary headphones symbol.

## Noise control and leak proof

For a Picun headset the library offers Off, Transparency and Noise Cancellation in Control Center, keeps the
headset's leak-proof mode on and shows its charge in the Batteries widget. None has been tried on a headset yet.

**Protocol.** Read from the JavaScript in Picun's Android app 4.8.7, for interoperability; nothing of the app is in this
repository. The headset has a GATT service of Picun's own. The app has no RFCOMM fallback, and this is not Jieli's
public control protocol.

| | |
|---|---|
| Service, notifications, writes | `0000ECD0`, `0000ECD1`, `0000ECD2`, each followed by `-22ED-CCDB-79C7-71482B33C801` |
| Frame | `FC FA`, data length, command, data, CRC-8/MAXIM of everything before it. No data means a question |
| `76`: noise control | mode, scene, level. Mode 0 off, 1 noise cancelling, 2 transparency. Set with scene and level 0, as the app does |
| `90`: leak proof | 0 off, 1 on, 2 vocal |
| `74`: battery (only asked) | left side there, left percent, right side there, right percent; 0 and 255 are no value |
| Manufacturer data | `FF FF FF FF`, then the model number and the classic Bluetooth address in one of two layouts |

`headset_logic.c` can build only the questions for `76`, `90` and `74`, the three modes, and leak proof on. The same
channel has pairing, factory reset and other commands: do not add bytes that are not known. The app never asks model
`0053` about leak proof, so neither does the library. Picun's other family (manufacturer data `CXW`) has other frames and
no leak-proof command; it is recognized, gets the look and no commands.

**Connection.** The phone's Bluetooth controller belongs to iOS's own `bluetoothd` while iOS runs, so the headset is
paired with iOS and both its sound and this channel are in that one stack; One UI has neither then. `audioaccessoryd`
opens the channel, because that process may use Bluetooth LE and already watches the headset. When it connects for audio:

1. A scan of at most 10 seconds looks for the advertisement with the chosen address. Later connections skip it.
2. The library connects, finds the service and its characteristics, and turns notifications on.
3. It asks for the values. Only an answer makes the modes appear in Control Center or allows a command.
4. If leak proof is not on, it is switched on and asked for once more. Each later report that it is off does the same,
   and it is asked for again after every change of the noise mode, also one made on the headset.

This happens on every connection, also after the headset, Bluetooth or iOS was restarted. A failure is tried again after
5, 15, 45, 120 and 300 seconds, then left until the headset connects or Bluetooth is switched on again. While the channel
is open, one timer asks for the charge and leak proof every 10 minutes. If the headset refuses leak proof twice, the
library waits for a later report: in the app, spatial sound, head tracking and the equalizer exclude it. If something
keeps switching it off, the answer comes later each time, up to 5 minutes.

**Battery.** The charge becomes a power source of the kind `audioaccessoryd` makes for AirPods, with the headset's name.
It is withdrawn when the headset goes away, and not made when iOS has the charge from the hands-free profile.

SpringBoard and `audioaccessoryd` talk through the states of two Darwin notifications, `com.oneios.headset.state` and
`com.oneios.headset.request`.

To stop switching leak proof on, set `LeakProof` to false in the settings file, then use the Limit Volume switch once
(it makes the processes read the file) or start a new iOS session. To stop the whole control channel, turn Show as
AirPods Max off.

**Log lines** (`oneios-headset:`), in the order of a good connection:

```
a Picun headset, known by its name: shown as AirPods Max from now on    (only the first time)
connection banner shown
control: headset heard on LE, Picun model NNNN
control: channel open
battery NN% given to iOS (error 0)
control: noise control is offered; the headset is in mode N      (1 off, 2 noise cancelling, 4 transparency)
control: leak proof is off (value 0); switching it on            (only when it was off)
control: leak proof is on (value 1)
listening mode 2 passed on                                       (SpringBoard, after a tap in Control Center)
control: noise mode 2 asked for: sent
```

`no protocol is known for this headset` means the vendor and product numbers are not in `headset_protocols`. After
`the headset was not heard on LE`, look for `is NOT in the allowed CBCentralSession list` from bluetoothd, which would
mean that iOS refused the scan.

**Not verified:** that the headset advertises over LE while it plays audio, that bluetoothd accepts the scan from
`audioaccessoryd` (its identifier is in bluetoothd's list, and the use case is given), that an open Control Center
updates when the mode is changed on the headset, and that the Batteries widget takes the power source.

## Sound that leaves the ear cups

Software on the phone cannot stop sound from physically leaving the headset. That depends on the pads, the fit and the
shell. What the headset's own leak-proof mode does to the sound is not known; the library only keeps it on.
What reduces it is playing more quietly: Limit Volume, on by default for a headset chosen in Settings and off for one that
was recognized, sets media volume back to 10 of 16 steps when anything raises it above that. Calls are not limited.
**The effect on leakage has not been measured.**

A cut of the bands that leak most is not included. The headset's audio is mixed and encoded in `audiomxd`, by
`BTAudioHALPlugin`; OneiOS's audio bridge never carries it. Code inserted there could stop all sound on the phone, and
iKernel keeps libraries out of that process.

## Tests

On a Mac. The second test runs `headset.m` against stand-in classes; it does not touch the Mac's Bluetooth or volume.
They cover the frames, the advertisements, and whole connections with a stand-in headset.

```sh
cd userland/headset
cc -std=c11 -Wall -Wextra -Werror headset_logic.c test_headset.c -o /tmp/test-headset && /tmp/test-headset
clang -std=gnu11 -Wall -Wextra -Wno-objc-property-no-attribute -Werror -fobjc-arc -framework Foundation \
    headset_logic.c test_headset_hooks.m -o /tmp/test-headset-hooks && /tmp/test-headset-hooks
```

Build and install: [building.md](../../docs/building.md#native-runtime-build-ikernel-and-phone-ikernel).
