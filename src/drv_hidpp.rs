//! Device thread for one Logitech HID++ 2.0 device (mouse or headset).

use crate::config::{Settings, Value};
use crate::descriptor::Descriptor;
use crate::devices::*;
use crate::hid::Link;
use crate::hidpp::{feat, Error, Hidpp};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Our effect names and their HID++ effect ids.
const EFFECTS: [(&str, u16); 4] = [("Off", 0x0000), ("Static", 0x0001), ("Breathe", 0x000A), ("Cycle", 0x0003)];
const SPY: u16 = 0x8110;
const WIRELESS_STATUS: u16 = 0x1D4B;
/// G-keys. On headsets (G733, G535…) a short press of the power button is
/// one; diverted, it arrives here instead of being dropped, which is how
/// G HUB knows to read out the battery level.
const GKEYS: u16 = 0x8010;

/// What a headset button (G-key) can do. They are always handled by Stipple:
/// G-keys are handed over all at once, so the mute button has to be done here
/// too, by muting the microphone in Windows, which is what G HUB does.
pub const HEADSET_ACTIONS: [&str; 9] = ["Mic mute", "Battery level", "Play / pause", "Next track", "Previous track", "Volume up", "Volume down", "Mute sound", "Nothing"];
pub const BUTTON_ACTIONS: [&str; 15] = [
    "Default", "Middle click", "Back", "Forward", "DPI cycle", "DPI up", "DPI down", "DPI shift (hold)",
    "Play / pause", "Next track", "Previous track", "Volume up", "Volume down", "Mute", "Disabled",
];

struct Zone {
    index: u8,
    effects: Vec<(u8, u16)>,
}

struct Dev {
    h: Hidpp,
    st: DevState,
    want: Settings,
    ctx: Arc<Ctx>,
    led: Option<(u16, Vec<Zone>)>,
    led_taken: bool,
    /// 0x8071 lighting timers as the device has them: flags, dim s, off s
    power: Option<(u16, u16, u16)>,
    spy_on: bool,
    spy_mask: u16,
    shift_from: Option<u16>,
    dirty: Vec<String>,
    debounce: Option<Instant>,
    next_poll: Instant,
    inited: bool,
    onboard_stages: Option<(Vec<u16>, usize)>,
    gkeys_on: bool,
    gkey_mask: u16,
    last_say: Option<Instant>,
    last_warn: Option<Instant>,
    /// over a receiver or a wireless dongle (it has a battery)
    wireless: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn run(link: Link, idx: u8, key: String, vid: u16, pid: u16, conn: String, receiver: String, desc: Option<Arc<Descriptor>>, rx: Receiver<Cmd>, ctx: Arc<Ctx>) {
    // On a receiver, or a device file that says so. Not from the product ID:
    // Logitech's 0x0Axx range is all audio, wired headsets included.
    let wireless = idx != 0xFF || desc.as_ref().and_then(|d| d.link.as_deref()).is_some_and(|l| !l.to_ascii_lowercase().starts_with("usb"));
    let mut st = DevState { key: key.clone(), vid, pid, protocol: "HID++".into(), ..Default::default() };
    st.name = desc.as_ref().and_then(|d| d.name.clone()).unwrap_or_else(|| "Logitech device".into());
    st.link = desc.as_ref().and_then(|d| d.link.clone()).unwrap_or(conn.clone());
    st.kind = match desc.as_ref().and_then(|d| d.kind.as_deref()) {
        Some("mouse") => Kind::Mouse,
        Some("headset") => Kind::Headset,
        Some("keyboard") => Kind::Keyboard,
        _ => Kind::Other,
    };
    if !receiver.is_empty() {
        st.meta.push(receiver);
    } else {
        st.meta.push(conn);
    }
    st.desc = desc;
    let want = ctx.settings(&key);
    let mut d = Dev {
        h: Hidpp::new(link, idx),
        st,
        want,
        ctx,
        led: None,
        led_taken: false,
        power: None,
        spy_on: false,
        spy_mask: 0,
        shift_from: None,
        dirty: Vec::new(),
        debounce: None,
        next_poll: Instant::now(),
        inited: false,
        onboard_stages: None,
        gkeys_on: false,
        gkey_mask: 0,
        last_say: None,
        last_warn: None,
        wireless,
    };
    d.init();
    loop {
        let now = Instant::now();
        let mut until = d.next_poll;
        if let Some(t) = d.debounce {
            until = until.min(t);
        }
        match rx.recv_timeout(until.saturating_duration_since(now)) {
            Ok(Cmd::Set(k, v)) => d.set(k, v),
            Ok(Cmd::Apply(s)) => {
                d.want.extend(s);
                d.reflect();
                if d.st.online {
                    d.apply_all();
                }
                d.publish();
            }
            Ok(Cmd::Input) => d.input(),
            Ok(Cmd::Test) => {}
            Ok(Cmd::Poll) => d.poll(),
            Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => {
                crate::trace!("{} stopped", d.st.name);
                d.shutdown();
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        let now = Instant::now();
        if d.debounce.is_some_and(|t| t <= now) {
            d.debounce = None;
            d.flush();
        }
        if d.next_poll <= now {
            d.poll();
        }
        if d.h.link.dead.get() {
            return;
        }
    }
}

fn hz(ms: u8) -> u16 {
    if ms == 0 {
        0
    } else {
        1000 / ms as u16
    }
}

fn parse_color(s: &str) -> [u8; 3] {
    let n = u32::from_str_radix(s.trim_start_matches('#'), 16).unwrap_or(0xFFFFFF);
    [(n >> 16) as u8, (n >> 8) as u8, n as u8]
}

impl Dev {
    fn publish(&mut self) {
        self.ctx.publish(&mut self.st);
    }

    fn offline(&mut self, why: &str) {
        if self.st.online || self.st.status != why {
            self.st.online = false;
            self.st.status = why.into();
            self.publish();
        }
        self.next_poll = Instant::now() + Duration::from_secs(20);
    }

    fn software(&self) -> bool {
        self.want.get("software").and_then(|v| v.bool()).unwrap_or_else(|| self.ctx.software_mode())
    }

    fn init(&mut self) {
        self.next_poll = Instant::now() + Duration::from_secs(120);
        let ver = match self.h.ping() {
            Ok(v) => v,
            Err(Error::Receiver(_)) | Err(Error::Timeout) => return self.offline("Asleep or switched off"),
            Err(_) => return self.offline("Not responding"),
        };
        let was_waiting = self.st.status == "Asleep or switched off";
        // look every feature up again: answers given while it was asleep don't count
        self.h.forget();
        self.st.online = true;
        self.st.status.clear();
        // a device that slept or reconnected has forgotten who controls its LEDs
        self.led_taken = false;
        if self.st.desc.as_ref().and_then(|d| d.name.as_ref()).is_none() {
            if let Ok(n) = self.h.name() {
                self.st.name = n;
            }
        }
        if self.h.has(feat::FW_VERSION) {
            // read only: entities, product IDs, update mode
            self.st.fwinfo = self.h.fw_info().ok();
            let app = self.st.fwinfo.as_ref().and_then(|i| i.app_entity);
            if let Ok(fw) = self.h.firmware() {
                let running = app.and_then(|i| fw.get(i as usize)).or_else(|| fw.iter().find(|f| f.0 == 0));
                if let Some((_, s)) = running {
                    self.st.firmware = s.clone();
                }
            }
        }
        let has_dpi = self.h.has(feat::ADJUSTABLE_DPI);
        let has_side = self.h.has(feat::SIDETONE);
        if self.st.kind == Kind::Other {
            self.st.kind = if has_dpi { Kind::Mouse } else if has_side { Kind::Headset } else { Kind::Other };
        }
        let kind = match self.st.kind {
            Kind::Mouse => "Mouse",
            Kind::Headset => "Headset",
            Kind::Keyboard => "Keyboard",
            Kind::Controller => "Controller",
            Kind::Other => "Device",
        };
        let place = self.st.meta.first().cloned().unwrap_or_default();
        self.st.meta = vec![kind.into(), place, format!("{:04X}:{:04X}", self.st.vid, self.st.pid), format!("HID++ {}.{}", ver.0, ver.1)];
        if !self.st.firmware.is_empty() {
            self.st.meta.push(self.st.firmware.clone());
        }
        // A wireless headset's dongle answers on its own while the headset is
        // off or still connecting, but every feature call fails. Setting up
        // then would leave out lighting and buttons for good; wait for the
        // battery to answer and set up again at the next check.
        if !self.read_battery() {
            if !was_waiting {
                crate::trace!("{} not answering yet, setting up later", self.st.name);
            }
            return self.offline("Asleep or switched off");
        }

        if has_dpi {
            let mut m = Mouse::default();
            if let Ok(i) = self.h.dpi() {
                m.min = i.min;
                m.max = i.max;
                m.step = i.step.max(1);
                if i.step == 0 && !i.list.is_empty() {
                    m.step = 50;
                }
            }
            if self.h.has(feat::REPORT_RATE) {
                if let Ok((list, cur)) = self.h.report_rate() {
                    m.rates = list.iter().map(|&ms| hz(ms)).collect();
                    m.rates.sort();
                    m.rate = hz(cur);
                }
            }
            if self.h.has(feat::ONBOARD_PROFILES) {
                self.read_onboard(&mut m);
            }
            let names = self.st.desc.as_ref().map(|d| d.buttons.clone()).unwrap_or_default();
            let count = if self.h.has(SPY) { self.h.call(SPY, 0, &[]).map(|r| r[0]).unwrap_or(0) as usize } else { 0 };
            for b in 0..count.max(names.len()).min(16) {
                let n = names.get(b).cloned().unwrap_or_else(|| format!("Button {}", b + 1));
                m.buttons.push((n, String::new()));
            }
            self.st.mouse = Some(m);
        }
        if has_side || self.h.has(feat::EQUALIZER) {
            let mut hs = Headset::default();
            if has_side {
                hs.sidetone = self.h.sidetone().ok();
            }
            if self.h.has(feat::EQUALIZER) {
                hs.eq = self.read_eq();
            }
            if self.h.has(GKEYS) {
                let n = self.h.call(GKEYS, 0, &[]).map(|r| r[0]).unwrap_or(0).min(8) as usize;
                let names = self.st.desc.as_ref().map(|d| d.keys.clone()).unwrap_or_default();
                hs.keys = (0..n).map(|i| (names.get(i).cloned().unwrap_or_else(|| format!("G{}", i + 1)), String::new())).collect();
                hs.voice = Some(true);
            }
            self.st.headset = Some(hs);
        }
        self.read_led();
        if self.led.is_none() && self.has_led() {
            crate::trace!("{} lighting: no answer, trying again at the next check", self.st.name);
        }
        self.read_timers();
        if was_waiting {
            crate::trace!("{} answering again, set up (lighting {})", self.st.name, if self.led.is_some() { "ok" } else { "none" });
        }
        // Nothing at all found: maybe the dongle of a wireless headset Stipple
        // has no device file for, saying "absent" to everything while the
        // headset is off. Shown, but looked up again until something turns up.
        let bare = self.st.battery.is_none() && self.st.mouse.is_none() && self.st.headset.is_none() && self.led.is_none();
        self.inited = !bare;
        self.next_poll = Instant::now() + if bare { Duration::from_secs(20) } else { self.poll_every() };
        self.reflect();
        self.apply_all();
        self.publish();
    }

    fn read_battery(&mut self) -> bool {
        let src = [
            (feat::UNIFIED_BATTERY, "HID++ 0x1004 · battery level"),
            (feat::BATTERY_STATUS, "HID++ 0x1000 · battery level"),
            (feat::BATTERY_VOLTAGE, "HID++ 0x1001 · battery voltage"),
            (feat::ADC_MEASUREMENT, "HID++ 0x1F20 · ADC measurement"),
        ];
        match self.h.battery() {
            Ok(b) => {
                self.st.battery = Some(Bat { pct: b.pct, charging: b.charging, mv: b.mv });
                if let Some((_, s)) = src.iter().find(|(f, _)| self.h.version_of(*f) > 0 || matches!(self.h.feature(*f), Ok(i) if i > 0)) {
                    self.st.battery_src = s.to_string();
                }
                true
            }
            // No battery feature: fine for a wired device. Anything wireless has
            // one, so there it means the dongle is answering for a headset that
            // is off or still connecting.
            Err(Error::Proto(9)) | Err(Error::Proto(6)) => !self.wireless,
            Err(_) => false,
        }
    }

    fn read_onboard(&mut self, m: &mut Mouse) {
        let mode = self.h.onboard_mode().unwrap_or(1);
        m.software = mode == 2;
        // first enabled profile from the directory in sector 0
        let Ok(dir) = self.h.call(feat::ONBOARD_PROFILES, 5, &[0, 0, 0, 0]) else { return };
        let mut sector = None;
        for e in dir.chunks(4) {
            if e[0] == 0xFF {
                break;
            }
            if e[2] != 0 {
                sector = Some(u16::from_be_bytes([e[0], e[1]]));
                break;
            }
        }
        let Some(sec) = sector else { return };
        let Ok(p) = self.h.call(feat::ONBOARD_PROFILES, 5, &[(sec >> 8) as u8, sec as u8, 0, 0]) else { return };
        let stages: Vec<u16> = (0..5).map(|i| u16::from_le_bytes([p[3 + i * 2], p[4 + i * 2]])).filter(|&v| v != 0 && v != 0xFFFF).collect();
        if stages.is_empty() {
            return;
        }
        let def = (p[1] as usize).min(stages.len() - 1);
        let txt: Vec<String> = stages.iter().map(|v| v.to_string()).collect();
        m.onboard = Some(format!("{} dpi · {} Hz", txt.join(" · "), hz(p[0])));
        self.onboard_stages = Some((stages, def));
    }

    fn read_eq(&mut self) -> Option<Eq> {
        let info = self.h.call(feat::EQUALIZER, 0, &[]).ok()?;
        let n = info[0].min(16) as usize;
        let range = info[1] as i8;
        let mut eq = Eq { min: if info[3] != 0 { info[3] as i8 } else { -range }, max: if info[4] != 0 { info[4] as i8 } else { range }, ..Default::default() };
        let mut start = 0;
        while eq.freqs.len() < n {
            let r = self.h.call(feat::EQUALIZER, 1, &[start as u8]).ok()?;
            for i in 0..7 {
                if eq.freqs.len() >= n {
                    break;
                }
                eq.freqs.push(u16::from_be_bytes([r[1 + i * 2], r[2 + i * 2]]));
            }
            start += 7;
        }
        let g = self.h.call(feat::EQUALIZER, 2, &[0]).ok()?;
        eq.gains = (0..n).map(|i| g[1 + i] as i8).collect();
        Some(eq)
    }

    fn has_led(&mut self) -> bool {
        self.h.has(feat::COLOR_LED_EFFECTS) || self.h.has(feat::RGB_EFFECTS)
    }

    fn read_led(&mut self) {
        // A wireless headset sometimes misses a request right after it
        // connects; ask up to three times so the lighting tab doesn't vanish.
        fn ask(h: &mut Hidpp, f: u16, func: u8, p: &[u8]) -> Result<[u8; 16], Error> {
            let mut r = h.call(f, func, p);
            for _ in 0..2 {
                if !matches!(r, Err(Error::Timeout)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
                r = h.call(f, func, p);
            }
            r
        }
        let names = self.st.desc.as_ref().map(|d| d.zones.clone()).unwrap_or_default();
        let mut zones = Vec::new();
        let mut zone_names = Vec::new();
        let f;
        if self.h.has(feat::COLOR_LED_EFFECTS) {
            f = feat::COLOR_LED_EFFECTS;
            let Ok(info) = ask(&mut self.h, f, 0, &[]) else { return };
            for z in 0..info[0].min(8) {
                let Ok(zi) = ask(&mut self.h, f, 1, &[z]) else { continue };
                let mut eff = Vec::new();
                for e in 0..zi[3].min(16) {
                    if let Ok(ei) = ask(&mut self.h, f, 2, &[z, e]) {
                        eff.push((e, u16::from_be_bytes([ei[2], ei[3]])));
                    }
                }
                zone_names.push(names.get(z as usize).cloned().unwrap_or_else(|| loc_name(u16::from_be_bytes([zi[1], zi[2]]))));
                zones.push(Zone { index: z, effects: eff });
            }
        } else if self.h.has(feat::RGB_EFFECTS) {
            f = feat::RGB_EFFECTS;
            let Ok(info) = ask(&mut self.h, f, 0, &[0xFF, 0xFF, 0]) else { return };
            for z in 0..info[2].min(8) {
                let Ok(zi) = ask(&mut self.h, f, 0, &[z, 0xFF, 0]) else { continue };
                let mut eff = Vec::new();
                for e in 0..zi[4].min(16) {
                    if let Ok(ei) = ask(&mut self.h, f, 0, &[z, e, 0]) {
                        eff.push((e, u16::from_be_bytes([ei[2], ei[3]])));
                    }
                }
                zone_names.push(names.get(z as usize).cloned().unwrap_or_else(|| loc_name(u16::from_be_bytes([zi[2], zi[3]]))));
                zones.push(Zone { index: z, effects: eff });
            }
        } else {
            return;
        }
        if zones.is_empty() {
            return;
        }
        let has = |z: &Zone, id: u16| z.effects.iter().any(|e| e.1 == id);
        let effects = EFFECTS.iter().filter(|(_, id)| zones.iter().all(|z| has(z, *id))).map(|(n, _)| n.to_string()).collect();
        let per = zones
            .iter()
            .map(|z| ZoneLight {
                effects: EFFECTS.iter().filter(|(_, id)| has(z, *id)).map(|(n, _)| n.to_string()).collect(),
                effect: String::new(),
                color: [255, 255, 255],
                bright: 100,
            })
            .collect();
        self.st.light = Some(Light { zones: zone_names, effects, per });
        self.led = Some((f, zones));
    }

    /// The lighting timers of 0x8071 (fn 7): idle time before the lighting
    /// dims and before it goes dark. The device counts them itself, as long
    /// as it keeps power modes (see apply_light). These are what G HUB calls
    /// power saving; the mouse's own sleep isn't adjustable.
    fn read_timers(&mut self) {
        self.st.timers.clear();
        self.power = None;
        if !self.h.has(feat::RGB_EFFECTS) {
            return;
        }
        // [selector, flags (2), dim (2), off (2)], big endian seconds
        let Ok(r) = self.h.call(feat::RGB_EFFECTS, 7, &[0, 0, 0]) else { return };
        let be = |i: usize| u16::from_be_bytes([r[i], r[i + 1]]);
        let (flags, dim, off) = (be(1), be(3), be(5));
        self.power = Some((flags, dim, off));
        // 0 (never) only where the device has it already, which shows that it
        // takes it
        let never = |v: &[u32], cur: u16| if cur == 0 { [v, &[0]].concat() } else { v.to_vec() };
        self.st.timers = vec![
            Timer::new("dim", "Lighting dims after", "Idle time before the lighting dims to save battery. Saved in the mouse, so it holds without Stipple.", dim as u32, &never(&[30, 60, 120, 300, 600], dim)),
            Timer::new(
                "off",
                "Lighting turns off after",
                "Idle time before the lighting turns off (G HUB calls it sleep). Saved in the mouse too. When the mouse itself sleeps is up to its firmware.",
                off as u32,
                &never(&[60, 300, 600, 1800, 3600], off),
            ),
        ];
    }

    fn apply_timers(&mut self) {
        let Some((flags, dim, off)) = self.power else { return };
        let get = |id: &str, cur: u16| self.st.timers.iter().find(|t| t.id == id).map_or(cur, |t| t.secs.min(0xFFFF) as u16);
        let (d, o) = (get("dim", dim), get("off", off));
        if (d, o) != (dim, off) {
            let mut p = vec![1u8];
            for v in [flags, d, o] {
                p.extend_from_slice(&v.to_be_bytes());
            }
            let ok = self.h.call(feat::RGB_EFFECTS, 7, &p).is_ok();
            crate::trace!("{} lighting timers {d} s / {o} s: {}", self.st.name, if ok { "ok" } else { "failed" });
            if ok {
                self.power = Some((flags, d, o));
            }
        }
        self.store_timers(d, o);
    }

    /// Save the lighting timers in the mouse's onboard profiles too, as G HUB
    /// does. Each switch between onboard and host mode reloads them from the
    /// profile, so a change made only through 0x8071 is lost when Stipple
    /// quits or the mouse powers up again. A profile keeps them at bytes
    /// 28-31 (dim, off; little endian). A sector whose CRC doesn't check out
    /// as read is left alone.
    fn store_timers(&mut self, d: u16, o: u16) {
        if !self.h.has(feat::ONBOARD_PROFILES) {
            return;
        }
        let want = [d.to_le_bytes(), o.to_le_bytes()].concat();
        // enabled user profiles, from the directory in sector 0
        let mut secs = Vec::new();
        'dir: for off in (0..64u16).step_by(16) {
            let Ok(r) = self.h.call(feat::ONBOARD_PROFILES, 5, &[0, 0, (off >> 8) as u8, off as u8]) else { return };
            for e in r.chunks(4) {
                let sec = u16::from_be_bytes([e[0], e[1]]);
                if sec == 0xFFFF {
                    break 'dir;
                }
                if e[2] != 0 && sec != 0 && sec < 0x100 {
                    secs.push(sec);
                }
            }
        }
        for sec in secs {
            // bytes 16..32 hold the timers: one read when nothing changed
            match self.h.call(feat::ONBOARD_PROFILES, 5, &[(sec >> 8) as u8, sec as u8, 0, 16]) {
                Ok(r) if r[12..16] == want[..] => continue,
                Ok(_) => {}
                Err(_) => return,
            }
            let Ok(size) = self.h.sector_size() else { return };
            let Ok(mut s) = self.h.read_sector(sec, size) else { return };
            if size < 34 || !crate::hidpp::sector_ok(&s) {
                crate::trace!("{} profile {sec:04X}: unexpected contents, timers not saved", self.st.name);
                continue;
            }
            s[28..32].copy_from_slice(&want);
            let crc = crate::hidpp::crc_ccitt(&s[..size - 2]);
            s[size - 2..].copy_from_slice(&crc.to_be_bytes());
            let ok = self.h.write_sector(sec, &s).is_ok() && self.h.read_sector(sec, size).is_ok_and(|b| b == s);
            crate::trace!("{} profile {sec:04X} lighting timers {d} s / {o} s: {}", self.st.name, if ok { "saved" } else { "failed" });
        }
    }

    /// Copy wanted settings into the published state.
    fn reflect(&mut self) {
        let w = &self.want;
        let sw = self.software();
        for t in self.st.timers.iter_mut() {
            if let Some(s) = w.get(&format!("sleep.{}", t.id)).and_then(|v| v.int()) {
                t.secs = s.clamp(0, 0xFFFF) as u32;
            }
        }
        if let Some(m) = &mut self.st.mouse {
            let (def_stages, def_stage) = self.onboard_stages.clone().unwrap_or((vec![400, 800, 1600, 3200, 6400], 1));
            m.stages = w.get("dpi.stages").and_then(|v| v.list()).map(|l| l.iter().map(|&x| x.clamp(50, 65535) as u16).collect()).filter(|v: &Vec<u16>| !v.is_empty()).unwrap_or(def_stages);
            m.stage = w.get("dpi.stage").and_then(|v| v.int()).map(|x| x.max(0) as usize).unwrap_or(def_stage).min(m.stages.len() - 1);
            if let Some(r) = w.get("rate").and_then(|v| v.int()) {
                if m.rates.contains(&(r as u16)) {
                    m.rate = r as u16;
                }
            }
            m.software = sw;
            for (i, b) in m.buttons.iter_mut().enumerate() {
                b.1 = w.get(&format!("button.{}", i + 1)).and_then(|v| v.str()).map(String::from).unwrap_or_else(|| default_action(i).into());
            }
        }
        if let Some(l) = &mut self.st.light {
            for (z, zl) in l.per.iter_mut().enumerate() {
                // the zone's own setting, else the one for every zone
                let get = |p: &str| w.get(&format!("light.{}.{p}", z + 1)).or_else(|| w.get(&format!("light.{p}")));
                if let Some(e) = get("effect").and_then(|v| v.str()) {
                    zl.effect = e.into();
                } else if get("bright").is_some() || get("color").is_some() {
                    // a brightness or color on its own means a steady light
                    zl.effect = "Static".into();
                }
                if let Some(c) = get("color").and_then(|v| v.str()) {
                    zl.color = parse_color(c);
                }
                if let Some(b) = get("bright").and_then(|v| v.int()) {
                    zl.bright = b.clamp(0, 100) as u8;
                }
            }
        }
        let desc = self.st.desc.clone();
        if let Some(hs) = &mut self.st.headset {
            if let Some(s) = w.get("sidetone").and_then(|v| v.int()) {
                hs.sidetone = Some(s.clamp(0, 100) as u8);
            }
            for (i, k) in hs.keys.iter_mut().enumerate() {
                k.1 = w
                    .get(&format!("key.{}", i + 1))
                    .and_then(|v| v.str())
                    .filter(|a| HEADSET_ACTIONS.contains(a))
                    .map(String::from)
                    .unwrap_or_else(|| default_key(desc.as_deref(), i).into());
            }
            if hs.voice.is_some() {
                hs.voice = Some(w.get("voice").and_then(|v| v.bool()).unwrap_or(true));
            }
            if let Some(eq) = &mut hs.eq {
                if let Some(g) = w.get("eq").and_then(|v| v.list()) {
                    if g.len() == eq.gains.len() {
                        eq.gains = g.iter().map(|&x| x.clamp(eq.min as i64, eq.max as i64) as i8).collect();
                    }
                }
                eq.preset = w.get("eq.preset").and_then(|v| v.str()).unwrap_or("Custom").into();
            }
        }
    }

    fn set(&mut self, k: String, v: Value) {
        self.want.insert(k.clone(), v);
        self.reflect();
        self.publish();
        if !self.dirty.contains(&k) {
            self.dirty.push(k);
        }
        self.debounce = Some(Instant::now() + Duration::from_millis(70));
    }

    fn flush(&mut self) {
        if !self.st.online {
            self.dirty.clear();
            return;
        }
        let keys = std::mem::take(&mut self.dirty);
        let mut light = false;
        for k in keys {
            match k.as_str() {
                "dpi.stages" | "dpi.stage" => self.apply_dpi(),
                "rate" => self.apply_rate(),
                "software" => self.apply_all(),
                "sidetone" => {
                    if let Some(s) = self.st.headset.as_ref().and_then(|h| h.sidetone) {
                        let _ = self.h.set_sidetone(s);
                    }
                }
                "eq" | "eq.preset" => self.apply_eq(),
                k if k.starts_with("light.") => light = true,
                k if k.starts_with("button.") => self.apply_buttons(),
                k if k.starts_with("sleep.") => self.apply_timers(),
                _ => {}
            }
        }
        if light {
            self.apply_light();
        }
    }

    fn apply_all(&mut self) {
        if self.st.mouse.is_some() && self.h.has(feat::ONBOARD_PROFILES) {
            let want = if self.software() { 2 } else { 1 };
            if self.h.onboard_mode().ok() != Some(want) {
                let _ = self.h.set_onboard_mode(want);
            }
        }
        self.apply_dpi();
        self.apply_rate();
        self.apply_buttons();
        if self.want.contains_key("sidetone") {
            if let Some(s) = self.st.headset.as_ref().and_then(|h| h.sidetone) {
                let _ = self.h.set_sidetone(s);
            }
        }
        if self.want.contains_key("eq") {
            self.apply_eq();
        }
        self.apply_gkeys();
        if self.want.keys().any(|k| k.starts_with("light.")) {
            self.apply_light();
        }
        if self.want.keys().any(|k| k.starts_with("sleep.")) {
            self.apply_timers();
        }
    }

    /// Take the headset's G-keys (mute and power button). The device only
    /// hands them over all together, so from here on Stipple does what each
    /// one does; shutdown() gives them back.
    fn apply_gkeys(&mut self) {
        if self.st.headset.as_ref().is_none_or(|h| h.keys.is_empty()) {
            return;
        }
        let r = self.h.call(GKEYS, 2, &[1]);
        if r.is_err() || !self.gkeys_on {
            crate::trace!("{} take G-keys: {}", self.st.name, if r.is_ok() { "ok" } else { "failed" });
        }
        if r.is_ok() {
            self.gkeys_on = true;
            self.gkey_mask = 0;
        }
    }

    /// A headset button was pressed.
    fn gkey(&mut self, i: usize) {
        let Some(hs) = &self.st.headset else { return };
        let Some((_, action)) = hs.keys.get(i) else { return };
        crate::trace!("{} key {} -> {action:?}", self.st.name, i + 1);
        // a headset that beeps on mute by itself gets no tones from Stipple too
        let beeps = self.st.desc.as_ref().is_some_and(|d| d.beeps_on_mute);
        let speak = hs.voice == Some(true) && !beeps;
        let hint = crate::audio::hint(&self.st.name);
        use crate::winsys::media;
        match action.as_str() {
            "Mic mute" => crate::audio::toggle_mic(hint, speak),
            "Battery level" => self.announce(),
            "Play / pause" => media(0xB3),
            "Next track" => media(0xB0),
            "Previous track" => media(0xB1),
            "Volume up" => media(0xAF),
            "Volume down" => media(0xAE),
            "Mute sound" => media(0xAD),
            _ => {}
        }
    }

    /// Reads the battery out loud, like G HUB does on a power-button press.
    fn announce(&mut self) {
        if self.last_say.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return;
        }
        self.last_say = Some(Instant::now());
        if self.read_battery() {
            self.publish();
        }
        crate::trace!("{} battery {:?}", self.st.name, self.st.battery);
        let Some(b) = self.st.battery else { return };
        crate::audio::prompt(crate::audio::Prompt::Battery(b.pct), crate::audio::hint(&self.st.name));
    }

    /// G HUB's automatic warning: under 5 %, not charging, every 15 minutes.
    fn battery_warning(&mut self) {
        let Some(b) = self.st.battery else { return };
        if self.st.headset.as_ref().is_none_or(|h| h.voice != Some(true)) || b.charging || b.pct > 5 {
            return;
        }
        if self.last_warn.is_some_and(|t| t.elapsed() < Duration::from_secs(15 * 60)) {
            return;
        }
        self.last_warn = Some(Instant::now());
        crate::audio::prompt(crate::audio::Prompt::BatteryLow, crate::audio::hint(&self.st.name));
    }

    fn apply_dpi(&mut self) {
        if !self.software() {
            return;
        }
        if let Some(m) = &self.st.mouse {
            if let Some(&dpi) = m.stages.get(m.stage) {
                let _ = self.h.set_dpi(dpi);
            }
        }
    }

    fn apply_rate(&mut self) {
        if !self.software() {
            return;
        }
        if let Some(m) = &self.st.mouse {
            if m.rate > 0 && self.want.contains_key("rate") {
                let _ = self.h.set_report_rate((1000 / m.rate).max(1) as u8);
            }
        }
    }

    /// Buttons with an action other than Default are taken away from the
    /// mouse and handled here, through button spy notifications.
    fn apply_buttons(&mut self) {
        let Some(m) = &self.st.mouse else { return };
        if !self.h.has(SPY) {
            return;
        }
        let sw = self.software();
        let need_spy = sw && m.buttons.iter().any(|b| b.1 != "Default");
        // remap table: button n → n, or 0 when Stipple handles it (never 1 and 2)
        let mut remap = [0u8; 16];
        for (i, b) in m.buttons.iter().enumerate().take(16) {
            let native = i < 2 || b.1 == "Default" || !sw;
            remap[i] = if native { (i + 1) as u8 } else { 0 };
        }
        if let Ok(cur) = self.h.call(SPY, 3, &[]) {
            if cur[..m.buttons.len().min(16)] != remap[..m.buttons.len().min(16)] {
                let _ = self.h.call(SPY, 4, &remap);
            }
        }
        if need_spy {
            let _ = self.h.call(SPY, 1, &[]);
            self.spy_on = true;
        } else if self.spy_on {
            let _ = self.h.call(SPY, 2, &[]);
            self.spy_on = false;
        }
    }

    fn apply_eq(&mut self) {
        if let Some(eq) = self.st.headset.as_ref().and_then(|h| h.eq.as_ref()) {
            let mut p = vec![0x02u8];
            p.extend(eq.gains.iter().map(|&g| g as u8));
            let _ = self.h.call(feat::EQUALIZER, 3, &p);
        }
    }

    fn apply_light(&mut self) {
        let Some(l) = self.st.light.clone() else { return };
        let Some((f, zones)) = &self.led else { return };
        let f = *f;
        // per zone: (zone index, the zone's index for the effect, params);
        // zones Stipple hasn't set, or that lack the effect, are left alone
        let mut writes = Vec::new();
        for (z, zl) in zones.iter().zip(&l.per) {
            let Some(&(_, id)) = EFFECTS.iter().find(|(n, _)| *n == zl.effect) else { continue };
            let Some(&(ei, _)) = z.effects.iter().find(|e| e.1 == id) else { continue };
            let b = zl.bright.min(100);
            let sc = |c: u8| ((c as u16 * b as u16) / 100) as u8;
            let mut params = [0u8; 10];
            match id {
                0x0001 => params[..3].copy_from_slice(&[sc(zl.color[0]), sc(zl.color[1]), sc(zl.color[2])]),
                0x000A => {
                    params[..3].copy_from_slice(&zl.color);
                    params[3..5].copy_from_slice(&4000u16.to_be_bytes());
                    params[6] = b.max(1);
                }
                0x0003 => {
                    params[5..7].copy_from_slice(&8000u16.to_be_bytes());
                    params[7] = b.max(1);
                }
                _ => {}
            }
            writes.push((z.index, ei, params));
        }
        if writes.is_empty() {
            return;
        }
        if !self.led_taken {
            // Take LED control from the device first; until then it ignores
            // effect writes. 0x8071: SetSWControl(clusters, no events). G HUB
            // also takes the power modes (3) and dims the lighting itself on
            // the idle events; left to the device, it runs its own timers.
            // 0x8070: LED control = software.
            let ok = if f == feat::RGB_EFFECTS { self.h.call(f, 5, &[1, 1, 0]) } else { self.h.call(f, 8, &[1]) };
            crate::trace!("{} take lighting: {}", self.st.name, match &ok { Ok(_) => "ok".to_string(), Err(e) => format!("{e:?}") });
            self.led_taken = ok.is_ok();
        }
        for (zi, ei, params) in writes {
            // [zone, effect index, 10 params] (+ 0x8071's trailing 0x01)
            let mut p = vec![zi, ei];
            p.extend_from_slice(&params);
            let func = if f == feat::COLOR_LED_EFFECTS {
                3
            } else {
                p.push(1);
                1
            };
            let r = self.h.call(f, func, &p);
            crate::trace!("{} lighting zone {zi} effect {ei} {:02X?}: {}", self.st.name, &p[2..5], match &r { Ok(_) => "ok".to_string(), Err(e) => format!("{e:?}") });
        }
    }

    /// Battery check interval: a headset whose buttons Stipple runs is checked
    /// more often, so a takeover lost to a power cycle comes back quickly.
    fn poll_every(&self) -> Duration {
        let keys = self.st.headset.as_ref().is_some_and(|h| !h.keys.is_empty());
        Duration::from_secs(if keys { 30 } else { 120 })
    }

    fn poll(&mut self) {
        if !self.inited || !self.st.online {
            self.init();
            return;
        }
        self.next_poll = Instant::now() + self.poll_every();
        let before = self.st.battery;
        if self.read_battery() {
            if self.st.battery != before {
                self.publish();
            }
            self.battery_warning();
            // Switched off and on between two checks, a headset forgets that
            // Stipple has its buttons without saying so; ask again each time.
            self.apply_gkeys();
            // lighting that couldn't be read when the device connected
            if self.led.is_none() && self.has_led() {
                self.read_led();
                crate::trace!("{} lighting read again: {}", self.st.name, if self.led.is_some() { "ok" } else { "no answer" });
                if self.led.is_some() {
                    self.reflect();
                    if self.want.keys().any(|k| k.starts_with("light.")) {
                        self.apply_light();
                    }
                    self.publish();
                }
            }
        } else {
            crate::trace!("{} battery check failed, now asleep or switched off", self.st.name);
            self.offline("Asleep or switched off");
        }
    }

    fn input(&mut self) {
        let reps = self.h.link.take_unsolicited();
        // Only indices already known: asking here would send requests whose
        // answers wake this handler again. With the device off, a receiver
        // answers each one at once ("not connected"), and that ran in circles
        // at hundreds of requests a second.
        let bat = [feat::BATTERY_VOLTAGE, feat::ADC_MEASUREMENT, feat::BATTERY_STATUS, feat::UNIFIED_BATTERY].map(|f| self.h.cached(f));
        let spy = self.h.cached(SPY);
        let ws = self.h.cached(WIRELESS_STATUS);
        let gk = if self.gkeys_on { self.h.cached(GKEYS) } else { 0 };
        for r in reps {
            if r.len() < 7 || r[1] != self.h.idx {
                continue;
            }
            if r[0] == 0x10 && r[2] == 0x41 {
                if r[4] & 0x40 != 0 {
                    self.offline("Asleep or switched off");
                } else if !self.st.online {
                    self.next_poll = Instant::now() + Duration::from_millis(400);
                    self.inited = false;
                }
                continue;
            }
            if r[2] == 0 || r[2] == 0xFF || r[2] == 0x8F || r[3] & 0x0F != 0 {
                continue; // responses to other software, errors, register traffic
            }
            crate::trace!("{} event {:02X?} (online {}, G-keys at {gk})", self.st.name, &r[..8], self.st.online);
            if !self.st.online {
                self.inited = false;
                self.next_poll = Instant::now() + Duration::from_millis(300);
                continue;
            }
            let f = r[2];
            if f == spy && spy != 0 {
                self.buttons(u16::from_be_bytes([r[4], r[5]]));
            } else if f == gk && gk != 0 && r[3] >> 4 == 0 {
                // G-key event: bitmap of keys held down, key 1 = bit 0
                let mask = u16::from_le_bytes([r[4], r[5]]);
                let pressed = mask & !self.gkey_mask;
                self.gkey_mask = mask;
                for i in (0..16).filter(|i| pressed & (1 << i) != 0) {
                    self.gkey(i);
                }
            } else if f == ws && ws != 0 {
                // the device reconnected and may have forgotten host settings
                self.inited = false;
                self.next_poll = Instant::now() + Duration::from_millis(300);
            } else if bat.contains(&f) {
                if self.read_battery() {
                    self.publish();
                    self.battery_warning();
                }
            }
        }
    }

    fn buttons(&mut self, mask: u16) {
        let down = mask & !self.spy_mask;
        let up = self.spy_mask & !mask;
        self.spy_mask = mask;
        for b in 0..16usize {
            let bit = 1u16 << b;
            if down & bit != 0 {
                self.button(b, true);
            }
            if up & bit != 0 {
                self.button(b, false);
            }
        }
    }

    fn button(&mut self, b: usize, down: bool) {
        let action = self.st.mouse.as_ref().and_then(|m| m.buttons.get(b)).map(|x| x.1.clone()).unwrap_or_default();
        use crate::winsys::{media, mouse_button};
        match action.as_str() {
            "DPI cycle" | "DPI up" | "DPI down" if down => {
                let Some(m) = &mut self.st.mouse else { return };
                let n = m.stages.len();
                m.stage = match action.as_str() {
                    "DPI up" => (m.stage + 1).min(n - 1),
                    "DPI down" => m.stage.saturating_sub(1),
                    _ => (m.stage + 1) % n,
                };
                let s = m.stage as i64;
                self.apply_dpi();
                self.ctx.remember(&self.st.key, "dpi.stage", Value::Int(s));
                self.want.insert("dpi.stage".into(), Value::Int(s));
                self.publish();
            }
            "DPI shift (hold)" => {
                let Some(m) = &self.st.mouse else { return };
                if down {
                    let low = *m.stages.iter().min().unwrap_or(&400);
                    self.shift_from = m.stages.get(m.stage).copied();
                    let _ = self.h.set_dpi(low);
                } else if let Some(v) = self.shift_from.take() {
                    let _ = self.h.set_dpi(v);
                }
            }
            "Middle click" => mouse_button(2, down),
            "Back" => mouse_button(3, down),
            "Forward" => mouse_button(4, down),
            "Play / pause" if down => media(0xB3),
            "Next track" if down => media(0xB0),
            "Previous track" if down => media(0xB1),
            "Volume up" if down => media(0xAF),
            "Volume down" if down => media(0xAE),
            "Mute" if down => media(0xAD),
            _ => {}
        }
    }

    fn shutdown(&mut self) {
        if !self.st.online || self.h.link.dead.get() {
            return;
        }
        if self.spy_on {
            let _ = self.h.call(SPY, 2, &[]);
            let n = self.st.mouse.as_ref().map(|m| m.buttons.len()).unwrap_or(5).min(16);
            let id: Vec<u8> = (1..=n as u8).collect();
            let _ = self.h.call(SPY, 4, &id);
        }
        if self.gkeys_on {
            let _ = self.h.call(GKEYS, 2, &[0]);
        }
        // Lighting goes back to the device's own effect.
        if self.led_taken {
            if let Some((f, _)) = &self.led {
                let _ = if *f == feat::RGB_EFFECTS { self.h.call(*f, 5, &[1, 0, 0]) } else { self.h.call(*f, 8, &[0]) };
            }
        }
        // Hand the mouse back to its onboard profile so every button and the
        // DPI button keep working without Stipple.
        if self.st.mouse.is_some() && self.software() && self.h.has(feat::ONBOARD_PROFILES) {
            let _ = self.h.set_onboard_mode(1);
        }
    }
}

/// What headset button `i` does unless the user picked something else: the
/// device file says, else G HUB's defaults (G1 mute, G2 battery).
pub fn default_key(desc: Option<&Descriptor>, i: usize) -> &'static str {
    let named = desc.and_then(|d| d.key_actions.get(i)).map(|s| s.as_str()).unwrap_or("");
    HEADSET_ACTIONS.iter().find(|a| **a == named).copied().unwrap_or(match i {
        0 => "Mic mute",
        1 => "Battery level",
        _ => "Nothing",
    })
}

pub fn default_action(i: usize) -> &'static str {
    if i == 5 {
        "DPI cycle"
    } else {
        "Default"
    }
}

fn loc_name(l: u16) -> String {
    match l {
        1 => "Primary".into(),
        2 => "Logo".into(),
        3 => "Left".into(),
        4 => "Right".into(),
        _ => format!("Zone {l}"),
    }
}
