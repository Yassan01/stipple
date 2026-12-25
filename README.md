# Stipple

One small Windows app for your mice, headsets, keyboards and controllers. It replaces
Logitech G HUB and Keychron Launcher for the devices it knows, and it gets out
of the way when you close the window.

| | Stipple (measured) | G HUB (same PC) |
|---|---|---|
| Install | one 9.5 MB `.exe` (1 MB of it is the headset voice), no installer, no services, no drivers | 3 background processes |
| Memory, window open | 26 MB working set / 9 MB private | — |
| Memory, in the tray | 13 MB at start, **under 1 MB** after the window has been closed once | 233 MB |
| CPU when idle | 0 (event driven, no polling loop) | |
| Network | only the optional daily update check (plus one lookup when you plug in a device it has no file for, a maker's updater when you click Update, and Logitech's firmware package when you click Download) | |

## Supported devices

| Device | Protocol | What you can change |
|---|---|---|
| Logitech G703 LIGHTSPEED (and other HID++ 2.0 mice) | HID++ over the receiver or USB | DPI stages, polling rate, button actions (DPI cycle / shift, media, back/forward…), lighting per zone (effect, color, brightness), when the lighting dims and goes dark, battery |
| Logitech G733 / G533 headsets | HID++ + Windows audio | volume and mic level (with mute), sidetone, 10-band EQ, lighting per zone, battery; the mute and power buttons (mic mute with the headset's own beeps, battery level read out in the headset, or media keys) and G HUB's low-battery warning |
| Keychron K10 HE (ISO and ANSI) and other VIA keyboards | VIA + Keychron analog extensions | actuation point (all keys or per key), rapid trigger, snap tap (SOCD), onboard profile slot, keymap on every layer, RGB, the wireless timers (backlight off, key scanning, deep sleep); a *Key test* tab shows how far each key is pressed, in mm |
| Xbox controllers (and any XInput pad) | XInput | live test of every button, stick and trigger, rumble test, battery on wireless pads |
| Sony DualSense, DualSense Edge, DualShock 4 | HID, USB or Bluetooth | the same test page, light bar color, rumble test, battery |
| Anything else | — | listed under **Other devices**, with firmware updates when the catalog knows the device or its maker |

Pages are built from what a device reports about itself, so another HID++
mouse or VIA keyboard gets the same pages without code changes. What a device
can't report (names, key layout, battery curve) comes from a small TOML
**device file** in [devices/](devices/).

## Use it

1. Quit G HUB (and turn off its autostart). Both apps talking to the same
   mouse at the same time will fight. Stipple shows a warning while G HUB runs.
   The first time Stipple starts it copies G HUB's current profile over: DPI
   stages, polling rate, buttons, lighting (zone by zone), lighting power
   saving, equalizer and the headset's button assignments (*Settings › G HUB ›
   Import* does it again). G HUB
   itself is only read, never changed.
2. Run `stipple.exe`. Closing the window keeps it in the notification area;
   right-click the dot icon for profiles, battery levels, update check and Quit.

Command line:

| | |
|---|---|
| `--tray` | start without a window (used by *Start with Windows*) |
| `--quit` | ask the running copy to quit cleanly |
| `--view <device id or page>` | open on a page, e.g. `--view 3434:0EA1#1` (keymap tab) |
| `--probe` | print a read-only report of every device it finds (with the report layout of headset media and phone-key channels) |
| `--report [file]` | the same, without serial numbers, saved as a file to attach to an issue (default: `%APPDATA%\Stipple\reports`); also *Other devices › Device report* in the app |
| `--record <folder>` | with the app itself: save every device's traffic, one file per device, for the replay tests (see *Build*) |
| `--listen <seconds>` | log raw Logitech reports, read-only (for protocol work) |
| `--call <vid:pid> <index> <feature> <fn> [bytes…]` | send one HID++ request and print the reply, all hex (for protocol work; can write) |
| `--viacall <vid:pid> <bytes…>` | send one raw VIA report and print the whole reply, all hex (for protocol work; can write) |
| `--say "<text>" [device]` | say `text` through the sound device whose name contains `device`; a prompt name (`battery_50`, `mic_muted`) plays that prompt |
| `--voice [folder]` | list the headset prompts built into this copy and save them as WAV files in `folder` to listen to (plays nothing) |
| `--mic <device>` | flip the mute of that microphone in Windows, like a headset button set to *Mic mute* |
| `--ghub` | print what an import from G HUB would set (changes nothing) |
| `--log <file>` | with the app itself: write what the devices send and what Stipple does with it (button presses, prompts) to `file` |
| `--check-updates [url]` | validate an update list (default: the official one): device files and makers' firmware updaters are downloaded and checked, never started |
| `--dfu [file.depot]` | for every Logitech device: checks Logitech's firmware package (the ones on this PC, or that `.depot` file) against it and lists each step of the update Stipple would do; read requests only, nothing is sent that changes a device |
| `--flash [--reinstall] [file.depot]` | updates the Logitech device on its USB cable whose package is ready, printing each step; `--reinstall` writes the same version again. Quit the app first. Writes firmware to the device |

Profiles: every setting you change is saved into the active profile. Other
profiles start from *Default* and only store what differs. Link apps
(`cs2.exe`) to a profile and it switches when that app comes to the front, then
switches back when you leave. **Ctrl + Alt + Shift + 1…9** switches by hand.

Settings and profiles are plain TOML in `%APPDATA%\Stipple\config.toml`. If Stipple can't read that file (a slip while editing it by hand), it says so, keeps it as `config-unreadable-1.toml` next to it and starts with the defaults.

## Updates ("drivers")

Stipple doesn't install kernel drivers; it talks to devices through Windows'
built-in HID driver. What it updates are its **device files**, the TOML
descriptors in [devices/](devices/). Once a day (or on *Check now*) it downloads
the update list [updates/stipple.toml](updates/stipple.toml) from this
repository on GitHub:

- **Device files**: installed by themselves after a SHA-256 check, no
  restart. Plug in a device Stipple has no file for and it looks in the list
  right away (once a week per device). Turn off *Install device files by
  themselves* to get a notification and an Install button instead.
- **Device firmware**: the list is also a firmware catalog. It gives, per
  device or for everything from one maker, the latest version and how it
  gets flashed. Stipple compares that with what the device reports (HID++
  and VIA devices say it; any other device has its USB revision). If the
  device is behind you get a notification, and its page has one button:
  - *Update*: Stipple downloads the maker's updater for Windows. It checks
    the size, the SHA-256 and who signed it (Authenticode) against the list,
    lets go of that maker's devices and starts it. When the updater closes,
    Stipple picks the devices up again and reads the new version. A file
    that fails any check is never started.
  - *Open updater*: for makers with a web updater, such as Keychron
    Launcher. It opens in Chrome or Edge, which can talk to the device
    (WebHID); with Firefox as the default browser it opens in Edge.
  - *Open page*: for firmware that only comes inside the maker's own app,
    or as a download page. Logitech ships G-series firmware only through
    G HUB; for its HID++ devices Stipple can install Logitech's package
    itself (see below).
- **Stipple itself**: you get a notification and a download link.

The check is one HTTPS GET of a small text file; nothing about you or your
devices is sent. Turn off *Settings › Updates › Check for updates* to keep
Stipple offline, or put another address (`https://` or `file:///`) in
*Update source*.

### Logitech firmware without G HUB

Logitech's HID++ mice and keyboards update themselves the same way. The
device restarts into its bootloader through *DfuControlSigned* (0x00C2) and
takes the image there through *Dfu* (0x00D0), in 16-byte packets. It checks
Logitech's signature before it runs the new firmware. The bootloader itself
isn't replaced, so an interrupted update leaves the device in update mode,
ready to be flashed again. This is the procedure fwupd uses on Linux.

How Stipple does it:

- The device page shows the bootloader version and whether the device has an
  update mode.
- It gets Logitech's own package without G HUB. The update list names the
  package on Logitech's update server (the `.depot` file G HUB downloads)
  with its SHA-256 and size. *Download* on the device page fetches it from
  Logitech, never from this repository, and keeps it in
  `%LOCALAPPDATA%\Stipple\firmware` only if it matches. Where G HUB is still
  installed, its download folder (`ProgramData\LGHUB\depots`) is read too.
- A `.depot` is one file holding the whole package: a short header listing
  the files, then each file after its length. Stipple reads it in memory and
  refuses one that is cut short, has bytes left over, or names a file outside
  the package.
- It checks the package against the device. The image must match the
  package's SHA-256 and be a whole, signed image with its block lengths
  adding up. It must be for the running firmware entity and the same product
  line (`MPM22_D0` for an `MPM 22.xx` mouse).
- When the package is newer and the device is on its USB cable, the device
  page has *Update* (a second click confirms). Stipple lets go of Logitech
  devices, checks the device once more, restarts it into update mode, sends
  the image packet by packet (each one acknowledged) and restarts it into
  the new firmware, then reads back what it runs. G HUB must not be running
  meanwhile. Only update mode through *DfuControlSigned* is driven; the
  unsigned *DfuControl* (it waits for a button press on the device) and Bolt
  receivers aren't yet. Updates through a wireless receiver aren't done.
- If an update is interrupted, the device comes back in update mode under
  its bootloader's product ID (`046D:AAF6` for the G703). Its page then
  offers *Finish the firmware update* with the package that names that
  bootloader.
- `stipple --dfu` prints the whole plan: every check, the packets it would
  send, and why it wouldn't send them now. Two reasons are the same version,
  or a package that only allows updates over the USB cable.
  `stipple --flash` does the update from the command line (with the app
  closed); `--reinstall` writes the same version again.

### Publishing an update

1. Change a file in [devices/](devices/) and raise its `version`, or edit
   [updates/extra.toml](updates/extra.toml) (new Stipple release, firmware
   catalog; the file explains each field).
2. Regenerate the list, which fills in checksums:
   `powershell -ExecutionPolicy Bypass -File updates\make-manifest.ps1`
3. Commit and push. Check what clients will see with
   `stipple --check-updates`. It downloads every device file, maker's
   updater and Logitech package and checks them. For a new updater entry it
   prints the `sha256`, `size` and `signer` to paste into extra.toml; for a
   package, the `sha256`, `size` and the firmware version inside. It never
   starts an updater and keeps nothing.

To try a list before pushing it, run `make-manifest.ps1 -Local` and paste the
`file:///` address it prints into *Update source*.

## Headset voice

The headset prompts follow G HUB's set: the battery level in 10 % steps,
"full" and "low" (on a power-button press, and every 15 minutes under 5 %).

A headset button set to *Mic mute* mutes the microphone in Windows and gives
two soft tones like G HUB: high then low when the mic goes off, low then high
when it comes back (D5 and G4, each fading out like a small bell; made in
code, not stored). The G733 gets no tones from Stipple: it plays its own
mute and unmute beeps whenever Windows mutes its mic, so its mute button
sounds exactly as it does with G HUB.

To read the power button, Stipple takes the headset's buttons over (HID++
0x8010, all or nothing). A headset switched off and on forgets that without
saying so, so Stipple asks again every 30 seconds while the headset is on.

The G733's USB dongle answers even while the headset itself is off, but
every feature call then fails. Stipple sets the headset up only after a
battery read succeeds; until then it shows *Asleep or switched off* and tries
again every 20 seconds, looking every feature up afresh each time (the dongle
can report a feature as missing while the headset is still connecting), so
lighting and the buttons appear once the headset is switched on.

The battery level comes from the headset's voltage (HID++ 0x1F20, in mV).
G HUB's own measured discharge curve for the G733 (in its local data,
`battery_0ab5.xml`) puts 3.70 V at about 16 %, within a couple of points of
Stipple's curve, so both read the same low battery.

The spoken prompts are short WAV clips in
[assets/voice/](assets/voice/), recorded once with the open-source neural
voice [Kokoro](https://huggingface.co/hexgrad/Kokoro-82M) (Apache 2.0)
through [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx), and built into
the exe; nothing runs a model on your PC. The voice is Kokoro's *af_heart* at
85 % speed, with a 0.1 s pause after "Battery". To record them again (another
voice, other words), see [tools/voice/make-voice.ps1](tools/voice/make-voice.ps1).
A build without clips falls back to the Windows voice.

## Build

Rust (stable, MSVC) is the only requirement.

```powershell
cargo build --release
```

The result is `target\release\stipple.exe`.

### Testing without the hardware

`cargo test` runs the real device drivers against recordings in
[tests/recordings/](tests/recordings/): every report Stipple sent to a device
and what came back. A replayed device answers each request the way the
recorded one did; a request it never saw gets no answer, like a device that
stays quiet. The tests then check what the device page would show (battery,
DPI range, lighting zones, the keymap). Nothing in a test makes a sound,
presses a key or touches a real device.

To record a device, quit Stipple and run it with `--record`, use the device for
a few seconds (a sleeping mouse only answers its ping), then quit:

```powershell
stipple.exe --record recordings
stipple.exe --quit
```

Logitech unit IDs are blanked in recordings. Recorded so far: G733, K10 HE ISO,
and a G703 that is switched off (its receiver answers "not connected").

The recordings found two bugs. With the G703 switched off, its receiver answers
every request at once, each answer woke the driver, and the driver asked
again: about 500 requests a second for as long as the mouse was off. And a
headset whose dongle reports no battery at all (off, or still connecting) was
taken for a wired device without one, so it was set up half way. Both have
tests now.

A few tests bend a recording into a device nobody here has: the G733 without
its battery stands in for a wired headset, and the K10 HE behind made-up
Keychron Link answers for a receiver whose firmware passes settings on.

## Status

Checked on real hardware (G703 over LIGHTSPEED, G733, K10 HE ISO):

- Detection, battery, firmware, DPI stages, report rates, onboard profile.
- The K10's keymap (all four layers) and its analog profile (actuation, rapid trigger).
- Button events: the 0x8110 format matches a capture of G HUB's own traffic.
- Update check, notifications and device-file install, against a local test list.
- Quitting hands the mouse back to its onboard profile.
- K10 brightness (read back from the keyboard), G733 volume and mic level
  through Windows, typed DPI stages.
- Lighting writes are accepted and read back: the G703 takes software LED
  control (0x8071) and the G733 stores the effect (0x8070).

- Importing G HUB's settings (read from its settings.db), muting the G733's
  microphone through Windows, and installing a newer device file by itself.
- The G733's buttons once Stipple has them: G1 is the mute button, G2 the
  power button, and a power-button press reads the battery out in the headset.
- The firmware catalog, against a local list: the G703 shows as up to date
  (22.02.15, the version G HUB has), the K10 gets Keychron Launcher, and a
  test updater was downloaded, checked (SHA-256, signer) and run while
  Stipple let go of the keyboard. Unsigned files, wrong checksums and the
  wrong signer are refused.
- The Logitech firmware dry run on the G703. G HUB's 22.02.15 package passes
  every check: SHA-256, signed image, entity 1 (the running MPM firmware;
  entity 0 is the BL1 05.02 bootloader) and product line. The mouse reports
  update mode available through 0x00C2. Nothing would be sent: it's the same
  version, and the package needs the USB cable.
- Logitech's G703 `.depot` (22.02.15, 86,347 bytes, from Logitech's update
  server) holds exactly the 23 files G HUB unpacked from it. Read straight
  from the `.depot`, it passes the same checks. The device page's *Download*
  saved it under its SHA-256, a copy with one byte changed was refused, and
  `--check-updates` reports a wrong checksum or version in the list.
- A real firmware update without G HUB: `stipple --flash --reinstall` wrote
  Logitech's 22.02.15 package to the G703 over its USB cable. It entered
  update mode in 3 s, all 4,918 packets were acknowledged in 40 s, the mouse
  accepted Logitech's signature and came back running MPM 22.02.B0015, 46 s
  in all. The app's *Update* button runs the same code; it shows only for a
  newer package, so it hasn't been clicked on hardware yet.
- The K10 HE's wireless timers (*Device › Power saving*). Its firmware keeps
  three, in seconds: backlight off, deep sleep (Keychron's wireless
  connection time-out) and the matrix scan time-out, which may not be longer
  than deep sleep; Keychron's published source has only the first two. A
  write with fewer values than the keyboard has, or with scanning longer than
  deep sleep, is refused. Stipple writes all three and lowers scanning along
  with deep sleep. Tested over the cable; the timers count only on
  Bluetooth or 2.4 GHz.
- The G703's lighting timers (*Device › Power saving*: dims after, turns off
  after). The mouse keeps them in two places: 0x8071's power mode config
  (fn 7, big-endian seconds) and bytes 28-31 of each onboard profile
  (little endian; G HUB's 60 s and 300 s). Every switch between onboard and
  host mode reloads them from the profile, so a value written only to 0x8071
  was gone as soon as Stipple quit. Stipple writes both. A profile sector is
  rewritten only when its CRC-CCITT checks out as read, and it is read back
  afterwards; `--probe` shows each sector's CRC and timers. Tested: 30 s /
  120 s set in the app were still there after Stipple quit and across mode
  switches.

Written to the protocol but **not yet confirmed by eye or ear** on the devices:
whether the G703's LEDs visibly follow (the G733's do: static white on both zones, checked by eye), the G733 EQ write and sidetone writes, and
whether the G703's lighting really dims and goes dark on those timers while
Stipple sets it. For that, Stipple now takes the LED clusters but leaves the
power modes to the mouse; G HUB takes both and dims the lighting itself. If
one of them does nothing, `--listen` (or `--log`) plus the setting you
changed is the quickest way to see why.

Over its Keychron Link receiver (3434:D030) a Keychron keyboard shows up
under its own name: the receiver itself answers which keyboard is paired and
whether it's on (0xB2, read only, as Keychron Launcher asks), and its firmware
(0xB3). Settings don't get through: with the receiver's d.3.0 firmware and
Keychron's keyboard firmware, VIA requests over 2.4 GHz get no answer
(Keychron Launcher needs the cable too). Stipple says so, and tries again
every 15 seconds in case a firmware update changes that. With that same
keyboard's cable plugged in as well, the cable has it.

Not yet confirmed on hardware: the *Key test* with real presses (the
readout runs, idle keys read 0.00 mm with a 0.25 mm noise floor; a resting
Hall sensor drifts by up to about 0.2 mm), and the Sony controller code,
which follows the Linux `hid-playstation` driver but has not met a real pad.
An Xbox Series controller over USB was found through XInput.

Not possible without Logitech's driver: DTS Headphone:X 2.0 surround and
Blue VO!CE run inside G HUB's own audio driver (the *Surround* row points to
Windows Sonic instead). The G733's sleep timer isn't reachable over HID++
(the headset lists no feature for it, and G HUB has no setting for it
either). The G703 sleeps when its firmware decides; it lists no feature for
that, so only its lighting timers can be set.

Not done yet: saving DPI/buttons into the mouse's onboard memory (settings
apply while Stipple runs), DKS / mod-tap on the keyboard, Windows Dynamic
Lighting, per-app audio, and an icon embedded in the `.exe` (the window and
tray icons are drawn at runtime).

## License

Stipple is licensed under either of [MIT](LICENSE-MIT) or
[Apache 2.0](LICENSE-APACHE), at your option.

Built with [Slint](https://slint.dev) under its royalty-free desktop license
(attribution is shown in *Settings › About*).
