# Galaxy S24 Ultra standalone image

A `system` image for the Galaxy S24 Ultra whose init starts iOS 27.3 (`24C69`) on the native iKernel engine, without
One UI. Written 2026-12-31 for the SM-S928B with One UI 9 (Android 17), build `S928BXXU6EZIF`.

**Status: the builder and its scripts are host-tested. No image has been built from a full `system`, and nothing has
been flashed or booted.** Section 7 separates what was tested from what was not.

The bootloader is the owner's part and is not covered here. The image only starts on a phone that accepts a modified
`system`. Its contents no longer match the hash tree that the stock `vbmeta_system` describes, so a changed `vbmeta` is
flashed with it (section 3).

## 1. Before you start

- **Everything on the phone is erased**, including the iOS data under `/data/local/tmp/oneios`. `phone ikernel backup`
  saves the runtime and the guest update files. It does not save photos, messages or iOS accounts.
- **There is no second system.** The phone has no slot b, so iOS replaces One UI. The way back is the full stock
  firmware in download mode (section 6). Download that firmware and check it before the first flash.
- **The image contains Samsung's files.** Its `.json` says `redistributable: false`. Keep it on your own machine and
  use it on the phone model and build it was made from.
- Samsung may permanently disable Knox features (Samsung Wallet, Secure Folder) on a phone that has run modified
  software. Returning to stock does not undo that.

## 2. The base: the phone's own `system`

| | Phone's own One UI `system`, stripped | TrebleDroid or AOSP GSI |
|---|---|---|
| Drivers | Every S24 Ultra result so far was obtained with this `system` beside this `vendor` | Not tried on this phone |
| Vendor interface | Matches | Vendor API 34 under an Android 17 system needs the 34.0 policy mapping and the VNDK 34 APEX |
| Charging while off | Samsung's `lpm` and its pictures are in it | No `lpm` |
| `system_ext`, `product` | Stay as they are | Built for Samsung's `system`. Would have to be hidden |
| Root for the service and adb | `user` build: the builder adds the `su` domain | Present in userdebug builds |
| Download | None: read from the phone or from the stock firmware | Several GB from a third party |
| Can be shared | No | Yes |

The first column wins because the goal is the same drivers, not a redistributable image. Only the logical partition
`system` changes. `vendor`, `product`, `system_ext`, `odm`, the kernel and its modules stay stock.

The generic Treble transform cannot be used here. It comments out `class_start main` and `late_start`, which start the
modem, the DSPs, `cnss-daemon` and the thermal engine on this phone.

## 3. What stood in the way

| Item | Finding on this phone | What the image does |
|---|---|---|
| Slots | None. One `system` in a dynamic `super` | Replaces `system`. `phone gsi flash` asks for `--allow-slot-a`. `phone gsi recover --slot none` |
| Flashing | Download mode writes whole partitions, so it can write `super` but not `system` | `build gsi super` puts the image into a copy of the stock `super`. With fastbootd, `system` alone is enough |
| Verified boot | The fstab mounts `/system` with `avb=vbmeta_system`, and the flags of the stock `vbmeta` are 0. Init would put the stock hash tree over the new `system` and fail to mount it, also on a phone that accepts modified images (the flags and fstab were read from the phone, the rest is Android's documented behaviour) | `vbmeta` is flashed too, with verification off: `phone gsi flash --vbmeta IMG --disable-verity`, or `build gsi vbmeta` for download mode |
| File system | Stock `system` is EROFS. The fstab also lists ext4 for `/system` | Written as ext4 with the owners, modes, labels and capabilities of the stock image |
| Encryption | `/data/local` needs only the device key, which init and vold set up without a framework | Nothing extra. iOS starts from `late_start`, after `/data` is mounted |
| SELinux | `user` build: `su` exists as a type with no permissions | Makes `su` permissive, lets init and adbd enter it, lets other domains answer it. The policy's checksum changes, so init compiles it on the phone |
| Radio, DSPs, Wi-Fi, sensors, camera, codec, haptics, Bluetooth HALs | In `vendor` and `odm`, classes `hal`, `core`, `main` and `late_start` | All kept. `sys.boot_completed` is set by the service, as several vendor scripts wait for it |
| Display | The vendor composer would hold the panel | Stopped whenever it starts, and SurfaceFlinger is left out |
| Wi-Fi supplicant | `wificond` would compete with iOS for it | Stopped whenever it starts |
| USB and adb | `/product` sets `persist.sys.usb.config=sec_charging`, which wins over `system`. Samsung's rules for it wait for `sys.boot_completed` and include an MTP function that the framework prepares | Selects USB for adb alone at boot, before and without the service |
| Services that restart the phone | `bootchecker` waits for a framework. `lmkd` and `perfmond` are critical services | Left out |
| Audio volume | No AudioService sets it | `oneios-audio` already sets the volume range itself when none is there |
| Calls and data | The modem link only starts when `system_server` and the phone app are gone | Satisfied: neither exists |
| Preparing iOS | No Android UI | Over USB: `phone gsi stage`. The service waits with adb up until iOS is there |
| Charging while off | Samsung's `lpm`, started by `on charger` | Untouched. iOS does not start in charger mode |
| Heat | No One UI to return to | Section 5 |
| Updating | No OneiOS app | `phone gsi stage` for the runtime, a new image for `system` |
| iOS does not start | No One UI to fall back to | Section 5 |

## 4. Build and flash

### Files to supply

| File | Source | Size | Needed for |
|---|---|---|---|
| `system.img` | Read from the phone (below) | 8.7 GB | Building with fastbootd |
| `SM-S928B_4_20260920035540_tjiwm69uku_fac.zip` or the same build for your region | Samsung's firmware service, for `S928BXXU6EZIF`. **A download the owner has to approve** | Not measured. Expect well over 10 GB | Way back, and `super.img` for download mode |
| `vbmeta.img` | Read from the phone (below), or `vbmeta.img.lz4` in the same firmware's `AP` file | 128 KB | Both ways of flashing |
| iOS 27.3 `24C69` for iPhone18,2: OS, SystemOS, device tree, manifest | Apple, through `image fetch` (below). **A download the owner has to approve** | 11.88 GB | Preparing iOS |
| iKernel runtime | `oneios-tool build ikernel rust gpu guest` and `build runtime`, or a release package | About 0.5 GB | iOS |
| `~/.android/adbkey.pub` | Made by adb on your computer | Under 1 KB | Access to the phone. There is no dialog to accept a key later |
| e2fsprogs (`mke2fs`, `debugfs`, `e2fsck`) | `brew install e2fsprogs` on a Mac, the `e2fsprogs` package on Linux | Small | Building |
| `lz4` | `brew install lz4` or the `lz4` package | Small | Download mode only |

Allow 25 GB of free space for the build, and about 40 GB more when you also make a `super` image. If the build reports
names that differ only in case, use a case-sensitive volume.

### Build

```sh
export ANDROID_SERIAL=SERIAL
T=tools/oneios-tool/target/release/oneios-tool
umask 077
mkdir -p inputs/s24u out/private out/s24u

# 1. Save what is on the phone now, with iOS stopped.
$T phone ikernel backup --out out/private/before-standalone

# 2. The base, read only, from the phone.
adb exec-out "su -c 'dd if=/dev/block/mapper/system bs=4M 2>/dev/null'" > inputs/s24u/system.img
adb exec-out "su -c 'dd if=/dev/block/by-name/vbmeta bs=4096 2>/dev/null'" > inputs/s24u/vbmeta.img

# 3. iOS 27.3's files from Apple (11.88 GB).
$T image fetch profiles/ios-27.3-iPhone18,2.toml inputs/24C69 --only os,systemos,devicetree,buildmanifest

# 4. The image, with a runtime inside.
$T build gsi image --device s24u \
  --base inputs/s24u/system.img \
  --stage-runtime out/stage/runtime \
  --adb-key ~/.android/adbkey.pub \
  --out out/s24u/system.img
```

`system.img` must be 8,675,188,736 bytes on this build. The builder also takes a stock `super.img` as `--base`. It
refuses other models, other Android versions, a private key, Apple files in the runtime, and an image larger than the
partition. Next to the image it writes `.sha256`, `.json` and the changed SELinux policy (`.plat_sepolicy.cil`).

**Check the policy before you flash.** Init compiles it at boot, and a policy it cannot compile means no boot. In One
UI, with the image not flashed yet:

```sh
adb push out/s24u/system.img.plat_sepolicy.cil /data/local/tmp/plat.cil
adb shell "su -c 'secilc /data/local/tmp/plat.cil -m -M true -G -N -c 33 \
  /system/etc/selinux/mapping/34.0.cil /system/etc/selinux/mapping/34.0.compat.cil \
  /system_ext/etc/selinux/system_ext_sepolicy.cil /system_ext/etc/selinux/mapping/34.0.cil \
  /system_ext/etc/selinux/mapping/34.0.compat.cil \
  /product/etc/selinux/product_sepolicy.cil /product/etc/selinux/mapping/34.0.cil \
  /vendor/etc/selinux/plat_pub_versioned.cil /vendor/etc/selinux/vendor_sepolicy.cil \
  -o /data/local/tmp/policy.bin -f /dev/null; echo rc=\$?; rm -f /data/local/tmp/plat.cil /data/local/tmp/policy.bin'"
```

`rc=0` is needed. The options are the ones Android's init uses, written from knowledge of its source and not run here.
The builder refuses a base whose policy lacks a type, class or permission of the added rules.
33 is the phone's `/sys/fs/selinux/policyvers`, 34.0 its `/vendor/etc/selinux/plat_sepolicy_vers.txt`.

### Flash with fastbootd

Whether this phone's recovery offers fastbootd is unknown. If `fastboot getvar is-userspace` answers `yes`:

```sh
$T phone gsi flash --image out/s24u/system.img \
  --vbmeta inputs/s24u/vbmeta.img --disable-verity --allow-slot-a --dry-run
$T phone gsi flash --image out/s24u/system.img \
  --vbmeta inputs/s24u/vbmeta.img --disable-verity --allow-slot-a
```

### Flash in download mode

Unpack `super.img.lz4` from the `AP_...tar.md5` of the stock firmware of the **same build**, then:

```sh
lz4 -d super.img.lz4 inputs/s24u/super.img
$T build gsi super --base inputs/s24u/super.img --image out/s24u/system.img --out out/s24u/super.img
$T build gsi vbmeta --base inputs/s24u/vbmeta.img --out out/s24u/vbmeta.img
lz4 -B6 --content-size out/s24u/super.img out/s24u/super.img.lz4
lz4 -B6 --content-size out/s24u/vbmeta.img out/s24u/vbmeta.img.lz4
COPYFILE_DISABLE=1 tar --format ustar -C out/s24u -cf out/s24u/AP_oneios.tar super.img.lz4 vbmeta.img.lz4
```

`build gsi super` leaves the partition table and every other partition as they are. Load `AP_oneios.tar` in Odin's AP
field with auto reboot off. The tar holds only `super` and `vbmeta`, so nothing else is written. A tar member
must stay below 8 GiB. Whether Odin and the phone accept these files is untested.

### First start

1. Erase the data partition from the recovery. The old contents cannot be read by the new system.
2. Start the phone with USB connected. Init sets up `/data`, and the service waits because iOS is not there yet. The
   screen stays dark or on the boot logo.
3. `adb devices -l` shows the phone. `adb shell id` must say `uid=0`.
4. Prepare iOS and start it:

```sh
$T phone gsi stage --runtime out/stage/runtime --profile 24C69 --firmware inputs/24C69
$T phone gsi service start
$T phone log --save out/private/standalone-xnuhost.log
```

With the files of step 3 the phone should need no download. If the device tree is missing from `inputs/24C69`, the phone
fetches it from Apple, and it has no network before iOS runs.
The App Store services also need the SAPD kit in `/data/local/tmp/oneios/sapd-kit`.

## 5. While it runs

The service (`oneios_treble`, script `scripts/treble/oneios-s24u-init.sh`) reads the battery every 5 seconds.

| Situation | What happens |
|---|---|
| First 40 seconds of every start of iOS | CPU limited to 62 %, as after the switch from One UI. `standalone-boot-pace=0` turns this off |
| Battery 50, 52, 55 C | CPU limited to 80, 60, 60 %, as in a One UI session |
| Case 45, 47, 50 C | CPU limited to 80, 65, 50 %, as in a One UI session |
| Battery 55 C | iOS is stopped. It starts again once the battery is below 42 C |
| Battery 60 C with iOS stopped | The phone powers off |
| Battery at 0 % while discharging | iOS is stopped and the phone powers off |
| iOS restarts or crashes after a good start | It is started again, up to 16 times per boot |
| Three failed starts in a row, also across restarts of the phone | The runtime inside the image is tried once. If that fails too, iOS stays off and adb stays up until `phone gsi service start` |
| iOS was killed | What it left is cleared before anything else: a lit flash LED, the hotspot's password file, its firewall rules and forwarding |
| Samsung's camera library left a CPU ceiling | Lifted, unless a heat limit is active |
| iOS is shut down or asks to end | The phone powers off. With `standalone-end=stay` in `xnuhost.conf` it stays on with adb |
| iOS is off for any reason | The battery is still watched: power off at 60 C or when it is empty |
| Volume Down held during the start | iOS is not started. adb stays up |

xnuhost's own safeguard at 55 C and its 60 % limit are unchanged, and so are the kernel's and Qualcomm's thermal limits.

- Logs: `/data/local/tmp/oneios/logs/standalone.log` (`phone log --file standalone`), and
  `treble-init.log` and `xnuhost.log` beside it.
- `phone gsi service status`, `start` and `stop` control the service. `stop` ends iOS without letting it save first.
- `phone gsi recover --slot none` stops iOS as soon as adb answers.
- `standalone-runtime=system` in `xnuhost.conf` always uses the runtime inside the image.
- Both `standalone-` settings are read by the service. xnuhost logs them as unknown keys and ignores them.

**Updating.** Runtime: `phone gsi stage --runtime DIR` with iOS stopped. `system`: build and flash again, which does not
need `/data` erased. Samsung firmware: go back to stock, update, dump the new `system`, and build again. Never combine
an image with the `vendor` of another build.

## 6. Back to stock

1. Save what you need over adb. Going back erases the phone again.
2. Hold both volume keys while connecting USB with the phone off, and confirm download mode.
3. Flash the complete stock firmware (BL, AP, CP, CSC) of the same or a newer build with Odin. Use `CSC`, not
   `HOME_CSC`, so that the data partition is erased.
4. One UI starts as on a new phone. Installing the OneiOS app and iOS again gives the dual system back.

Download mode does not depend on `system`, so a bad image does not block it. Step 3 needs Windows or a compatible tool.

## 7. Tested and not tested

| Part | State | Evidence |
|---|---|---|
| Reading One UI's EROFS | Tested on this phone's `odm`, `system_dlkm` and `system_ext` | Paths, owners, modes, labels and SHA-256 of all 1,163 files equal to the phone |
| Reading the `super` partition table | Tested on this phone's | Sizes match the phone |
| Replacing a partition in `super` | Host test, made-up image | `cargo test -p oneios-gsi superimg` |
| Turning verification off in `vbmeta` | Host test, and a copy of this phone's `vbmeta` | One byte differs (flags 0 to 3) |
| Writing ext4 with owners and labels | Host test, and this phone's `system_ext` (1,106 paths) | Read back with `debugfs`, `e2fsck` clean |
| Whole build | Host test, small made-up `system` | `cargo test -p oneios-gsi s24u` |
| Changes to `init.rc` and the policy | Applied to copies of this phone's files, result read | Only the intended lines differ |
| The policy compiles | **Not tested** | Command in section 4 |
| Service script: heat, empty battery, restarts, failures, a start that crashes the phone, Volume Down | Host test on a fake phone. Syntax checked by the phone's own shell | `cargo test -p oneios-gsi s24u` |
| Drivers without Android's framework | Seen in One UI sessions of 2026-12-31, where the framework is stopped | Display, touch, Wi-Fi, modem link, sensors, GNSS, Bluetooth, camera, codec and haptics logged as up |
| Drivers when the framework never ran | **Not tested** | Most likely to differ: Wi-Fi chip start, display setup without a composer, audio volume, SIM slot choice |
| adb over USB without the framework | **Not tested** | The `adb` rule in this phone's `init.qcom.usb.rc` needs no framework property |
| Mounting the ext4 `system` with verification off | **Not tested** | |
| adb as root with the added policy | **Not tested** | |
| Samsung's kernel letting `/data` binaries run as root | **Not tested** without KernelSU | If it refuses, set `standalone-runtime=system` |
| Building a full image, flashing, booting, charging while off | **Not tested** | |
| Stock restore after this image | **Not tested** | |

## 8. First boot checks

In this order, each with what to read:

1. `adb shell id` gives `uid=0` and `context=u:r:su:s0`: the policy compiled and adb has root.
2. `adb shell getprop init.svc.oneios_treble` gives `running`. The service also runs while iOS is off.
3. `standalone.log` has `start (manual 0`, then the reason for waiting. After staging: `starting iOS (--inner`.
4. `xnuhost.log` has the first committed scanout and `sapd` ready. `no mount namespace of its own` in
   `standalone.log` means that the App Store services are off.
5. Power off, connect the charger: Samsung's charging screen appears and the phone does not start iOS.
6. Only then use it normally. Watch the `CPU cap` lines in `standalone.log` during the first long session.
