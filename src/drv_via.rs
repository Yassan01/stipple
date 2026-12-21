//! Device thread for one VIA keyboard, with Keychron's analog (Hall effect)
//! extensions when the firmware has them.

use crate::config::{Settings, Value};
use crate::descriptor::Descriptor;
use crate::devices::*;
use crate::hid::Link;
use crate::via::{self, AnalogProfile, Via, AM_COLS, AM_ROWS};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// WASD and their opposing pairs on ISO and ANSI Keychron boards.
pub const W: (u8, u8) = (2, 2);
pub const A: (u8, u8) = (3, 1);
pub const S: (u8, u8) = (3, 2);
pub const D: (u8, u8) = (3, 3);

struct Kb {
    v: Via,
    st: DevState,
    want: Settings,
    ctx: Arc<Ctx>,
    okmc: usize,
    socd: usize,
    size: u16,
    save_am: Option<Instant>,
    save_rgb: Option<Instant>,
    rgb_dirty: Vec<String>,
    rgb_at: Option<Instant>,
    /// wireless timers as the keyboard has them, in seconds (see timers())
    lpm: Option<Vec<u16>>,
    /// the key test page is open until then (see Cmd::Test)
    test_until: Option<Instant>,
    /// next key in the test's round, and when the test last published
    scan: usize,
    test_pub: Option<Instant>,
    test_dirty: bool,
    /// a Keychron Link receiver standing in for the keyboard
    receiver: bool,
    /// the keyboard behind it (VID, PID)
    paired: Option<(u16, u16)>,
    /// look again then (keyboard behind a receiver, or not answering)
    retry: Option<Instant>,
}

/// Keychron Link, the 2.4 GHz receiver of Keychron's wireless keyboards.
pub fn is_keychron_link(vid: u16, pid: u16) -> bool {
    vid == 0x3434 && pid == 0xD030
}

#[allow(clippy::too_many_arguments)]
pub fn run(link: Link, key: String, vid: u16, pid: u16, product: String, desc: Option<Arc<Descriptor>>, rx: Receiver<Cmd>, ctx: Arc<Ctx>) {
    let mut st = DevState { key: key.clone(), vid, pid, protocol: "QMK / VIA".into(), kind: Kind::Keyboard, ..Default::default() };
    st.name = desc.as_ref().and_then(|d| d.name.clone()).unwrap_or_else(|| product.trim_start_matches("Keychron ").to_string());
    st.link = desc.as_ref().and_then(|d| d.link.clone()).unwrap_or_else(|| "USB".into());
    st.desc = desc;
    let want = ctx.settings(&key);
    let mut k = Kb { v: Via::new(link), st, want, ctx, okmc: 0, socd: 0, size: 0, save_am: None, save_rgb: None, rgb_dirty: vec![], rgb_at: None, lpm: None, test_until: None, scan: 0, test_pub: None, test_dirty: false, receiver: is_keychron_link(vid, pid), paired: None, retry: None };
    k.init();
    loop {
        let now = Instant::now();
        let next = [k.save_am, k.save_rgb, k.rgb_at, k.retry].into_iter().flatten().min().unwrap_or(now + Duration::from_secs(3600));
        // while the key test runs, read keys between messages
        let next = if k.testing() { now } else { next };
        match rx.recv_timeout(next.saturating_duration_since(now)) {
            Ok(Cmd::Set(key, v)) => k.set(&key, v),
            Ok(Cmd::Apply(s)) => k.apply(s),
            Ok(Cmd::Poll) => {
                if !k.st.online {
                    k.init()
                } else if k.receiver {
                    k.check_receiver()
                }
            }
            Ok(Cmd::Input) => {}
            Ok(Cmd::Test) => k.test_until = Some(Instant::now() + Duration::from_secs(2)),
            Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => {
                k.flush_saves();
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        let now = Instant::now();
        if k.retry.is_some_and(|t| t <= now) {
            k.retry = None;
            if k.receiver && k.st.online {
                k.check_receiver();
            } else {
                k.init();
            }
        }
        if k.rgb_at.is_some_and(|t| t <= now) {
            k.rgb_at = None;
            k.write_rgb();
        }
        if k.save_am.is_some_and(|t| t <= now) || k.save_rgb.is_some_and(|t| t <= now) {
            k.flush_saves();
        }
        if k.testing() {
            k.scan_keys();
        }
        if k.v.link.dead.get() {
            return;
        }
    }
}

impl Kb {
    fn publish(&mut self) {
        self.ctx.publish(&mut self.st);
    }

    fn testing(&self) -> bool {
        self.st.online && self.test_until.is_some_and(|t| Instant::now() < t) && self.st.keyboard.as_ref().is_some_and(|k| k.analog.is_some())
    }

    /// One pass of the key test: every key that is down plus the next few in
    /// turn, so a press anywhere shows up within a few passes and a held key
    /// is followed closely. Publishes at most 40 times a second.
    fn scan_keys(&mut self) {
        let Some(kb) = self.st.keyboard.as_mut() else { return };
        let layout = kb.layout.clone();
        let n = layout.len();
        if n == 0 {
            return;
        }
        if kb.travel.len() != n {
            kb.travel = vec![0; n];
            kb.peak = vec![0; n];
            kb.down = vec![false; n];
            kb.last = None;
        }
        let mut idx: Vec<usize> = (0..n).filter(|&i| kb.travel[i] > 0).collect();
        for _ in 0..6 {
            idx.push(self.scan % n);
            self.scan = (self.scan + 1) % n;
        }
        idx.sort_unstable();
        idx.dedup();
        for i in idx {
            let k = &layout[i];
            let Some((t, down)) = self.v.am_travel(k.row, k.col) else { continue };
            // A resting Hall sensor drifts by up to ~0.2 mm; below this a key counts as untouched
            // unless the keyboard itself says it fired.
            const FLOOR: u8 = 15; // 0.25 mm in 1/60 mm steps
            let t = if t < FLOOR && !down { 0 } else { t };
            let Some(kb) = self.st.keyboard.as_mut() else { return };
            if kb.travel[i] != t || kb.down[i] != down {
                if t > kb.travel[i] {
                    kb.last = Some(i);
                }
                kb.travel[i] = t;
                kb.down[i] = down;
                kb.peak[i] = kb.peak[i].max(t);
                self.test_dirty = true;
            }
        }
        if self.test_dirty && self.test_pub.is_none_or(|t| t.elapsed() >= Duration::from_millis(25)) {
            self.test_dirty = false;
            self.test_pub = Some(Instant::now());
            self.publish();
        }
        if self.v.link.dead.get() {
            self.test_until = None;
        }
    }

    /// Through a Keychron Link: which keyboard it is and whether it's on.
    /// False when there's no keyboard to set up behind it right now.
    fn init_receiver(&mut self) -> bool {
        self.retry = Some(Instant::now() + Duration::from_secs(15));
        let Some((on, vid, pid)) = self.v.receiver_paired() else {
            return self.waiting("The Keychron Link receiver isn't answering.");
        };
        if vid != 0 && self.paired != Some((vid, pid)) {
            self.paired = Some((vid, pid));
            // it is that keyboard, with the settings saved for it on its cable
            self.st.vid = vid;
            self.st.pid = pid;
            let own = std::mem::take(&mut self.want);
            self.want = self.ctx.settings(&format!("{vid:04X}:{pid:04X}"));
            self.want.extend(own);
        }
        let fw = self.v.receiver_firmware().unwrap_or_default();
        if let Some(d) = crate::descriptor::find(vid, pid) {
            self.st.name = d.name.clone().unwrap_or_else(|| "Keychron keyboard".into());
            self.st.desc = Some(d);
        } else {
            self.st.name = "Keychron keyboard".into();
        }
        self.st.link = "Keychron Link".into();
        self.st.meta = vec!["Keyboard".into(), "Keychron Link 2.4 GHz".into(), format!("{vid:04X}:{pid:04X}")];
        if !fw.is_empty() {
            self.st.meta.push(format!("receiver {}", fw.split(' ').next().unwrap_or("")));
        }
        if !on || vid == 0 {
            return self.waiting("Asleep or switched off. Press a key to wake it.");
        }
        true
    }

    /// Set up through the receiver: is the same keyboard still there? The
    /// receiver answers that itself, so asking doesn't wake the keyboard.
    fn check_receiver(&mut self) {
        match self.v.receiver_paired() {
            Some((true, v, p)) if self.paired == Some((v, p)) => self.retry = Some(Instant::now() + Duration::from_secs(15)),
            _ => self.init(),
        }
    }

    fn waiting(&mut self, why: &str) -> bool {
        self.limit(why, false)
    }

    /// Not set up: `limited` when the keyboard works but its settings can't be reached.
    fn limit(&mut self, why: &str, limited: bool) -> bool {
        if self.st.online || self.st.status != why || self.st.limited != limited {
            self.st.online = false;
            self.st.limited = limited;
            self.st.status = why.into();
            self.publish();
        }
        false
    }

    fn init(&mut self) {
        if self.receiver && !self.init_receiver() {
            return;
        }
        let Some(proto) = self.v.protocol_version() else {
            if self.receiver {
                // Keychron's current firmware doesn't pass VIA over 2.4 GHz
                // (Keychron Launcher needs the cable too); tried again in case
                // an update does.
                self.limit("Connected through the Keychron Link. Keychron's firmware only takes settings over the USB-C cable: plug it in to change them, they stay in the keyboard afterwards.", true);
                return;
            }
            // still starting up, or another app had it: look again later
            self.retry = Some(Instant::now() + Duration::from_secs(15));
            self.waiting("Not answering on its VIA interface");
            return;
        };
        // behind a receiver, keep checking that the keyboard is still there
        self.retry = self.receiver.then(|| Instant::now() + Duration::from_secs(15));
        self.st.limited = false;
        self.st.online = true;
        self.st.status.clear();
        let layers = self.v.layer_count().unwrap_or(1);
        let layout = self.st.desc.as_ref().and_then(|d| d.layout.clone());
        let mut kb = Keyboard { layers, ..Default::default() };
        if let Some(l) = &layout {
            kb.rows = l.rows;
            kb.cols = l.cols;
            kb.layout = Arc::new(l.parse());
            kb.keymap = self.v.keymap(layers, l.rows, l.cols).unwrap_or_default();
        }
        let d = self.st.desc.clone();
        kb.layer_names = (0..layers)
            .map(|i| d.as_ref().and_then(|d| d.layer_names.get(i as usize).cloned()).unwrap_or_else(|| format!("Layer {i}")))
            .collect();
        kb.effects = d.as_ref().map(|d| d.effects.clone()).unwrap_or_default();
        let fw = self.v.kc_firmware();
        let feats = self.v.kc_features().unwrap_or(0);
        kb.default_layer = self.v.kc_default_layer().unwrap_or(0);
        if feats & 0x08 != 0 {
            if let Some((cur, n, size, okmc, socd)) = self.v.am_profiles() {
                self.okmc = okmc as usize;
                self.socd = socd as usize;
                self.size = size;
                kb.slot = cur;
                kb.slots = n;
                kb.analog = self.read_profile(cur);
            }
        }
        let get = |id| self.v.custom_get(via::CH_RGB_MATRIX, id);
        if let (Some(b), Some(e), Some(s), Some(c)) = (get(via::RGB_BRIGHTNESS), get(via::RGB_EFFECT), get(via::RGB_SPEED), get(via::RGB_COLOR)) {
            kb.rgb = Some(Rgb { bright: b[3], effect: e[3], speed: s[3], hue: c[3], sat: c[4] });
        }
        // Bluetooth or 2.4 GHz: the timers it keeps while connected that way
        self.lpm = if feats & 0x06 != 0 { self.v.kc_lpm() } else { None };
        self.timers();
        self.st.firmware = fw.clone().unwrap_or_default();
        let fwshort = self.st.firmware.split_whitespace().next().unwrap_or("").to_string();
        self.st.meta = vec!["Keyboard".into(), self.st.link.clone(), format!("{:04X}:{:04X}", self.st.vid, self.st.pid), format!("VIA {}", proto)];
        if kb.analog.is_some() {
            self.st.meta.push("Hall effect".into());
        }
        if !fwshort.is_empty() {
            self.st.meta.push(fwshort);
        }
        if layout.is_none() {
            self.st.status = "No layout for this keyboard yet. Lighting works; add a device descriptor for the keymap.".into();
        }
        self.st.keyboard = Some(kb);
        // a profile may ask for a different analog slot
        if let Some(s) = self.want.get("slot").and_then(|v| v.int()) {
            self.select_slot(s as u8);
        }
        self.publish();
    }

    /// The wireless timers as rows. They live on the keyboard (it saves
    /// them itself) and count only on Bluetooth or 2.4 GHz. In the order the
    /// keyboard keeps them: backlight off, deep sleep (Keychron's wireless
    /// connection time-out), and on newer firmware such as the K10 HE's,
    /// the matrix scan time-out, which may not be longer than deep sleep.
    fn timers(&mut self) {
        let Some(t) = self.lpm.clone().filter(|t| t.len() >= 2) else {
            self.st.timers.clear();
            return;
        };
        let mut rows = vec![Timer::new(
            "backlight",
            "Backlight turns off after",
            "Idle time on Bluetooth or 2.4 GHz before the backlight goes dark.",
            t[0] as u32,
            &[10, 30, 60, 300, 600, 1800],
        )];
        if let Some(&scan) = t.get(2) {
            rows.push(Timer::new(
                "scan",
                "Key scanning eases off after",
                "Idle time before the keyboard scans its keys less, to save battery while staying connected. Keychron calls it the matrix scan time-out.",
                scan as u32,
                &[60, 300, 600, 1800, 3600],
            ));
        }
        rows.push(Timer::new(
            "sleep",
            "Deep sleep after",
            "Idle time before the keyboard drops the connection and sleeps; a key press wakes it in a second or two. The keyboard keeps these timers itself.",
            t[1] as u32,
            &[600, 1800, 3600, 5400, 7200, 14400, 43200],
        ));
        self.st.timers = rows;
    }

    /// `sleep.backlight`, `sleep.scan` or `sleep.sleep`. Every timer is
    /// written together, the others as the keyboard had them.
    fn set_timer(&mut self, id: &str, secs: i64) {
        let Some(had) = self.lpm.clone() else { return };
        // the keyboard refuses backlight under 5 s, deep sleep under 60 s, and
        // scanning that eases off later than deep sleep
        let mut want = had.clone();
        match id {
            "backlight" => want[0] = secs.clamp(5, 0xFFFF) as u16,
            "sleep" => {
                want[1] = secs.clamp(60, 0xFFFF) as u16;
                let deep = want[1];
                if let Some(scan) = want.get_mut(2) {
                    *scan = (*scan).min(deep);
                }
            }
            "scan" if want.len() > 2 => {
                want[2] = secs.clamp(1, 0xFFFF) as u16;
                want[1] = want[1].max(want[2]);
            }
            _ => return,
        }
        let ok = self.v.kc_set_lpm(&want);
        crate::trace!("{} wireless timers {want:?} s: {}", self.st.name, if ok { "ok" } else { "refused" });
        // read back what it keeps
        self.lpm = self.v.kc_lpm().or(Some(if ok { want } else { had }));
        self.timers();
    }

    fn read_profile(&self, slot: u8) -> Option<AnalogProfile> {
        let raw = self.v.am_profile_raw(slot, self.size)?;
        AnalogProfile::parse(&raw, self.okmc, self.socd)
    }

    fn kb(&mut self) -> Option<&mut Keyboard> {
        self.st.keyboard.as_mut()
    }

    fn select_slot(&mut self, s: u8) {
        let Some(kb) = self.st.keyboard.as_ref() else { return };
        if s >= kb.slots || s == kb.slot {
            return;
        }
        self.flush_saves();
        if self.v.am_select(s) {
            let p = self.read_profile(s);
            if let Some(kb) = self.kb() {
                kb.slot = s;
                kb.analog = p;
            }
        }
    }

    fn apply(&mut self, s: Settings) {
        self.want.extend(s);
        if let Some(sl) = self.want.get("slot").and_then(|v| v.int()) {
            self.select_slot(sl as u8);
        }
        self.publish();
    }

    fn reload_profile(&mut self) {
        let slot = self.st.keyboard.as_ref().map(|k| k.slot).unwrap_or(0);
        if let Some(p) = self.read_profile(slot) {
            if let Some(kb) = self.kb() {
                kb.analog = Some(p);
            }
        }
    }

    /// Apply `f` to the travel config of `keys`, grouping keys that end up
    /// with the same values into one command each.
    fn travel(&mut self, keys: &[(u8, u8)], f: impl Fn(via::KeyCfg) -> via::KeyCfg) -> bool {
        let Some(kb) = self.st.keyboard.as_ref() else { return false };
        let Some(p) = kb.analog.as_ref() else { return false };
        let slot = kb.slot;
        let mut groups: Vec<(via::KeyCfg, Vec<(u8, u8)>)> = Vec::new();
        for &(r, c) in keys {
            let mut n = f(p.key(r as usize, c as usize));
            n.mode = n.mode.clamp(1, 2);
            match groups.iter_mut().find(|g| g.0.mode == n.mode && g.0.act == n.act && g.0.sens == n.sens && g.0.rls == n.rls) {
                Some(g) => g.1.push((r, c)),
                None => groups.push((n, vec![(r, c)])),
            }
        }
        let mut ok = true;
        for (cfg, ks) in groups {
            ok &= self.v.am_set_travel(slot, cfg.mode, cfg.act.clamp(1, 39), cfg.sens.clamp(1, 40), cfg.rls.clamp(1, 40), Some(&ks));
        }
        ok
    }

    fn all_keys(&self) -> Vec<(u8, u8)> {
        let Some(kb) = self.st.keyboard.as_ref() else { return vec![] };
        if kb.layout.is_empty() {
            (0..AM_ROWS as u8).flat_map(|r| (0..AM_COLS as u8).map(move |c| (r, c))).collect()
        } else {
            kb.layout.iter().map(|k| (k.row, k.col)).collect()
        }
    }

    fn set(&mut self, key: &str, v: Value) {
        if key == "test.reset" {
            if let Some(kb) = self.st.keyboard.as_mut() {
                kb.peak = kb.travel.clone();
                kb.last = None;
            }
            return self.publish();
        }
        let mut analog = false;
        match key {
            "km" => {
                if let Some(&[l, r, c, kc]) = v.list().map(|l| l) {
                    if self.v.set_keycode(l as u8, r as u8, c as u8, kc as u16) {
                        if let Some(kb) = self.kb() {
                            let i = (l as usize * kb.rows as usize + r as usize) * kb.cols as usize + c as usize;
                            if let Some(x) = kb.keymap.get_mut(i) {
                                *x = kc as u16;
                            }
                        }
                    }
                }
            }
            "slot" => {
                if let Some(s) = v.int() {
                    self.want.insert("slot".into(), v.clone());
                    self.select_slot(s as u8);
                }
            }
            k if k.starts_with("sleep.") => {
                if let Some(s) = v.int() {
                    self.set_timer(&k["sleep.".len()..], s);
                }
            }
            "act.all" => {
                if let Some(a) = v.int().map(|a| a.clamp(1, 39)) {
                    let keys = self.all_keys();
                    analog = self.travel(&keys, |k| via::KeyCfg { act: a as u8, ..k });
                    if let Some(p) = self.st.keyboard.as_ref().and_then(|k| k.analog.as_ref()) {
                        let g = p.global;
                        let slot = self.st.keyboard.as_ref().unwrap().slot;
                        self.v.am_set_travel(slot, g.mode.clamp(1, 2), a as u8, g.sens.max(1), g.rls.max(1), None);
                    }
                }
            }
            "act.keys" => {
                // [act, r1, c1, r2, c2, ...]
                if let Some(l) = v.list() {
                    if l.len() >= 3 {
                        let a = l[0] as u8;
                        let keys: Vec<(u8, u8)> = l[1..].chunks(2).filter(|c| c.len() == 2).map(|c| (c[0] as u8, c[1] as u8)).collect();
                        analog = self.travel(&keys, |k| via::KeyCfg { act: a, ..k });
                    }
                }
            }
            "rt" => {
                if let Some(on) = v.bool() {
                    let keys = self.all_keys();
                    analog = self.travel(&keys, |k| via::KeyCfg { mode: if on { 2 } else { 1 }, ..k });
                }
            }
            "rt.press" | "rt.release" => {
                if let Some(x) = v.int() {
                    let keys = self.all_keys();
                    let press = key == "rt.press";
                    analog = self.travel(&keys, |k| if press { via::KeyCfg { sens: x as u8, ..k } } else { via::KeyCfg { rls: x as u8, ..k } });
                }
            }
            "socd" => {
                if let Some(t) = v.int() {
                    let slot = self.st.keyboard.as_ref().map(|k| k.slot).unwrap_or(0);
                    let t = t.clamp(0, 6) as u8;
                    analog = self.v.am_set_socd(slot, A, D, 0, t) & self.v.am_set_socd(slot, W, S, 1, t);
                }
            }
            k if k.starts_with("rgb.") => {
                if let (Some(x), Some(kb)) = (v.int(), self.st.keyboard.as_mut()) {
                    if let Some(rgb) = kb.rgb.as_mut() {
                        let x = x.clamp(0, 255) as u8;
                        match k {
                            "rgb.bright" => rgb.bright = x,
                            "rgb.effect" => rgb.effect = x,
                            "rgb.speed" => rgb.speed = x,
                            "rgb.hue" => rgb.hue = x,
                            "rgb.sat" => rgb.sat = x,
                            _ => {}
                        }
                        if !self.rgb_dirty.iter().any(|d| d == k) {
                            self.rgb_dirty.push(k.to_string());
                        }
                        self.rgb_at = Some(Instant::now() + Duration::from_millis(40));
                    }
                }
            }
            _ => {}
        }
        if analog {
            self.reload_profile();
            self.save_am = Some(Instant::now() + Duration::from_millis(1500));
        }
        self.publish();
    }

    fn write_rgb(&mut self) {
        let Some(rgb) = self.st.keyboard.as_ref().and_then(|k| k.rgb.clone()) else { return };
        for k in std::mem::take(&mut self.rgb_dirty) {
            let _ = match k.as_str() {
                "rgb.bright" => self.v.custom_set(via::CH_RGB_MATRIX, via::RGB_BRIGHTNESS, &[rgb.bright]),
                "rgb.effect" => self.v.custom_set(via::CH_RGB_MATRIX, via::RGB_EFFECT, &[rgb.effect]),
                "rgb.speed" => self.v.custom_set(via::CH_RGB_MATRIX, via::RGB_SPEED, &[rgb.speed]),
                _ => self.v.custom_set(via::CH_RGB_MATRIX, via::RGB_COLOR, &[rgb.hue, rgb.sat]),
            };
        }
        self.save_rgb = Some(Instant::now() + Duration::from_millis(1500));
    }

    fn flush_saves(&mut self) {
        if self.save_am.take().is_some() {
            if let Some(slot) = self.st.keyboard.as_ref().map(|k| k.slot) {
                self.v.am_save(slot);
            }
        }
        if self.rgb_at.take().is_some() {
            self.write_rgb();
        }
        if self.save_rgb.take().is_some() {
            self.v.custom_save(via::CH_RGB_MATRIX);
        }
    }
}
