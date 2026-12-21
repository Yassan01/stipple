//! Game controllers. Xbox and other XInput pads go through Windows' XInput.
//! Sony's DualSense and DualShock 4 are read and driven over their own HID
//! reports, on USB or Bluetooth, laid out as Linux's hid-playstation driver
//! documents them.
//!
//! Nothing is read while it isn't needed: the battery once a minute, and
//! the buttons and sticks only while the controller's test page is open.

use crate::config::{Settings, Value};
use crate::devices::*;
use hidapi::HidDevice;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const SONY: u16 = 0x054C;
pub const MICROSOFT: u16 = 0x045E;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sony {
    DualSense,
    DualShock4,
}

/// Sony controllers Stipple drives, by product ID.
pub fn sony_model(pid: u16) -> Option<(Sony, &'static str)> {
    match pid {
        0x0CE6 => Some((Sony::DualSense, "DualSense")),
        0x0DF2 => Some((Sony::DualSense, "DualSense Edge")),
        0x05C4 | 0x09CC => Some((Sony::DualShock4, "DualShock 4")),
        0x0BA0 => Some((Sony::DualShock4, "DualShock 4 (USB adapter)")),
        _ => None,
    }
}

/// Places on a pad, in drawing order, with Xbox and PlayStation labels.
const PLACES: [(&str, &str, &str); 19] = [
    ("lt", "LT", "L2"),
    ("lb", "LB", "L1"),
    ("rt", "RT", "R2"),
    ("rb", "RB", "R1"),
    ("back", "View", "Create"),
    ("start", "Menu", "Options"),
    ("home", "Guide", "PS"),
    ("pad", "", "Touchpad"),
    ("mute", "", "Mute"),
    ("up", "Up", "Up"),
    ("down", "Down", "Down"),
    ("left", "Left", "Left"),
    ("right", "Right", "Right"),
    ("north", "Y", "Triangle"),
    ("west", "X", "Square"),
    ("east", "B", "Circle"),
    ("south", "A", "Cross"),
    ("ls", "L3", "L3"),
    ("rs", "R3", "R3"),
];

fn pad_for(sony: Option<Sony>, rumble: bool) -> Pad {
    let buttons = PLACES
        .iter()
        .filter(|(p, x, s)| match sony {
            None => !x.is_empty() && *p != "home", // XInput doesn't report Guide
            Some(Sony::DualShock4) => !s.is_empty() && *p != "mute",
            Some(Sony::DualSense) => !s.is_empty(),
        })
        .map(|&(p, x, s)| (p, if sony.is_some() { s } else { x }, false))
        .collect();
    Pad { buttons, rumble, ..Default::default() }
}

fn set_held(pad: &mut Pad, held: &[&str]) {
    for b in pad.buttons.iter_mut() {
        b.2 = held.contains(&b.0);
    }
}

/// The settings a controller keeps: light bar effect, color, brightness.
fn light_from(want: &Settings, l: &mut Light) {
    let Some(z) = l.per.first_mut() else { return };
    let get = |p: &str| want.get(&format!("light.1.{p}")).or_else(|| want.get(&format!("light.{p}")));
    if let Some(e) = get("effect").and_then(|v| v.str()) {
        z.effect = e.into();
    } else if get("color").is_some() || get("bright").is_some() {
        z.effect = "Static".into();
    }
    if let Some(c) = get("color").and_then(|v| v.str()) {
        let n = u32::from_str_radix(c.trim_start_matches('#'), 16).unwrap_or(0xFFFFFF);
        z.color = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
    }
    if let Some(b) = get("bright").and_then(|v| v.int()) {
        z.bright = b.clamp(0, 100) as u8;
    }
}

const BATTERY_EVERY: Duration = Duration::from_secs(60);
const PUBLISH_EVERY: Duration = Duration::from_millis(25);
const RUMBLE_FOR: Duration = Duration::from_millis(600);

// ---------- Sony ----------

struct Ps {
    dev: HidDevice,
    bt: bool,
    model: Sony,
    st: DevState,
    want: Settings,
    ctx: Arc<Ctx>,
    test_until: Option<Instant>,
    next_battery: Instant,
    rumble_until: Option<Instant>,
    published: Option<Instant>,
    dirty: bool,
    seq: u8,
    /// the DualSense's start-up light show has been switched off
    lightbar_ready: bool,
    dead: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn run_sony(dev: HidDevice, bt: bool, model: Sony, name: &str, key: String, vid: u16, pid: u16, rx: Receiver<Cmd>, ctx: Arc<Ctx>) {
    let mut st = DevState { key: key.clone(), vid, pid, kind: Kind::Controller, protocol: "HID".into(), ..Default::default() };
    st.name = name.into();
    st.link = if bt { "Bluetooth".into() } else { "USB".into() };
    st.meta = vec!["Controller".into(), st.link.clone(), format!("{vid:04X}:{pid:04X}")];
    st.pad = Some(pad_for(Some(model), true));
    st.light = Some(Light {
        zones: vec!["Light bar".into()],
        effects: vec!["Static".into(), "Off".into()],
        per: vec![ZoneLight { effects: vec!["Static".into(), "Off".into()], effect: String::new(), color: [0, 0, 255], bright: 100 }],
    });
    st.online = true;
    let want = ctx.settings(&key);
    let mut p = Ps {
        dev,
        bt,
        model,
        st,
        want,
        ctx,
        test_until: None,
        next_battery: Instant::now(),
        rumble_until: None,
        published: None,
        dirty: false,
        seq: 0,
        lightbar_ready: false,
        dead: false,
    };
    if bt {
        // Over Bluetooth both pads send short reports (no battery) until the
        // host asks for the calibration feature report.
        let mut f = [0u8; 64];
        f[0] = 0x05;
        let _ = p.dev.get_feature_report(&mut f);
    }
    p.reflect();
    p.read_battery();
    if p.has_light_settings() {
        p.write_output();
    }
    p.publish();
    loop {
        let now = Instant::now();
        let testing = p.test_until.is_some_and(|t| now < t);
        if p.st.pad.as_ref().is_some_and(|x| x.live) != testing {
            if let Some(x) = p.st.pad.as_mut() {
                x.live = testing;
            }
            p.publish();
        }
        let mut next = p.next_battery;
        if let Some(t) = p.rumble_until {
            next = next.min(t);
        }
        let wait = if testing { Duration::ZERO } else { next.saturating_duration_since(now) };
        match p.rx_wait(&rx, wait) {
            Some(Cmd::Set(k, v)) => p.set(k, v),
            Some(Cmd::Apply(s)) => {
                p.want = s;
                p.reflect();
                p.write_output();
                p.publish();
            }
            Some(Cmd::Test) => p.test_until = Some(Instant::now() + Duration::from_secs(2)),
            Some(Cmd::Poll) => p.next_battery = Instant::now(),
            Some(Cmd::Input) | None => {}
            Some(Cmd::Stop) => return,
        }
        if p.dead {
            return;
        }
        let now = Instant::now();
        if p.rumble_until.is_some_and(|t| t <= now) {
            p.rumble_until = None;
            p.write_output();
        }
        if testing {
            p.read_inputs();
        }
        if now >= p.next_battery {
            p.read_battery();
        }
        if p.dead {
            return;
        }
    }
}

impl Ps {
    /// A command, waiting up to `wait`; a closed channel means stop.
    fn rx_wait(&mut self, rx: &Receiver<Cmd>, wait: Duration) -> Option<Cmd> {
        match rx.recv_timeout(wait) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Cmd::Stop),
        }
    }

    fn publish(&mut self) {
        self.dirty = false;
        self.published = Some(Instant::now());
        self.ctx.publish(&mut self.st);
    }

    fn has_light_settings(&self) -> bool {
        self.want.keys().any(|k| k.starts_with("light."))
    }

    fn reflect(&mut self) {
        if let Some(l) = self.st.light.as_mut() {
            light_from(&self.want, l);
        }
    }

    fn set(&mut self, k: String, v: Value) {
        if k == "pad.rumble" {
            self.rumble_until = Some(Instant::now() + RUMBLE_FOR);
            self.write_output();
            return;
        }
        self.want.insert(k.clone(), v);
        if k.starts_with("light.") {
            self.reflect();
            self.write_output();
            self.publish();
        }
    }

    /// Where the shared part of an input report starts: after the report ID
    /// on USB, plus one byte (DualSense) or two (DualShock 4) on Bluetooth.
    /// None for the short Bluetooth report.
    fn base(&self, r: &[u8]) -> Option<usize> {
        match (self.model, r.first()?) {
            (Sony::DualSense, 0x01) if r.len() >= 64 => Some(1),
            (Sony::DualSense, 0x31) if r.len() >= 64 => Some(2),
            (Sony::DualShock4, 0x01) if r.len() >= 32 => Some(1),
            (Sony::DualShock4, 0x11) if r.len() >= 64 => Some(3),
            _ => None,
        }
    }

    /// The newest input report: everything Windows has queued, keeping the
    /// last full one.
    fn latest(&mut self, first_wait: i32) -> Option<Vec<u8>> {
        let mut buf = [0u8; 128];
        let mut last = None;
        let mut wait = first_wait;
        for _ in 0..64 {
            match self.dev.read_timeout(&mut buf, wait) {
                Ok(0) => break,
                Ok(n) => {
                    let r = buf[..n].to_vec();
                    if self.base(&r).is_some() || (r.first() == Some(&0x01) && n >= 10) {
                        last = Some(r);
                    }
                    wait = 0;
                }
                Err(_) => {
                    self.dead = true;
                    break;
                }
            }
        }
        last
    }

    fn read_battery(&mut self) {
        self.next_battery = Instant::now() + BATTERY_EVERY;
        let Some(r) = self.latest(250) else { return };
        let Some(b) = self.base(&r) else { return };
        let (pct, charging) = match self.model {
            Sony::DualSense => {
                let s = r[b + 52];
                let cap = (s & 0x0F) as u32 * 10 + 5;
                match s >> 4 {
                    0x0 => (cap.min(100), false),
                    0x1 => (cap.min(100), true),
                    0x2 => (100, false),
                    _ => return,
                }
            }
            Sony::DualShock4 => {
                let s = r[b + 29];
                let cap = (s & 0x0F) as u32;
                let cable = s & 0x10 != 0;
                if cap >= 10 {
                    (100, false)
                } else {
                    (cap * 10 + 5, cable)
                }
            }
        };
        let bat = Some(Bat { pct: pct as u8, charging, mv: 0 });
        if self.st.battery != bat {
            self.st.battery = bat;
            self.st.battery_src = "Reported by the controller in 10 % steps".into();
            self.publish();
        }
    }

    fn read_inputs(&mut self) {
        let Some(r) = self.latest(8) else { return };
        // the short Bluetooth report has the DualShock 4 layout
        let (b, ds_layout) = match self.base(&r) {
            Some(b) => (b, self.model == Sony::DualSense),
            None => (1, false),
        };
        let (lx, ly, rx, ry) = (r[b], r[b + 1], r[b + 2], r[b + 3]);
        let (l2, r2, b0, b1, b2) = if ds_layout { (r[b + 4], r[b + 5], r[b + 7], r[b + 8], r[b + 9]) } else { (r[b + 7], r[b + 8], r[b + 4], r[b + 5], r[b + 6]) };
        let axis = |v: u8| ((v as f32 - 127.5) / 127.5).clamp(-1.0, 1.0);
        let mut held = Vec::new();
        let hat = b0 & 0x0F;
        if matches!(hat, 7 | 0 | 1) {
            held.push("up");
        }
        if matches!(hat, 1..=3) {
            held.push("right");
        }
        if matches!(hat, 3..=5) {
            held.push("down");
        }
        if matches!(hat, 5..=7) {
            held.push("left");
        }
        for (bit, name) in [(4, "west"), (5, "south"), (6, "east"), (7, "north")] {
            if b0 & (1 << bit) != 0 {
                held.push(name);
            }
        }
        for (bit, name) in [(0, "lb"), (1, "rb"), (2, "lt"), (3, "rt"), (4, "back"), (5, "start"), (6, "ls"), (7, "rs")] {
            if b1 & (1 << bit) != 0 {
                held.push(name);
            }
        }
        for (bit, name) in [(0, "home"), (1, "pad"), (2, "mute")] {
            if b2 & (1 << bit) != 0 {
                held.push(name);
            }
        }
        let Some(pad) = self.st.pad.as_mut() else { return };
        let before = pad.clone();
        pad.sticks = [(axis(lx), -axis(ly)), (axis(rx), -axis(ry))];
        pad.triggers = [l2 as f32 / 255.0, r2 as f32 / 255.0];
        set_held(pad, &held);
        if *pad != before {
            self.dirty = true;
        }
        if self.dirty && self.published.is_none_or(|t| t.elapsed() >= PUBLISH_EVERY) {
            self.publish();
        }
    }

    /// One output report with the light bar (when Stipple sets it) and the
    /// rumble motors.
    fn write_output(&mut self) {
        let rumble = if self.rumble_until.is_some() { 0xC0u8 } else { 0 };
        let light = self.has_light_settings();
        let rgb = self.st.light.as_ref().and_then(|l| l.per.first()).map(|z| {
            if z.effect == "Off" {
                [0, 0, 0]
            } else {
                let b = z.bright.min(100) as u16;
                z.color.map(|c| (c as u16 * b / 100) as u8)
            }
        });
        let rgb = rgb.unwrap_or([0, 0, 255]);
        let ok = match self.model {
            Sony::DualSense => {
                if light && !self.lightbar_ready {
                    // first switch off the start-up light show, else the
                    // controller ignores the light bar
                    let mut c = [0u8; 47];
                    c[38] = 0x02; // valid flag 2: light bar setup
                    c[41] = 0x02; // light out
                    self.send_ds(&c);
                    self.lightbar_ready = true;
                }
                let mut c = [0u8; 47];
                c[0] = 0x03; // compatible vibration, haptics select
                c[2] = rumble; // right (light) motor
                c[3] = rumble; // left (heavy) motor
                c[38] = 0x04; // compatible vibration on newer firmware
                if light {
                    c[1] = 0x04; // light bar control
                    c[44..47].copy_from_slice(&rgb);
                }
                self.send_ds(&c)
            }
            Sony::DualShock4 => {
                let mut c = [0u8; 11];
                c[0] = 0x01 | if light { 0x02 } else { 0 }; // motors, light bar
                c[3] = rumble;
                c[4] = rumble;
                if light {
                    c[5..8].copy_from_slice(&rgb);
                }
                self.send_ds4(&c)
            }
        };
        crate::trace!("{} output (light {light}, rumble {}): {}", self.st.name, rumble != 0, if ok { "ok" } else { "failed" });
    }

    fn send_ds(&mut self, common: &[u8; 47]) -> bool {
        if self.bt {
            let mut r = [0u8; 78];
            r[0] = 0x31;
            r[1] = self.seq << 4;
            self.seq = (self.seq + 1) & 0x0F;
            r[2] = 0x10;
            r[3..50].copy_from_slice(common);
            let crc = bt_crc(&r[..74]);
            r[74..78].copy_from_slice(&crc.to_le_bytes());
            self.dev.write(&r).is_ok()
        } else {
            let mut r = [0u8; 48];
            r[0] = 0x02;
            r[1..48].copy_from_slice(common);
            self.dev.write(&r).is_ok()
        }
    }

    fn send_ds4(&mut self, common: &[u8; 11]) -> bool {
        if self.bt {
            let mut r = [0u8; 78];
            r[0] = 0x11;
            r[1] = 0xC0; // HID output, with CRC
            r[3..14].copy_from_slice(common);
            let crc = bt_crc(&r[..74]);
            r[74..78].copy_from_slice(&crc.to_le_bytes());
            self.dev.write(&r).is_ok()
        } else {
            let mut r = [0u8; 32];
            r[0] = 0x05;
            r[1..12].copy_from_slice(common);
            self.dev.write(&r).is_ok()
        }
    }
}

/// CRC-32 of a Bluetooth output report, seeded with its HID header byte 0xA2.
pub fn bt_crc(report: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in std::iter::once(&0xA2u8).chain(report) {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

// ---------- XInput ----------

mod xi {
    use windows_sys::Win32::UI::Input::XboxController::*;

    pub struct State {
        pub packet: u32,
        pub buttons: u16,
        pub lt: u8,
        pub rt: u8,
        pub sticks: [i16; 4],
    }

    pub fn state(slot: u32) -> Option<State> {
        let mut s: XINPUT_STATE = unsafe { std::mem::zeroed() };
        if unsafe { XInputGetState(slot, &mut s) } != 0 {
            return None;
        }
        let g = s.Gamepad;
        Some(State { packet: s.dwPacketNumber, buttons: g.wButtons as u16, lt: g.bLeftTrigger, rt: g.bRightTrigger, sticks: [g.sThumbLX, g.sThumbLY, g.sThumbRX, g.sThumbRY] })
    }

    /// (battery type, level): type 1 wired, 2 alkaline, 3 NiMH, 0xFF
    /// unknown; level 0 empty .. 3 full.
    pub fn battery(slot: u32) -> Option<(u8, u8)> {
        let mut b: XINPUT_BATTERY_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { XInputGetBatteryInformation(slot, BATTERY_DEVTYPE_GAMEPAD, &mut b) } != 0 {
            return None;
        }
        Some((b.BatteryType as u8, b.BatteryLevel as u8))
    }

    pub fn subtype(slot: u32) -> Option<u8> {
        let mut c: XINPUT_CAPABILITIES = unsafe { std::mem::zeroed() };
        if unsafe { XInputGetCapabilities(slot, XINPUT_FLAG_GAMEPAD, &mut c) } != 0 {
            return None;
        }
        Some(c.SubType as u8)
    }

    pub fn rumble(slot: u32, on: bool) {
        let v = if on { 40000 } else { 0 };
        let mut vib = XINPUT_VIBRATION { wLeftMotorSpeed: v, wRightMotorSpeed: v };
        unsafe { XInputSetState(slot, &mut vib) };
    }
}

/// The XInput slots (0..3) that have a controller now.
pub fn xinput_slots() -> Vec<u32> {
    (0..4).filter(|&s| xi::state(s).is_some()).collect()
}

pub fn run_xinput(slot: u32, key: String, rx: Receiver<Cmd>, ctx: Arc<Ctx>) {
    let kind = match xi::subtype(slot) {
        Some(2) => "wheel",
        Some(3) | Some(0x13) => "arcade stick",
        Some(4) => "flight stick",
        Some(6) | Some(7) | Some(0x0B) => "guitar",
        Some(8) => "drum kit",
        _ => "controller",
    };
    let mut st = DevState { key: key.clone(), kind: Kind::Controller, protocol: "XInput".into(), ..Default::default() };
    st.name = format!("Xbox {kind} {}", slot + 1);
    st.pad = Some(pad_for(None, true));
    st.online = true;
    let mut test_until: Option<Instant> = None;
    let mut rumble_until: Option<Instant> = None;
    let mut next_battery = Instant::now();
    let mut next_check = Instant::now();
    let mut last_packet = None;
    let mut published: Option<Instant> = None;
    let mut dirty = false;
    let publish = |st: &mut DevState, published: &mut Option<Instant>| {
        *published = Some(Instant::now());
        ctx.publish(st);
    };
    loop {
        let now = Instant::now();
        let testing = test_until.is_some_and(|t| now < t);
        if let Some(p) = st.pad.as_mut() {
            if p.live != testing {
                p.live = testing;
                dirty = true;
            }
        }
        let mut next = next_battery.min(next_check);
        if let Some(t) = rumble_until {
            next = next.min(t);
        }
        if dirty {
            // held back by PUBLISH_EVERY: due as soon as that is over
            next = next.min(published.map_or(now, |t| t + PUBLISH_EVERY));
        }
        let wait = if testing { Duration::from_millis(8) } else { next.saturating_duration_since(now) };
        match rx.recv_timeout(wait) {
            Ok(Cmd::Set(k, _)) if k == "pad.rumble" => {
                xi::rumble(slot, true);
                rumble_until = Some(Instant::now() + RUMBLE_FOR);
            }
            Ok(Cmd::Test) => test_until = Some(Instant::now() + Duration::from_secs(2)),
            Ok(Cmd::Poll) => next_battery = Instant::now(),
            Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => {
                xi::rumble(slot, false);
                return;
            }
            _ => {}
        }
        let now = Instant::now();
        if rumble_until.is_some_and(|t| t <= now) {
            rumble_until = None;
            xi::rumble(slot, false);
        }
        if testing || now >= next_check {
            next_check = now + Duration::from_secs(3);
            let Some(s) = xi::state(slot) else {
                // unplugged or switched off: gone from the list
                ctx.reg.remove(&key);
                return;
            };
            if testing && last_packet != Some(s.packet) {
                last_packet = Some(s.packet);
                if let Some(p) = st.pad.as_mut() {
                    let before = p.clone();
                    let mut held = Vec::new();
                    for (bit, name) in [
                        (0x0001, "up"),
                        (0x0002, "down"),
                        (0x0004, "left"),
                        (0x0008, "right"),
                        (0x0010, "start"),
                        (0x0020, "back"),
                        (0x0040, "ls"),
                        (0x0080, "rs"),
                        (0x0100, "lb"),
                        (0x0200, "rb"),
                        (0x1000, "south"),
                        (0x2000, "east"),
                        (0x4000, "west"),
                        (0x8000, "north"),
                    ] {
                        if s.buttons & bit != 0 {
                            held.push(name);
                        }
                    }
                    if s.lt > 30 {
                        held.push("lt");
                    }
                    if s.rt > 30 {
                        held.push("rt");
                    }
                    let ax = |v: i16| (v as f32 / 32767.0).clamp(-1.0, 1.0);
                    p.sticks = [(ax(s.sticks[0]), ax(s.sticks[1])), (ax(s.sticks[2]), ax(s.sticks[3]))];
                    p.triggers = [s.lt as f32 / 255.0, s.rt as f32 / 255.0];
                    set_held(p, &held);
                    if *p != before {
                        dirty = true;
                    }
                }
            }
        }
        if now >= next_battery {
            next_battery = now + BATTERY_EVERY;
            let (bat, link) = match xi::battery(slot) {
                Some((1, _)) => (None, "Wired"),
                Some((t, level)) if t != 0 => (Some(Bat { pct: [5, 25, 60, 100][level.min(3) as usize], charging: false, mv: 0 }), "Wireless"),
                _ => (None, "Wireless"),
            };
            if st.battery != bat || st.link != link {
                st.battery = bat;
                st.battery_src = "Reported by Windows (XInput) as empty, low, medium or full".into();
                st.link = link.into();
                st.meta = vec!["Controller".into(), link.into(), "XInput".into(), format!("Player {}", slot + 1)];
                dirty = true;
            }
        }
        if dirty && published.is_none_or(|t| t.elapsed() >= PUBLISH_EVERY) {
            dirty = false;
            publish(&mut st, &mut published);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn crc32_matches_zlib() {
        // CRC-32 of "123456789" is 0xCBF43926; here the 0xA2 seed comes first
        let mut crc = !0u32;
        for &b in b"123456789" {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        assert_eq!(!crc, 0xCBF4_3926);
        assert_ne!(super::bt_crc(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn pads_have_their_own_buttons() {
        let x = super::pad_for(None, true);
        assert!(x.buttons.iter().any(|b| b.0 == "south" && b.1 == "A"));
        assert!(!x.buttons.iter().any(|b| b.0 == "home" || b.0 == "pad"));
        let ds = super::pad_for(Some(super::Sony::DualSense), true);
        assert!(ds.buttons.iter().any(|b| b.0 == "mute"));
        let ds4 = super::pad_for(Some(super::Sony::DualShock4), true);
        assert!(!ds4.buttons.iter().any(|b| b.0 == "mute"));
        assert!(ds4.buttons.iter().any(|b| b.0 == "south" && b.1 == "Cross"));
    }
}

/// For --probe: each XInput slot with a controller, its subtype and battery.
pub fn xinput_report() -> String {
    let v: Vec<String> = xinput_slots().iter().map(|&s| format!("slot {s}: subtype {:?}, battery (type, level) {:?}", xi::subtype(s), xi::battery(s))).collect();
    if v.is_empty() { "none".into() } else { v.join("; ") }
}
