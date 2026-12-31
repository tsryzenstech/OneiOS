# One headset shown as AirPods Max

`liboneios-headset.dylib` gives one Bluetooth headset, chosen by the owner on the phone, the AirPods Max look on
native iKernel (iPhone iOS 27). It is opt-in: a kit without the file, or a phone without the setting, behaves as before.

Status: built and host-tested, not yet run on a phone. iOS facts below were read in the 27.3 `24C69` binaries.

## What it does

| Process | Change, for the chosen headset only |
|---|---|
| `Preferences` | Two switches at the end of the headset's page in Settings > Bluetooth: Show as AirPods Max, Limit Volume |
| `SpringBoard` | `AVOutputDevice.modelID` answers `Device1,8202`, from which Control Center, the volume display and Now Playing take the symbol. Offers the noise control modes. Media volume is kept at or below a limit |
| `audioaccessoryd` | When the headset connects, posts the Dynamic Island banner iOS uses for AirPods, with the AirPods Max clip already in `BluetoothUIService.app`. Holds the control connection to a Picun headset |

The switch stores the address, the vendor and product numbers and the limit in
`/private/var/mobile/Library/Preferences/com.oneios.headset.plist` (mode 0600). The address is never logged. Turning the
switch off deletes the file. `MaximumVolume` (0.25 to 1, default 0.625) and `LeakProof` (default true) can be
edited in that file.

Another headset is not matched. A model string that is already Apple's is left alone. Each class, method and type is
checked first; one that differs leaves that part of iOS unchanged and logs one `oneios-headset:` line.

## What it does not do

- **bluetoothd is not modified.** iOS decides that a headset is an AirPods from its Bluetooth identity and then opens an
  AACP session. This headset has no AACP, so it keeps its own identity there. A2DP and HFP connect as before.
- **The AirPods page in Settings and the setup card are not shown.** Both are tied to AACP, Find My, firmware updates,
  warranty and iCloud. Showing them would publish a device that does not exist.
- **Route pickers drawn by other processes** can still show the ordinary headphones symbol.

## Noise control and leak proof

For a Picun headset the library offers Off, Transparency and Noise Cancellation in Control Center, and keeps the
headset's leak-proof mode on. Neither has been tried on a headset yet.

**Protocol.** Read from the JavaScript in Picun's Android app 4.8.7, for interoperability; nothing of the app is in this
repository. The headset has a GATT service of Picun's own. The app has no RFCOMM fallback, and this is not Jieli's
public control protocol.

| | |
|---|---|
| Service, notifications, writes | `0000ECD0`, `0000ECD1`, `0000ECD2`, each followed by `-22ED-CCDB-79C7-71482B33C801` |
| Frame | `FC FA`, data length, command, data, CRC-8/MAXIM of everything before it. No data means a question |
| `76`: noise control | mode, scene, level. Mode 0 off, 1 noise cancelling, 2 transparency. Set with scene and level 0, as the app does |
| `90`: leak proof | 0 off, 1 on, 2 vocal |
| Manufacturer data | `FF FF FF FF`, then the model number and the classic Bluetooth address in one of two layouts |

`headset_logic.c` can build only the questions for `76` and `90`, the three modes, and leak proof on. The same channel
has pairing, factory reset and other commands: do not add bytes that are not known. The app never asks model `0053`
about leak proof, so neither does the library. Picun's other family (manufacturer data `CXW`) has other frames and no
leak-proof command; it is recognized and left alone.

**Connection.** `audioaccessoryd` opens it, because that process may use Bluetooth LE and already watches the headset.
When the chosen headset connects for audio:

1. A scan of at most 10 seconds looks for the advertisement with the chosen address. Later connections skip it.
2. The library connects, finds the service and its characteristics, and turns notifications on.
3. It asks for both values. Only an answer makes the modes appear in Control Center or allows a command.
4. If leak proof is not on, it is switched on and asked for once more. Each later report that it is off does the same.

There is no polling. A failed connection is tried once more after 15 seconds, then left until the headset connects
again. If the headset refuses leak proof twice, the library waits for a later report: in the app, spatial sound, head
tracking and the equalizer exclude it. If something keeps switching it off, the answer comes later each time, up to
5 minutes.

SpringBoard and `audioaccessoryd` talk through the states of two Darwin notifications, `com.oneios.headset.state` and
`com.oneios.headset.request`.

To stop switching leak proof on, set `LeakProof` to false in the settings file, then use the Limit Volume switch once
(it makes the processes read the file) or start a new iOS session. To stop the whole control channel, turn Show as
AirPods Max off.

**Log lines** (`oneios-headset:`), in the order of a good connection:

```
control: headset heard on LE, Picun model NNNN
control: channel open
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
`audioaccessoryd` (its identifier is in bluetoothd's list, and the use case is given), and that an open Control Center
updates when the mode is changed on the headset.

## Sound that leaves the ear cups

Software on the phone cannot stop sound from physically leaving the headset. That depends on the pads, the fit and the
shell. What the headset's own leak-proof mode does to the sound is not known; the library only keeps it on.
What reduces it is playing more quietly: Limit Volume, on by default for the chosen headset, sets media volume back to
10 of 16 steps when anything raises it above that. Calls are not limited. **The effect on leakage has not been measured.**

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
