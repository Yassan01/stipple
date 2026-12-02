# Stipple — plan v0.1

> Working name. One small Rust app that replaces G HUB and Keychron Launcher for your
> devices, and can grow to support other peripherals.

---

## Status: v0.1 built (2026-12-02)

What changed from the plan below while building it, all for size and memory:

| Plan | Built |
|---|---|
| Embedded Geist fonts | Windows' own Segoe UI Variable and Cascadia Mono (nothing embedded) |
| `tray-icon`, `global-hotkey`, `windows` crates | one hidden Win32 window does tray, hotkeys (Ctrl+Alt+Shift+1…9; plain Ctrl+Alt is AltGr on many layouts), device arrival and the foreground hook; `windows-sys` only |
| Window hidden when closed | window **dropped** when closed, then the working set is trimmed |
| No network access | an optional daily update check (WinHTTP + BCrypt, no TLS crate): new device files install in place after a SHA-256 check; firmware and app updates are announced with a link |
| K10 HE ANSI | the board here is the **ISO** variant (3434:0EA1); both layouts ship |

Measured (release build, all three devices connected): 8.8 MB exe; 26 MB working
set with the window open; 13 MB tray-only at start; 0.8 MB after the window has
been closed; no CPU while idle. G HUB on the same PC: 233 MB.

Verified on the devices vs. still to confirm, and what's deferred: see
[README.md](README.md#status).

---

## 1. Goals

| Goal | Target |
|---|---|
| Replace G HUB + Keychron Launcher for daily use | G703, G733 (or G533), K10 HE |
| Lightweight | idle CPU ≈ 0 %, **< 40 MB RAM** with the window open, **< 15 MB** in the tray, single `.exe` under 10 MB |
| No baggage | no services, no drivers, no installer required, no telemetry, no network access |
| Extensible | adding a device = a driver *or* a TOML descriptor; the UI is generated from capabilities |

**Baseline on this PC right now:** `lghub_agent` 112 MB + `lghub_system_tray` 68 MB + `lghub_updater` 25 MB ≈ **205 MB**.

---

## 2. Hardware detected on this PC

| Device | VID:PID | Link | Protocol | Notes |
|---|---|---|---|---|
| **G703 LIGHTSPEED** | `046D:C539` (LIGHTSPEED receiver) | 2.4 GHz, device index 1 | Logitech HID++ 2.0 | also exposes a Windows **LampArray** |
| **G733** headset | `046D:0AB5` | USB wireless dongle | HID++ 2.0 on vendor collection `MI_03` | ⚠ you wrote G533; the headset plugged in is a **G733**. The driver covers both. |
| **Keychron K10 HE** | `3434:0EA1` | USB (also 2.4 G / BT) | QMK raw HID (VIA) on `MI_01` + Keychron HE extensions | |
| G HUB virtual keyboard | `LGHUBDEVICE\…C232` | virtual | — | G HUB's macro driver; removed when G HUB is uninstalled |

Toolchain: `rustup` is installed but has no default toolchain yet → `rustup default stable-x86_64-pc-windows-msvc`.

---

## 3. Stack

| Concern | Choice | Why |
|---|---|---|
| Language | Rust stable (MSVC) | as requested |
| UI | **Slint** | declarative `.slint` files compiled into the binary, GPU or software renderer, small memory footprint, easy to style a custom minimal look. *Rejected:* Tauri (WebView2 costs 100 MB+), egui (fine, harder to make look polished; kept as the fallback), iced (styling less mature). License: Slint's royalty-free desktop license (needs an attribution line in About) or GPLv3. |
| HID | `hidapi` crate (native Windows backend, statically linked) | mature, covers every vendor collection we need |
| OS integration | `windows` crate | `SystemParametersInfoW`, `CM_Register_Notification` (hotplug), `SetWinEventHook` (foreground app), Core Audio, `Windows.Devices.Lights` |
| Tray / hotkeys | `tray-icon`, `global-hotkey` | small, no extra runtime |
| Config | `serde` + `toml` | human-readable profiles you can share |
| Logging | `tracing`, file output only when debug mode is on | |

Release profile: `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`, `opt-level = 3` (switch to `"s"` if size matters more).

---

## 4. Architecture

```
┌──────────────────────── stipple.exe (one process) ────────────────────────┐
│                                                                            │
│  UI thread (Slint)                    Device thread (owns all I/O)         │
│  ─ sidebar, pages, theme              ─ DeviceManager                      │
│  ─ one widget per Capability          ─ drivers: hidpp · via · lamparray   │
│        ▲ DeviceEvent                  ─ hotplug (CM notifications)         │
│        └───────── channels ──────────►─ ProfileEngine (diff + apply)       │
│                     Command                                                │
│                                                                            │
│  winsys: tray · global hotkeys · foreground-app hook · SPI settings ·      │
│          autostart · Core Audio                                            │
└────────────────────────────────────────────────────────────────────────────┘
```

### The core idea: capabilities, not devices

A driver reports *what a device can do*. The UI has one component per capability and builds
each device page from that list. A new mouse that supports DPI + polling rate gets the same DPI
page as the G703 with no UI work.

```rust
pub enum Capability {
    Battery,                                    // %, charging, voltage
    Dpi        { stages: u8, min: u16, max: u16, step: u16, xy_split: bool },
    PollingRate{ options: Vec<u16> },           // Hz
    Lighting   { zones: Vec<Zone>, effects: Vec<Effect> },
    ButtonMap  { buttons: Vec<ButtonId> },
    Keymap     { layout: LayoutRef, layers: u8 },
    Actuation  { min_mm: f32, max_mm: f32, step_mm: f32, per_key: bool }, // HE
    RapidTrigger { min_mm: f32, max_mm: f32 },
    Dks, Socd,                                  // HE extras
    Sidetone   { max: u8 },
    Equalizer  { bands: Vec<u16>, onboard: bool },
    SleepTimer { options_min: Vec<u16> },
    OnboardProfiles { slots: u8 },
}

pub trait Driver: Send {
    fn identity(&self) -> &DeviceIdentity;          // name, fw, serial, link, kind
    fn capabilities(&self) -> &[Capability];
    fn get(&mut self, cap: CapId) -> Result<Value>;
    fn set(&mut self, cap: CapId, v: Value, persist: Persist) -> Result<()>;
    fn next_event(&mut self) -> Option<DeviceEvent>; // battery, wireless (dis)connect
}
// Drivers register a matcher: fn(&HidInfo) -> Option<Box<dyn Driver>>
```

`Persist::Volatile` (RAM, used for per-app switching) vs `Persist::Onboard` (flash, used for
"Save to device"). Onboard flash has limited write cycles, so automatic switching never writes flash.

---

## 5. Protocol drivers

### 5.1 Logitech HID++ 2.0 — G703, G733/G533, most Logitech G and MX devices
- Short (`0x10`, 7 B) and long (`0x11`, 20 B) reports on the vendor collection. LIGHTSPEED: receiver `0xFF`, devices on index 1–6.
- **Feature discovery** through Root (`0x0000`) → FeatureSet (`0x0001`). Any HID++ device gets whatever it supports.
- Features we use:

  | Feature | ID | Used for |
  |---|---|---|
  | DeviceName / FW version | `0x0005` / `0x0003` | header info |
  | Battery (status / voltage / unified) | `0x1000` / `0x1001` / `0x1004` | mice |
  | ADC measurement | `0x1F20` | headset battery (voltage → %, per-model curve) |
  | Adjustable DPI | `0x2201` (`0x2202` extended) | DPI stages |
  | Report rate | `0x8060` (`0x8061` extended) | polling rate |
  | LED effects | `0x8070` / `0x8071` | lighting |
  | Onboard profiles | `0x8100` | store settings **on the mouse** → nothing has to run in the background |
  | Reprogrammable controls v4 | `0x1B04` | button remap |
  | Sidetone / Equalizer | `0x8300` / `0x8310` | headset (EQ only if the feature is present, verify on G733) |
- Per-model quirks in `devices/*.toml`. Example: the G733 needs its own voltage → % curve (the generic curve reads far too low).
- References for protocol notes: libratbag (MIT), Solaar and HeadsetControl (GPL). We write our own implementation.

### 5.2 QMK / VIA raw HID — K10 HE and any VIA keyboard
- Usage page `0xFF60`, usage `0x61`, 32-byte reports. Standard VIA commands: protocol version, keymap get/set, layer count, buffer get/set, lighting get/set/save, macros.
- Layouts from VIA-style JSON. The K10 HE layout is bundled; other boards can be loaded from a file. **This alone covers hundreds of keyboards.**
- **Keychron HE extensions** (actuation point, rapid trigger, DKS, SOCD / snap tap, HE profiles): read the command set from Keychron's published QMK source (`Keychron/qmk_firmware`, K HE series) and confirm against the shipped firmware. This is a spike in Phase 3.

### 5.3 Windows Dynamic Lighting (LampArray) — generic RGB
- `Windows.Devices.Lights.LampArray` drives any HID LampArray device. Your G703 and G733 already expose one.
- Limitation: background control needs package identity (a sparse MSIX). Without it, it only works while Stipple is in the foreground. Native protocols (5.1 and 5.2) remain the main lighting path.

### 5.4 Generic fallback
- Any HID device appears with name, VID:PID and interfaces (diagnostics).
- Bluetooth devices: battery level from the Windows device property.
- *Stretch:* an OpenRGB SDK client to mirror lighting for devices OpenRGB already supports.

---

## 6. Profiles

```toml
# %APPDATA%\Stipple\profiles\valorant.toml
name   = "Valorant"
apps   = ["VALORANT-Win64-Shipping.exe"]
hotkey = "Ctrl+Alt+2"

[windows]
pointer_speed = 10
enhance_pointer_precision = false

[device."046D:C539/G703"]
dpi_stages   = [800, 1600]
dpi_active   = 0
polling_rate = 1000
lighting     = { effect = "static", color = "#FF5B1F" }

[device."3434:0EA1/K10HE"]
actuation_mm   = 1.2
rapid_trigger  = { press = 0.15, release = 0.15 }
```

- **Auto-switch** with `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)`. Event-driven, no polling. Matches by exe name and falls back to *Default*.
- **Apply = diff.** Only changed values are sent, so switching is instant and doesn't wear flash.
- Switch via tray menu, global hotkey, or the sidebar chip. Optional small on-screen toast.
- Import and export are just copying `.toml` files.

---

## 7. Windows settings page

| Group | Settings | API |
|---|---|---|
| Mouse | pointer speed 1–20, enhance pointer precision, scroll lines, swap buttons, double-click speed | `SystemParametersInfoW` (`SPI_SETMOUSESPEED`, `SPI_SETMOUSE`, `SPI_SETWHEELSCROLLLINES`), `SwapMouseButton`, `SetDoubleClickTime` |
| Keyboard | repeat delay, repeat rate | `SPI_SETKEYBOARDDELAY`, `SPI_SETKEYBOARDSPEED` |
| Audio | output/input volume, mute; default device (*stretch*) | Core Audio `IAudioEndpointVolume`; setting the default device needs the undocumented `IPolicyConfig` |
| Lighting | Dynamic Lighting conflict warning | Windows' own Dynamic Lighting can override device colors |

A profile can override any of these (e.g. turn off acceleration in games), and the previous values come back when you leave that profile.

---

## 8. App settings
- Launch at startup (`HKCU\…\Run`), start in tray, close button hides to tray or quits.
- Theme: dark / light / system · accent color · **dot-matrix intensity** (off / faint / normal) · reduce motion.
- Low-battery alert threshold (tray notification).
- **G HUB detection:** if `lghub*` is running, show a banner. Both apps talking to the same device will conflict. Stipple never kills or uninstalls anything on its own.
- Diagnostics: HID device tree, raw packet log (developer toggle), export a debug bundle.
- Profiles folder: open, import, export.

---

## 9. UI design

*Revised in v0.2 after the first mockup review: no dot-matrix numerals, fewer boxes, monochrome by default.*

- **Window** 1100 × 720 (min 860 × 560). No separate title bar: the logo sits at the top of the sidebar, and the breadcrumb and window controls share one row.
- **Layout:** left sidebar (240 px) with devices (name, link, battery), then Profiles / Windows / Settings. The G HUB notice and the active profile sit at the bottom. The main column is at most 1000 px wide.
- **Structure without boxes:** hairline dividers and spacing instead of cards. Each page has one large number (the hero), then plain setting rows: label and hint on the left, control on the right.
- **Monochrome by default.** The only color is the device lighting itself. An optional accent (Signal / Lime / Ice) is used only for active states.
- **Type:** Geist for all UI text, including big numbers at weight 300, 128 px, tight tracking and tabular figures. Geist Mono only for IDs, units, file names and hotkeys. Both are OFL fonts and get bundled into the exe.
- **Signature controls:**
  - **Dot sliders:** rows of dots with a thin marker. Each dot is a step; the actuation slider has 40 dots, one per 0.1 mm. DPI uses a log scale, so 100 / 400 / 1600 / 6400 / 25600 are evenly spaced.
  - **EQ:** a smooth curve through draggable band points.
  - **Keyboard:** the actuation heatmap uses tints of the accent color.
- **Background:** static dot matrix, 1 px dots on a 14 px grid at about 7.5 % opacity, fading from the top-left corner. It is drawn once and never animates.
- **Color (dark):** bg `#0B0B0A`, text `#EDEDEA`, secondary `#B5B5B0`, muted `#83837E`, hairline white 7.5 %, warning `#E5A73B`. The light theme mirrors these.
- **Motion:** 150 ms ease-out on toggles and tab changes only. Off with *reduce motion*.

Interactive mockup: see the published artifact link (in chat).

---

## 10. Repository layout

```
stipple/
├─ Cargo.toml                # workspace
├─ crates/
│  ├─ stipple-app/           # main.rs, ui/*.slint, tray, hotkeys
│  ├─ stipple-core/          # Capability model, DeviceManager, ProfileEngine, config
│  ├─ stipple-hid/           # hidapi wrapper, hotplug
│  ├─ stipple-winsys/        # SPI settings, foreground hook, autostart, audio, LampArray
│  └─ drivers/
│     ├─ hidpp/              # Logitech HID++ 1.0 / 2.0
│     ├─ via/                # QMK/VIA + keychron_he extension
│     └─ lamparray/          # Windows Dynamic Lighting
├─ devices/                  # *.toml descriptors: quirks, battery curves, layouts
└─ assets/                   # fonts (Inter, Doto), icons
```

---

## 11. Milestones

| # | Milestone | Done when |
|---|---|---|
| 0 | **Shell** | toolchain set, workspace builds, Slint window with sidebar, dot-matrix background, theme, fake devices |
| 1 | **HID foundation** | enumeration, hotplug, diagnostics page; we can talk to all three devices with G HUB closed |
| 2 | **HID++** | G703: battery, DPI stages, polling rate, LED, onboard profiles. G733: battery with curve, sidetone, lights, sleep timer, EQ if present |
| 3 | **VIA + Keychron HE** | K10 HE keymap and lighting, then actuation, rapid trigger, DKS, SOCD |
| 4 | **Profiles** | TOML profiles, per-app auto-switching, tray, hotkeys |
| 5 | **Windows settings** | mouse, keyboard and audio pages, plus per-profile overrides |
| 6 | **Polish and "any device"** | light theme, LampArray, Bluetooth battery, single-exe release, optional winget/scoop manifest |

---

## 12. What you lose by dropping G HUB (honest list)

- **DTS Headphone:X surround and G HUB's software EQ** run in G HUB's audio stack. We can't ship DTS. Alternatives: Windows Sonic (built in), Equalizer APO, or the headset's onboard EQ if feature `0x8310` is present.
- **Software-only macros and remaps** (anything onboard memory can't store) need Stipple running. We'd use `SendInput`, which is fine but not available while the app is closed.
- **Firmware updates.** Use Logitech's standalone firmware updater or Keychron Launcher when needed.
- **Keychron HE settings** depend on Keychron's extension protocol. A future firmware update could change it, so we version-check and refuse unknown versions rather than guess.
- G HUB and Stipple must not run at the same time.

---

## 13. Open questions

1. Name: keep *Stipple*?
2. G733 or G533, or both?
3. Background presence: tray app (needed for per-app profiles and macros), or "configure and quit" (zero RAM when closed)? *Recommendation:* tray, since it's under 15 MB.
4. License: open source (MIT/Apache-2.0) or private?
5. Accent color: signal orange, or something else?
