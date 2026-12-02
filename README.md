# Stipple

One small Windows app for your mice, headsets and keyboards. It replaces
Logitech G HUB and Keychron Launcher for the devices it knows, and it gets out
of the way when you close the window.

| | Stipple (measured) | G HUB (same PC) |
|---|---|---|
| Install | one 8.8 MB `.exe`, no installer, no services, no drivers | 3 background processes |
| Memory, window open | 26 MB working set / 9 MB private | — |
| Memory, in the tray | 13 MB at start, **under 1 MB** after the window has been closed once | 233 MB |
| CPU when idle | 0 (event driven, no polling loop) | |
| Network | only the optional daily update check | |

## Supported devices

| Device | Protocol | What you can change |
|---|---|---|
| Logitech G703 LIGHTSPEED (and other HID++ 2.0 mice) | HID++ over the receiver or USB | DPI stages, polling rate, button actions (DPI cycle / shift, media, back/forward…), lighting, battery |
| Logitech G733 / G533 headsets | HID++ | sidetone, 10-band EQ, lighting, battery |
| Keychron K10 HE (ISO and ANSI) and other VIA keyboards | VIA + Keychron analog extensions | actuation point (all keys or per key), rapid trigger, snap tap (SOCD), onboard profile slot, keymap on every layer, RGB |
| Anything else | — | listed under **Other devices** |

Pages are built from what a device reports about itself, so another HID++
mouse or VIA keyboard gets the same pages without code changes. What a device
can't report (names, key layout, battery curve) comes from a small TOML
**device file** in [devices/](devices/).

## Use it

1. Quit G HUB (and turn off its autostart). Both apps talking to the same
   mouse at the same time will fight. Stipple shows a warning while G HUB runs.
2. Run `stipple.exe`. Closing the window keeps it in the notification area;
   right-click the dot icon for profiles, battery levels, update check and Quit.

Command line:

| | |
|---|---|
| `--tray` | start without a window (used by *Start with Windows*) |
| `--quit` | ask the running copy to quit cleanly |
| `--view <device id or page>` | open on a page, e.g. `--view 3434:0EA1#1` (keymap tab) |
| `--probe` | print a read-only report of every device it finds |
| `--listen <seconds>` | log raw Logitech reports, read-only (for protocol work) |
| `--check-updates [url]` | validate an update list (default: the official one) |

Profiles: every setting you change is saved into the active profile. Other
profiles start from *Default* and only store what differs. Link apps
(`cs2.exe`) to a profile and it switches when that app comes to the front, then
switches back when you leave. **Ctrl + Alt + Shift + 1…9** switches by hand.

Settings and profiles are plain TOML in `%APPDATA%\Stipple\config.toml`.

## Updates ("drivers")

Stipple doesn't install kernel drivers; it talks to devices through Windows'
built-in HID driver. What it updates are its **device files**, the TOML
descriptors in [devices/](devices/). Once a day (or on *Check now*) it downloads
the update list [updates/stipple.toml](updates/stipple.toml) from this
repository on GitHub:

- **Device files**: installed in place after a SHA-256 check, no restart.
  A newer file is only offered when that device is plugged in.
- **Device firmware**: you get a notification and a link. Firmware is flashed
  with the maker's tool.
- **Stipple itself**: you get a notification and a download link.

The check is one HTTPS GET of a small text file; nothing about you or your
devices is sent. Turn off *Settings › Updates › Check for updates* to keep
Stipple offline, or put another address (`https://` or `file:///`) in
*Update source*.

### Publishing an update

1. Change a file in [devices/](devices/) and raise its `version`, or edit
   [updates/extra.toml](updates/extra.toml) (new Stipple release, new firmware).
2. Regenerate the list, which fills in checksums:
   `powershell -ExecutionPolicy Bypass -File updatesmake-manifest.ps1`
3. Commit and push. Check what clients will see with
   `stipple --check-updates` (it downloads every device file and verifies it).

To try a list before pushing it, run `make-manifest.ps1 -Local` and paste the
`file:///` address it prints into *Update source*.

## Build

Rust (stable, MSVC) is the only requirement.

```powershell
cargo build --release
```

The result is `target\release\stipple.exe`.

## Status

Checked on real hardware (G703 over LIGHTSPEED, G733, K10 HE ISO):

- Detection, battery, firmware, DPI stages, report rates, onboard profile.
- The K10's keymap (all four layers) and its analog profile (actuation, rapid trigger).
- Button events: the 0x8110 format matches a capture of G HUB's own traffic.
- Update check, notifications and device-file install, against a local test list.
- Quitting hands the mouse back to its onboard profile.

Written to the protocol but **not yet confirmed by eye** on the devices: the
lighting commands (G703/G733), the G733 EQ write, and sidetone writes. If one
of them does nothing, `--listen` plus the setting you changed is the quickest way
to see why.

Not done yet: saving DPI/buttons into the mouse's onboard memory (settings
apply while Stipple runs), DKS / mod-tap on the keyboard, Windows Dynamic
Lighting, per-app audio, and an icon embedded in the `.exe` (the window and
tray icons are drawn at runtime).

## License

Stipple is licensed under either of [MIT](LICENSE-MIT) or
[Apache 2.0](LICENSE-APACHE), at your option.

Built with [Slint](https://slint.dev) under its royalty-free desktop license
(attribution is shown in *Settings › About*).
