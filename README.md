# cmu-re-carplay-hud

CarPlay turn-by-turn guidance (Apple Maps, Google Maps) on the factory Mazda head-up display
(Active Driving Display) of a CMU150 head unit. A Revised Store package.

## How it works

The iPhone sends route guidance over iAP2 only to an accessory that declares a route guidance
display and asks for updates. The stock firmware has the iAP2 side in place but declares no such
display, never asks, and leaves the route guidance callbacks of the CarPlay service empty. The
package changes three things:

1. `/etc/devmgr_config_master.xml`: one line `<config><name>NaviSupported</name><value>TRUE</value></config>`
   is added at the end of `<params>`. The device manager reads the file line by line and a later
   entry overrides the stock `FALSE`, so the unit declares a route guidance display to the phone.
2. The stock `jciCARPLAY` service preloads `lib/libcarplayhud.so` (an `<environ_var>` in the system
   manager configuration). The library wraps three device manager client calls of that service:
   it fills the empty route guidance and maneuver slots of the callback table, asks the phone for
   route guidance (every 5 s until the first update) once a device is opened, and reports when the
   device is closed. Each update is forwarded, without blocking, as a datagram to the daemon.
   Nothing else in that process changes. `cmu-re-carplay-fix` preloads a library into the same
   service. Only one `LD_PRELOAD` value takes effect, so each library loads the other one.
3. The daemon `bin/carplay-hud` (a system manager process service) keeps the route's maneuver
   list, picks the next maneuver with something to show, maps its type, roundabout exit angle and
   driving side to the HUD's maneuver codes, takes the distance in the unit the phone shows it,
   and sends maneuver, distance and road name to `com.jci.vbs.navi` (`SetHUDDisplayMsgReq`,
   `SetHUD_Display_Msg2`) as one-way D-Bus calls on the service bus. It sends only on change and
   repeats the shown maneuver every 0.5 s. The HUD is cleared at start, when the route ends, when
   the stock turn-by-turn owner (`TurnByTurnEntitySignal` on the HMI bus) is not CarPlay, when the
   CarPlay session ends, when the phone is closed and when the car drives on without news from the
   phone (see below).

CarPlay's route guidance carries no lane guidance and no speed limit, so neither is shown.

Uninstalling through the Store removes exactly these edits; the three stock files return to
their original bytes.

Protocol references: research-vault `6-vehicle/CarPlay Route Guidance` and
`6-vehicle/Head-Up Display (HUD)`.

## Old guidance

The phone sends nothing while the car stands still, so silence alone does not make guidance old. The
daemon listens to the vehicle speed (`CarSpeedResp` on the service bus) and adds up the distance
driven since the phone's last route guidance update. The HUD is cleared when that distance is more than 100 m plus
half the distance to the maneuver (at most 2 km). The next update shows the maneuver again.

Time is the backstop: 5 minutes without news while the speed is known, 60 s while it is not. The
allowance is chosen from the steps in which phones show distances, not measured on a drive.

## Layout

```
shim/     libcarplayhud.so: no_std Rust, linked against the unit's glibc 2.11 (symbols GLIBC_2.4 only)
daemon/   carplay-hud: Rust, static musl; decoding, maneuver mapping and D-Bus messages in src/lib.rs (tested)
pkg/      package manifest and xml-node payloads
tools/    check-abi.sh (artifact gate), mkpkg.sh (package assembly)
```

## Build

Requires Rust (see `rust-toolchain.toml`), zig and cargo-zigbuild, or the `rvp-build` image via `./t.sh`.

```sh
cargo test
cargo zigbuild --release -p carplay-hud --target arm-unknown-linux-musleabi
cargo zigbuild --release -p carplayhud-shim --target arm-unknown-linux-gnueabi.2.17
sh tools/check-abi.sh target/arm-unknown-linux-musleabi/release/carplay-hud target/arm-unknown-linux-gnueabi/release/libcarplayhud.so
```

The xml-node payloads can be checked against stock files with the Store's own XML engine:
`RVP_STOCK_ROOT=<stock rootfs> RVP_PKG_DIR=<this repo>/pkg cargo test --test xmlops_stock` in
`cmu-re-store/daemon`.

Releases: a `dev/v<version>` tag on `develop` or a `v<version>` tag on `main` builds the package
`cmu-re-carplay-hud-<version>.rvp` and attaches it to the GitHub release.

## Checking the HUD path

`/data_persist/cmu-re/pkg/cmu-re-carplay-hud/bin/carplay-hud --demo` plays a short canned route
(turns, a roundabout, a motorway entry, the destination) through the same code that handles the
phone's data, then clears the HUD. It needs neither a phone nor the bridge.

## Requirements

- Firmware 74.00.324A.
- Revised Store 0.13.13 or later (allows the `jciCARPLAY` preload).
- A HUD with its navigation display enabled in the vehicle settings.
- After installing and restarting, forget the head unit on the iPhone and pair it again: the
  phone keeps the accessory description from the first pairing.
