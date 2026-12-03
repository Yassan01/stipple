# Stipple

One small Windows app for your mice, headsets and keyboards. It replaces
Logitech G HUB and Keychron Launcher for the devices it knows, and it gets out
of the way when you close the window.

| | Stipple (measured) | G HUB (same PC) |
|---|---|---|
| Install | one 9.4 MB `.exe` (1 MB of it is the headset voice), no installer, no services, no drivers | 3 background processes |
| Memory, window open | 26 MB working set / 9 MB private | — |
| Memory, in the tray | 13 MB at start, **under 1 MB** after the window has been closed once | 233 MB |
| CPU when idle | 0 (event driven, no polling loop) | |
| Network | only the optional daily update check (plus one lookup when you plug in a device it has no file for) | |

## Supported devices

| Device | Protocol | What you can change |
|---|---|---|
| Logitech G703 LIGHTSPEED (and other HID++ 2.0 mice) | HID++ over the receiver or USB | DPI stages, polling rate, button actions (DPI cycle / shift, media, back/forward…), lighting, battery |
| Logitech G733 / G533 headsets | HID++ + Windows audio | volume and mic level (with mute), sidetone, 10-band EQ, lighting, battery; the power button (battery level read out in the headset, or media keys) and G HUB's low-battery warning; the mute button stays with the headset, which mutes and beeps by itself |
| Keychron K10 HE (ISO and ANSI) and other VIA keyboards | VIA + Keychron analog extensions | actuation point (all keys or per key), rapid trigger, snap tap (SOCD), onboard profile slot, keymap on every layer, RGB |
| Anything else | — | listed under **Other devices** |

Pages are built from what a device reports about itself, so another HID++
mouse or VIA keyboard gets the same pages without code changes. What a device
can't report (names, key layout, battery curve) comes from a small TOML
**device file** in [devices/](devices/).

## Use it

1. Quit G HUB (and turn off its autostart). Both apps talking to the same
   mouse at the same time will fight. Stipple shows a warning while G HUB runs.
   The first time Stipple starts it copies G HUB's current profile over: DPI
   stages, polling rate, buttons, lighting, equalizer and the headset's
   button assignments (*Settings › G HUB › Import* does it again). G HUB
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
| `--listen <seconds>` | log raw Logitech reports, read-only (for protocol work) |
| `--call <vid:pid> <index> <feature> <fn> [bytes…]` | send one HID++ request and print the reply, all hex (for protocol work; can write) |
| `--say "<text>" [device]` | say `text` through the sound device whose name contains `device`; a prompt name (`battery_50`, `mic_muted`) plays that prompt |
| `--voice [folder]` | list the headset prompts built into this copy and save them as WAV files in `folder` to listen to (plays nothing) |
| `--mic <device>` | flip the mute of that microphone in Windows, like a headset button set to *Mic mute* |
| `--ghub` | print what an import from G HUB would set (changes nothing) |
| `--log <file>` | with the app itself: write what the devices send and what Stipple does with it (button presses, prompts) to `file` |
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

- **Device files**: installed by themselves after a SHA-256 check, no
  restart. Plug in a device Stipple has no file for and it looks in the list
  right away (once a week per device). Turn off *Install device files by
  themselves* to get a notification and an Install button instead.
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
   `powershell -ExecutionPolicy Bypass -File updates\make-manifest.ps1`
3. Commit and push. Check what clients will see with
   `stipple --check-updates` (it downloads every device file and verifies it).

To try a list before pushing it, run `make-manifest.ps1 -Local` and paste the
`file:///` address it prints into *Update source*.

## Headset voice

The headset prompts follow G HUB's set: the battery level in 10 % steps,
"full" and "low" (on a power-button press, and every 15 minutes under 5 %).

A headset button set to *Mic mute* mutes the microphone in Windows and gives
two soft tones like G HUB: high then low when the mic goes off, low then high
when it comes back (D5 and G4, each fading out like a small bell; made in
code, not stored). The G733 doesn't need this: its mute button mutes the mic
and beeps by itself even while Stipple has the buttons, so Stipple leaves that
one to the headset.

To read the power button, Stipple takes the headset's buttons over (HID++
0x8010, all or nothing). A headset switched off and on forgets that without
saying so, so Stipple asks again every 30 seconds while the headset is on.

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
  control (0x8071, as G HUB does) and the G733 stores the effect (0x8070).

- Importing G HUB's settings (read from its settings.db), muting the G733's
  microphone through Windows, and installing a newer device file by itself.
- The G733's buttons once Stipple has them: G1 is the mute button, G2 the
  power button, and a power-button press reads the battery out in the headset.

Written to the protocol but **not yet confirmed by eye or ear** on the devices:
whether the LEDs visibly follow, the G733 EQ write and sidetone writes. If one
of them does nothing, `--listen` (or `--log`) plus the setting you changed is
the quickest way to see why.

Not possible without Logitech's driver: DTS Headphone:X 2.0 surround and
Blue VO!CE run inside G HUB's own audio driver (the *Surround* row points to
Windows Sonic instead). The G733's sleep timer isn't reachable over HID++
(the headset lists no feature for it).

Not done yet: saving DPI/buttons into the mouse's onboard memory (settings
apply while Stipple runs), DKS / mod-tap on the keyboard, Windows Dynamic
Lighting, per-app audio, and an icon embedded in the `.exe` (the window and
tray icons are drawn at runtime).

## License

Stipple is licensed under either of [MIT](LICENSE-MIT) or
[Apache 2.0](LICENSE-APACHE), at your option.

Built with [Slint](https://slint.dev) under its royalty-free desktop license
(attribution is shown in *Settings › About*).
