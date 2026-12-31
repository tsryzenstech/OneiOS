# One headset shown as AirPods Max

`liboneios-headset.dylib` gives one Bluetooth headset, chosen by the owner on the phone, the AirPods Max look on
native iKernel (iPhone iOS 27). It is opt-in: a kit without the file, or a phone without the setting, behaves as before.

Status: built and host-tested, not yet run on a phone. iOS facts below were read in the 27.3 `24C69` binaries.

## What it does

| Process | Change, for the chosen headset only |
|---|---|
| `Preferences` | Two switches at the end of the headset's page in Settings > Bluetooth: Show as AirPods Max, Limit Volume |
| `SpringBoard` | `AVOutputDevice.modelID` answers `Device1,8202`, from which Control Center, the volume display and Now Playing take the symbol. Media volume is kept at or below a limit |
| `audioaccessoryd` | When the headset connects, posts the Dynamic Island banner iOS uses for AirPods, with the AirPods Max clip already in `BluetoothUIService.app` |

The switch stores the address, the vendor and product numbers and the limit in
`/private/var/mobile/Library/Preferences/com.oneios.headset.plist` (mode 0600). The address is never logged. Turning the
switch off deletes the file. `MaximumVolume` (0.25 to 1, default 0.625) can be edited in that file.

Another headset is not matched. A model string that is already Apple's is left alone. Each class, method and type is
checked first; one that differs leaves that part of iOS unchanged and logs one `oneios-headset:` line.

## What it does not do

- **bluetoothd is not modified.** iOS decides that a headset is an AirPods from its Bluetooth identity and then opens an
  AACP session. This headset has no AACP, so it keeps its own identity there. A2DP and HFP connect as before.
- **The AirPods page in Settings and the setup card are not shown.** Both are tied to AACP, Find My, firmware updates,
  warranty and iCloud. Showing them would publish a device that does not exist.
- **Route pickers drawn by other processes** can still show the ordinary headphones symbol.

## Noise control

iOS lists a listening mode in Control Center only when the output device offers at least two. The library offers the
modes in `headset_protocols` (`headset_logic.c`) and that table is **empty**: no command of this headset is known, so no
noise control button is shown, and a set returns an error. The buttons on the headset keep working.

The headset's vendor number (`0x05D6`) suggests a Jieli chip [guess]. Jieli's public SDK has a control protocol with
noise cancelling, over SPP or GATT. No public document or open project was found that says this model uses it.
Never send bytes from another model: the same channel can carry firmware updates.

To get the commands, on an Android phone where the Picun app controls the headset:

1. Developer options: set Bluetooth HCI snoop log to Enabled (full, not filtered). Turn Bluetooth off and on.
2. Connect the headset and open the app. Wait 10 seconds. Do not start a firmware update.
3. Select noise cancelling, transparency, off, 10 seconds apart. Repeat the round three times. Write down the times.
4. Change the mode once with the headset's own button, for the notification it sends.
5. Take a bug report and extract `btsnoop_hci.log`. Turn the snoop log off.

The log contains addresses, names and possibly contacts: keep it private and out of this repository. In Wireshark, the
SDP answers name the RFCOMM channel and UUID, or the ATT writes name the GATT characteristic. A command counts as known
when the same bytes (apart from a counter and a checksum) follow the same button in all three rounds. Then add an entry
to `headset_protocols` and a transport for it; `setMode` in `headset.m` is where a command would be sent.

## Sound that leaves the ear cups

Software cannot stop sound from physically leaving the headset. That depends on the pads, the fit and the shell.
What reduces it is playing more quietly: Limit Volume, on by default for the chosen headset, sets media volume back to
10 of 16 steps when anything raises it above that. Calls are not limited. **The effect on leakage has not been measured.**

A cut of the bands that leak most is not included. The headset's audio is mixed and encoded in `audiomxd`, by
`BTAudioHALPlugin`; OneiOS's audio bridge never carries it. Code inserted there could stop all sound on the phone, and
iKernel keeps libraries out of that process.

## Tests

On a Mac. The second test runs `headset.m` against stand-in classes; it does not touch the Mac's Bluetooth or volume.

```sh
cd userland/headset
cc -std=c11 -Wall -Wextra -Werror headset_logic.c test_headset.c -o /tmp/test-headset && /tmp/test-headset
clang -std=gnu11 -Wall -Wextra -Wno-objc-property-no-attribute -Werror -fobjc-arc -framework Foundation \
    headset_logic.c test_headset_hooks.m -o /tmp/test-headset-hooks && /tmp/test-headset-hooks
```

Build and install: [building.md](../../docs/building.md#native-runtime-build-ikernel-and-phone-ikernel).
