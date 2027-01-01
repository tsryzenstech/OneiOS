# Ultra Dynamic Island for iKernel

The SpringBoard dylib aligns the idle Island with the Samsung Ultra front camera. The constructor requires
the SpringBoard bundle identifier and a supported `ONEIOS_ULTRA_MODEL` (`SM-S928*`, `SM-S938*` or
`SM-S948*`). The 480 × 1040 pt portrait profile models a 23 pt lens at y=6.7 pt. The 440 pt and
360 pt tiers scale the lens. S26 Ultra uses the same family profile pending a phone measurement.

## SpringBoard layout

On [S24 Ultra boot 39](../../docs/port-handoff/island-boot39.md), both 24B156 aperture windows existed
before the main-queue hook installed. All 32 settings reloads found zero views. Startup now checks the
connected scenes for `SBSystemApertureWindow` and the capture shim's `SBSystemApertureViewController`
child. A window visibility notification handles later windows. Settings changes repeat discovery only
if there are no tracked controllers.

The controller owns `_magiciansCurtainView` and `_highLevelMagiciansCurtainView`. They can live in
different windows. The primary container can be absent or replaced. Type-checked lookups in
`ultra_island_targets.h` resolve each independently. The tweak applies the settings after host layout
and after `_handleCurtainUpdatesFromPreferences:`, which also runs during SpringBoard preference
updates that do not resize the window. It tracks stock frame, bounds and center assignments.
A former primary returns to stock when it becomes a secondary.

SpringBoard owns each view's alpha. Off uses a transparent mask on each idle cover and primary so
SpringBoard can read back the opacity it requested. Repeated updates reuse the mask. Leaving Off,
showing a privacy indicator or expanding an activity removes only the tweak's own mask. A preexisting
UIKit or Core Animation mask takes precedence. In that case the view may remain visible and the tweak
withholds the Off acknowledgement. The tweak leaves windows, indicator portals and gestures alone.

The stack's element descriptions determine whether an activity is visible. The indicator container
description takes priority and keeps stock presentation even with `hideActive`. Before the first stack
update, a current or outgoing element keeps stock presentation. A dismissed element still retained
by SpringBoard cannot keep the Island expanded after an idle update.

## Home Screen grid

V54 guest preparation can use this library for Home Screen layout alone on
SM-S928. `ONEIOS_HOME_GRID_ONLY=1` leaves the Island hooks and preference
listener inactive. `ONEIOS_HOME_GRID=1` enables the grid correction on a
480 × 1040 point portrait screen. The helper checks the layout methods and
their type encodings before use. Only centered, four-column root pages with
six or seven rows, a 440 or 480 point page and a 98–103 point column pitch qualify. The target is
114 points between centers, with the space taken equally from the edges.
Icon sizes and vertical positions stay as supplied by SpringBoard. The
Dock, folders, App Library and other panel sizes keep their own metrics.
The tweak never rewrites the saved icon arrangement.

On SM-S928B, 24C69, the 440 point page was centered inside a 480 point
screen. Using only screen width for the page check left 165 pixels before
the first 204 pixel icon. The next boot logged `480x1040 grid 4x6 pitch
100.67 -> 114.00 side inset 35.00 -> 15.00`. During the first layout
the list can have zero width and no window. The helper waits for usable
metrics and uses the primary screen when the list is detached.

To disable automatic layout at the next switch, run
`oneios-tool phone conf set ikernel-home-grid=0`. Restore automatic selection
with `oneios-tool phone conf unset ikernel-home-grid`. The automatic update
leaves a manually installed library in place.

## Volume slider

SpringBoard shows the volume slider at the left edge, beside an iPhone's volume keys. The S24 Ultra has its keys on the
right. On `SM-S928*` the library overrides two methods on `SBElasticVolumeViewController` alone, after checking their
type encodings, also with `ONEIOS_HOME_GRID_ONLY=1`:

- `positionsAtTrailingEdgeForInterfaceOrientation:` answers YES in portrait. SpringBoard's own layout then puts the slider
  10 points from the right edge and slides it in from there. In landscape it lies along the top edge, where the same
  answer would mean the bottom, so the stock one stays. The base class and other elastic sliders are untouched.
- `majorAxisCenterWithButtons:forInterfaceOrientation:bounds:` answers 27.3% of the height, 284 points of 1040. One UI's
  overlay for the phone puts the side key's center at 1330 of 3120 pixels. The volume keys are taken to be 24 mm above
  it. That distance is an estimate, not a measurement.

SpringBoard logs `oneios-volume: SpringBoard slider adapter installed`, then once
`oneios-volume: slider at the right edge of 480x1040, center A -> B`. With an unknown class or signature it logs `stock
slider retained` and changes nothing. `oneios-tool phone conf set ikernel-volume-right=0` keeps the slider at the left
from the next switch (`ONEIOS_VOLUME_RIGHT=0` in the SpringBoard job). `ikernel-home-grid=0` no longer removes the
library on this phone as long as the slider needs it. The key-press bulge SpringBoard draws at the screen's edge comes
from the iPhone's button positions and is not moved. **Host-tested, not booted.**

## Screen corners

An iPhone's screen has round corners of 62 points. The S24 Ultra's is a rectangle. `ScreenCorners.m` fits iOS to it.
All of this was read in 24C69.

**The source.** SpringBoard takes the display's radius from SpringBoardHome's `SBHDisplayCornerRadiusForScreenType` and
`SBHDisplayCornerMetricsForScreenType`, a constant table by screen type: 62 for 480 × 1040 points, whatever MobileGestalt
says. It writes that 62 into its own and every app's device context, where `-[UIScreen _displayCornerRadius]` reads it
before MobileGestalt, into the scene settings of each app, of the keyboard (`SBInputUISceneController`) and of the system
windows, and uses it in the app switcher and the cover sheet. So the registry's 2 never got further than the few callers
of `SBFEffectiveDisplayCornerRadius`, and the adapter before this one, which lowered an app's 62 to UIScreen's 62, did
nothing: its `app scenes` line is in none of the phone's logs.

The library replaces both functions through a `__DATA,__interpose` section, which dyld also applies to the shared cache,
and lowers the answer to MobileGestalt's `DeviceCornerRadius`, the radius ikernel puts in the registry
(`ikernel-corner-radius`, 2 on `SM-S928*`). Five methods that pass the answer on are wrapped too:
`-[UISMutableDeviceContext setDeviceInfoValue:forKey:]` (that key only), `-[SBFluidSwitcherViewController
displayCornerRadii]`, `-[SBCoverSheetSlidingViewController _displayCornerMetrics]`,
`-[SBDeviceApplicationSceneViewController _displayCornerRadii]` and `-[BSCornerRadiusConfiguration
sbh_initWithCornerMetrics:]` (only a corner that equals the display's). They find nothing to do when the interposing
works, and do the same work when it does not. The Dock's shape is computed inside SpringBoardHome, which calls its own table
directly, so the Dock keeps its stock radius.

**Why 2 and not 0.** SpringBoard and UIKit read 0 as a phone with a home button: `isRoundCornerPhone`, the switcher's card
corners, the Home Screen's page layout and the choice of a screen type all compare with 0. 2 points is also what One UI
gives the panel.

**Cards.** With a square display the switcher would move square cards. On a square panel (1 to 5 points):

- `-[SBDeckSwitcherModifier _unscaledCardCornerRadius]` keeps the iPhone's 62, so the app switcher's cards look as before.
- The home gesture, going home and the zoom from the Home Screen give a card 0 at full size and 62 from 92% down, linear in
  between (`ultra_card_corner`). Both ends of an animation are 0 at the screen's edges, so nothing jumps as it ends.
- A full screen app, a swipe between apps and the end of the zoom out of the switcher give 0. SpringBoard then sets no corner
  mask on the app's view, the path of a home button phone. By reading, an app at rest
  loses one offscreen pass per composited frame. That is not measured.

These methods run where SpringBoard already asks for a radius. The library adds no timer and no work per frame of its own.

**Keyboard.** The keyboard is drawn by `/Applications/InputUI.app/InputUI`, not by SpringBoard or the app. ikernel loads the
library there too (`wants_ultra_island_dylib`), for one hook:
`-[UIKBBackdropView _updateCornerRadiiIfNecessaryWithTopRadius:useDeviceCorners:]`. It is the only code in UIKit that gives the docked
tray its corners. That emoji, dictation and a third-party keyboard lie on the same tray is a conclusion from that,
not seen. UIKit gives it 27 points at the top and the scene's radius at the bottom. Docked, it now
gets 0 at all four corners. The floating and the minimized keyboard pass `NO` for device corners and stay round, and so does the
background of a lone shortcut bar. An app that draws the keyboard in its own process does not have the library: its bottom corners
get 2 from the scene, its top corners stay at 27.

**The Dynamic Island** stays round. Its largest corner is the display's radius less its distance from the screen's edge
(`-[SBUISystemApertureLayoutMetrics maximumContinuousCornerRadius]`, 62 - 14 on an iPhone). With the panel's 2 that is -12, and
both the covers over the camera and the expanded island came out as rectangles. Its edge margin is the difference of the same two radii, so the
library gives the island alone the iPhone's 62 for all of them: that method, `displayCornerRadiusIgnoringZoom` beside it, and
the radius in the layout context (`-[SBSAPlatformMetricsContextMutator setDisplayCornerRadius:]`). The screen, apps and
keyboard keep the panel's.

**Side effects of a small radius** (the callers that do arithmetic with it in SpringBoard, UIKit and 37 other UI frameworks). Spotlight's field keeps its lower limit of 8 points. The
wallpaper gallery's cards get the display's 2 points and so look square.

**The add button** of the Home Screen's editor computes its radius as the display's less 24, without a lower limit. The library
gives it the stock shape when that is negative.

Every method is checked for class, selector and all types first. A mismatch logs `oneios-corners: stock -[...] retained` and
changes nothing. SpringBoard logs `oneios-corners: SpringBoard corner adapter installed (table=1 sources=5/5 cards=9/9 island=3/3)`, then
`oneios-corners: display corners 62.0 -> 2.0 (table)`. Another word in the parentheses (`device context`, `switcher`, `scene`,
`cover sheet`, `app view`) means that dyld did not interpose and the method did it. InputUI logs `oneios-corners: keyboard adapter
installed in InputUI` and, at the first keyboard, `oneios-corners: docked keyboard square (top 27.0 -> 0)`.
The island's first layout logs `oneios-corners: Dynamic Island round (largest corner -12.0 -> 48.0)`.

`oneios-tool phone conf set ikernel-corner-radius=iphone` turns all of it off from the next switch: with 62 in the registry
there is nothing to lower. With both `ikernel-home-grid=0` and `ikernel-volume-right=0` SpringBoard does not get the library
settings and keeps the iPhone's corners, and only the keyboard is square. Other Ultra models keep them too, until `ikernel-corner-radius` gives them a radius.
**Host-tested, not booted.**

## Before SpringBoard's main

The constructor installs the grid, slider and corner adapters before SpringBoard's `main`, so that the first layout
already uses them. It must send no message to a UIKit class: that runs the class's `+initialize`, and the one that
`UIScreen.class` runs asks the render server for the displays. backboardd answers that query with -81182718 until its
window server is ready (`StartWindowServer: enabling out of process display observation`), QuartzCore tries again every
500 ms, and after 5 s it logs `CoreAnimation: Unable to query displays from server` and aborts. SpringBoard's own start
does not ask that early: in the 09:12 boot of 2026-12-31 it went on 79 ms after backboardd's `display MiG server ready`,
which comes after the window server. That it waits for that server is a guess from this timing, not read in its code.

The corner adapter did this on the S24 Ultra on 2026-12-31 (24C69). backboardd needs 7 to 8 s to get there, so in each
of the three boots logged with it the first SpringBoard aborted and launchd started a second one. The return address in
the abort's stack is the one after `objc_opt_class(UIScreen)`. In two boots of the same day without the adapter the first
SpringBoard lived, although backboardd enabled the query 6.9 s and 8.2 s after SpringBoard was started. The constructor
now finds classes with `objc_getClass` and walks them with `class_getSuperclass`, which run no `+initialize`
(`islandInherits`, `exactMethod`). `test_island_targets.m` checks that, and 24C69's `class_getInstanceMethod`
passes the lookup only the resolver flag, not the initialize one. A lookup of a method that does not exist can still send
`+resolveInstanceMethod:` and so run `+initialize`: if a later iOS drops a hooked method, look here first. The library no longer
touches `UIScreen`.

**Host-tested, not booted.** On the phone, `oneios-corners: SpringBoard corner adapter installed` must come
from the first SpringBoard, within a second of `oneios-home`, with no `Unable to query displays` and one `Successfully spawned SpringBoard` in iOS's log.

## Preferences

Both OneiOS.app implementations atomically replace
`/private/var/mobile/Library/Preferences/com.oneios.island.plist`, send a nonblocking datagram to
`.oneios-island.sock` in the same directory and post `org.oneios.island.changed`. The datagram carries
only a wakeup. SpringBoard coalesces duplicate notifications by file metadata and applies the plist on
its main queue. The UIKit companion distinguishes sending settings from SpringBoard acknowledging the
matching `updatedAtMs` through `org.oneios.island.applied` after applying them to attached views.

The preview updates immediately during a drag. The app shares intermediate values at most once per
125 ms and saves the final value on release. Changing mode returns the preview to idle. Standard
preserves the user's compact settings. Reset to S24 Ultra Default restores the compact preset.

| Key | Default | Effect |
|---|---|---|
| `mode` | `punch_dot` | Compact when idle. `off` hides the idle pill. `standard` restores stock geometry and opacity. |
| `topOffsetPt` | `-5.5` | Offset from the 11 pt reference top. The slider spans −11.0 to −4.3 pt, giving 0 to 6.7 pt of travel on the 480 pt tier. |
| `compactScale` | `0.50` | Scale stock dimensions by 0.30–1.0. Height is at least 24 pt and grows as needed to cover the lens. |
| `hideActive` | `false` | Inverse of Expand for Live Activities. When set, `punch_dot` keeps activities compact and `off` hides them. Privacy indicators keep stock layout. |

## Host checks

Run these commands from the checkout root on Linux with Clang, the GNU Objective-C runtime and
headers, and Swift 6. If Clang already finds the Objective-C headers, omit `-idirafter`.

```sh
D=out/boot41-island
U=userland/ultra-island
M=userland/OneiOSApp/OneiOS/Models
mkdir -p "$D"
cc -std=c11 -Wall -Wextra -Werror -fsanitize=address,undefined \
  "$U/ultra_island_geometry.c" "$U/test_ultra_island.c" -lm -o "$D/test-geometry"
"$D/test-geometry"
clang -Wall -Wextra -Werror -idirafter "$(gcc -print-file-name=include)" \
  "$U/test_island_targets.m" "$U/ultra_island_geometry.c" -lobjc -lm -o "$D/test-targets"
"$D/test-targets"
swiftc -swift-version 6 "$M/TelemetryModel.swift" "$M/IslandSettings.swift" \
  "$U/test_island_settings.swift" -o "$D/test-settings"
"$D/test-settings"
```

`test_screen_corners.m` runs `ScreenCorners.m` in a stand-in for SpringBoard and one for InputUI, each with the panel's radius
and with `iphone`. It needs macOS, whose dyld does the interposing, also over a missing function (InputUI):

```sh
D="$PWD/out/screen-corners" U=userland/ultra-island
mkdir -p "$D/UIKit"
printf '#import <CoreGraphics/CoreGraphics.h>\n@interface UIView : NSObject\n@property CGRect bounds;\n@end\n' > "$D/UIKit/UIKit.h"
set -- -Wall -Wextra -Werror -fobjc-arc -framework Foundation -framework CoreGraphics
clang "$@" -DTABLE -dynamiclib "$U/test_screen_corners.m" -install_name "$D/libtable.dylib" -o "$D/libtable.dylib"
clang "$@" -I"$D" -DINSERT -dynamiclib "$U/test_screen_corners.m" "$U/ScreenCorners.m" "$U/ultra_island_geometry.c" \
  -Wl,-U,_SBHDisplayCornerRadiusForScreenType,-U,_SBHDisplayCornerMetricsForScreenType,-U,_SBHScreenTypeForCurrentDevice \
  -o "$D/libcorners.dylib"
clang "$@" -DSPRINGBOARD "$U/test_screen_corners.m" "$D/libtable.dylib" -o "$D/SpringBoard"
clang "$@" "$U/test_screen_corners.m" -o "$D/InputUI"
for p in SpringBoard InputUI; do
  DYLD_INSERT_LIBRARIES="$D/libcorners.dylib" "$D/$p"
  DYLD_INSERT_LIBRARIES="$D/libcorners.dylib" "$D/$p" iphone
done
```

The [handoff](../../docs/port-handoff/island-boot39.md) records the local compiler include path,
guest build, signed artifacts and phone checks. Boot 40 found two attached views on S24 Ultra.
The Off mask fix is **host-tested, not booted**.

## Idle container and the frame-rate assertion loop

On the 24B156 S24 Ultra in Punch Dot, the compact sensor covers can
already draw the idle shape. When a compact cover is attached and the
stack reports idle, the tweak leaves the primary's bounds and center
at their SpringBoard values and masks its empty contents. Otherwise
the existing activity, privacy, Standard and detached-cover policies
apply. An external mask always wins.

On 2026-12-15 the installed mask build still had SpringBoard repeatedly
validating aperture preferences and acquiring and cancelling unrestricted
frame-rate assertions. Changing only the tweak reduced post-drag
SpringBoard CPU from 175.9% to 1.9%. The native log recorded a
106.5 × 31.2 pt compact cover at y=6.7, scale 0.85 and offset −4.3.
It showed two acquisition/cancellation pairs for the inactive content
update. The mode was Punch Dot throughout. The host fixture covers
fallbacks. Live Activity expansion, privacy indicators, Off, Standard
and visual placement still need separate device checks.

## Today view

Stock SpringBoard empties the Today view's icon list when it leaves the screen and fills it again when the first
pixel of it comes back, so every widget is made anew inside one scroll event. On the S24 Ultra that took 110-140 ms on
the fastest core, a dozen lost frames at each swipe to it. The library wraps
`-[SBHTodayViewController _updateVisibleRowRangeForListView:]` and ignores the empty row range for a list that is
already filled, as SpringBoard itself keeps the Home pages' icons. The widgets are still told that they are hidden, so
they do not draw. The first visit after a start still makes them.

SpringBoard logs `oneios-today: SpringBoard Today view adapter installed`, then once
`oneios-today: widgets kept while the Today view is hidden`. `stock Today view retained` means a class or signature
differs. **Built, not booted yet.**
